// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! Background pre-render: Final Cut's render files, for the monitor.
//!
//! Complex parts of a timeline - an effect stack, a transition, a blend,
//! a keyframed picture - are composited on the background worker in
//! two-second chunks and written under `cache/render` as all-intra 1080p
//! H.264. While a chunk is ready the monitor reads the finished picture
//! instead of decoding proxies and drawing the stack again, so playback,
//! stepping and scrubbing stay real-time even where a GPU effect cannot
//! keep up with 4K footage. The export never reads this cache: it always
//! renders from the original media.
//!
//! Like a background render in Final Cut, it yields to the person: a
//! frame request from the monitor marks activity, the worker pauses while
//! the playhead is moving or a scrub is in flight, and it waits for the
//! project's proxies before rendering from them. The cache is named by a
//! fingerprint of the document, output size and recipe, so an edit makes
//! fresh chunks and never shows a stale picture; old chunks are swept
//! when the cache outgrows its budget.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use concat_core::frame::Frame;
use concat_core::FrameRate;
use concat_doc::model::Frame as DocumentSettings;
use concat_export::{ClipKind, ColorSpace, ExportClip};
use concat_media::FrameSink;

use crate::preview::{FrameSpec, Monitor};
use crate::proxy;

/// The recipe, in every chunk's key: another encoder or size setting is
/// another cache.
pub const RECIPE: &str = "prerender-h264-1080-intra-1";
/// How much timeline one chunk covers. Two seconds is short enough to
/// become usable quickly and long enough that the encoder's per-file cost
/// disappears.
pub const SEGMENT_SECONDS: f64 = 2.0;
/// How much disk the render cache may hold before its oldest unused chunks
/// are swept.
pub const CACHE_BUDGET_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// A frame request this recent means a hand is on the timeline: the
/// background render stands aside rather than stealing its GPU or CPU.
const QUIET: Duration = Duration::from_millis(600);

fn since_epoch() -> Duration {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed()
}

fn last_activity() -> &'static AtomicU64 {
    static LAST: OnceLock<AtomicU64> = OnceLock::new();
    LAST.get_or_init(|| AtomicU64::new(0))
}

/// Marks activity from the monitor, so the background render pauses while
/// playback or a scrub is using the machine.
pub fn note_activity() {
    let millis = since_epoch()
        .as_millis()
        .min(u128::from(u64::MAX)) as u64;
    last_activity().store(millis, Ordering::Relaxed);
}

fn idle_for() -> Duration {
    let now = since_epoch().as_millis().min(u128::from(u64::MAX)) as u64;
    let last = last_activity().load(Ordering::Relaxed);
    Duration::from_millis(now.saturating_sub(last))
}

/// Where the background render stands, for the monitor's little readout.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Report {
    /// Chunks ready.
    pub ready: u32,
    /// Chunks this document needs.
    pub total: u32,
    /// 0 to 1 over all chunks, including the one being built.
    pub progress: f32,
    /// Whether the worker is actively rendering a chunk now.
    pub building: bool,
    /// Whether every chunk is ready.
    pub complete: bool,
}

impl Report {
    /// Nothing needs rendering (or no project).
    pub fn is_empty(&self) -> bool {
        self.total == 0
    }
}

/// What a cache hit gives the monitor: a one-clip timeline that shows the
/// finished chunk, with the clip list cached beside the file so the
/// monitor's plan can stay put.
#[derive(Clone)]
pub struct Hit {
    pub clips: Arc<Vec<ExportClip>>,
}

/// One document's background render request.
pub struct Job {
    pub project: PathBuf,
    pub fingerprint: u64,
    pub clips: Arc<Vec<ExportClip>>,
    pub settings: DocumentSettings,
    pub rate: FrameRate,
    pub fps: f64,
    pub total_frames: u32,
    /// Segment indices that contain something worth pre-rendering.
    pub segments: Vec<u32>,
    pub cache_width: u32,
    pub cache_height: u32,
    pub color_space: ColorSpace,
    pub canvas: [u8; 4],
}

struct Want {
    id: u64,
    job: Job,
}

struct Current {
    id: u64,
    project: PathBuf,
    key: u64,
    fps: f64,
    seg_frames: u32,
    total_frames: u32,
    cache_width: u32,
    cache_height: u32,
    segments: u32,
    done: HashSet<u32>,
    failed: HashSet<u32>,
    ready: HashMap<u32, Arc<Vec<ExportClip>>>,
    building: Option<u32>,
    building_progress: f32,
}

impl Current {
    fn idle() -> Self {
        Self {
            id: 0,
            project: PathBuf::new(),
            key: 0,
            fps: 0.0,
            seg_frames: 0,
            total_frames: 0,
            cache_width: 0,
            cache_height: 0,
            segments: 0,
            done: HashSet::new(),
            failed: HashSet::new(),
            ready: HashMap::new(),
            building: None,
            building_progress: 0.0,
        }
    }

    fn report(&self) -> Report {
        let total = self.segments;
        if total == 0 || self.id == 0 {
            return Report::default();
        }
        let ready = self.ready.len() as u32;
        let partial = self.building_progress.clamp(0.0, 1.0);
        let progress = if self.building.is_some() {
            (self.done.len() as f32 + partial) / total as f32
        } else {
            self.done.len() as f32 / total as f32
        };
        Report {
            ready,
            total,
            progress: progress.clamp(0.0, 1.0),
            building: self.building.is_some() && (self.done.len() + self.failed.len()) < total as usize,
            complete: ready == total,
        }
    }
}

struct Shared {
    want: Mutex<Option<Arc<Want>>>,
    current: Mutex<Current>,
    next_id: AtomicU64,
    running: AtomicBool,
}

impl Default for Shared {
    fn default() -> Self {
        Self {
            want: Mutex::new(None),
            current: Mutex::new(Current::idle()),
            next_id: AtomicU64::new(1),
            running: AtomicBool::new(false),
        }
    }
}

/// The window's handle on one background render worker. Cheap to own and
/// shared with the worker by `Arc`; the worker lives for the process and
/// sleeps when there is nothing to render.
#[derive(Clone, Default)]
pub struct RenderCache {
    shared: Arc<Shared>,
}

impl RenderCache {
    /// A handle with no worker running yet; one starts on the first job.
    pub fn new() -> Self {
        Self::default()
    }
}

impl RenderCache {
    /// Where the current document's render stands.
    pub fn report(&self) -> Report {
        self.current().report()
    }

    fn current(&self) -> std::sync::MutexGuard<'_, Current> {
        self.shared
            .current
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Submits a render for the open document. An empty segment list cancels
    /// the previous job: this timeline has nothing worth pre-rendering.
    pub fn submit(&self, job: Job) {
        let id = self.shared.next_id.fetch_add(1, Ordering::Relaxed);
        if job.segments.is_empty() {
            if let Some(want) = self.shared.want.lock().ok().as_mut() {
                **want = None;
            }
            if let Ok(mut current) = self.shared.current.lock() {
                *current = Current::idle();
            }
            return;
        }
        let seg_frames = ((job.fps * SEGMENT_SECONDS).round() as u32).max(1);
        let segments = job.segments.len() as u32;
        if let Ok(mut current) = self.shared.current.lock() {
            *current = Current {
                id,
                project: job.project.clone(),
                key: job.fingerprint,
                fps: job.fps,
                seg_frames,
                total_frames: job.total_frames,
                cache_width: job.cache_width,
                cache_height: job.cache_height,
                segments,
                ..Current::idle()
            };
        }
        if let Ok(mut want) = self.shared.want.lock() {
            *want = Some(Arc::new(Want { id, job }));
        }
        self.wake();
    }

    /// Stops any render for the project that is closing.
    pub fn stop(&self) {
        if let Ok(mut want) = self.shared.want.lock() {
            *want = None;
        }
        if let Ok(mut current) = self.shared.current.lock() {
            *current = Current::idle();
        }
    }

    /// A finished chunk covering `time` at a preview no larger than its
    /// cache size, constructed as a one-clip timeline. None when the chunk
    /// is not ready or is still being rendered.
    pub fn hit(&self, time: f64, preview_width: u32, preview_height: u32) -> Option<Hit> {
        let current = self.shared.current.lock().ok()?;
        if current.id == 0
            || current.fps <= 0.0
            || preview_width > current.cache_width
            || preview_height > current.cache_height
        {
            return None;
        }
        let frame = (time * current.fps + 1e-6).floor();
        if frame < 0.0 {
            return None;
        }
        let frame = frame as u32;
        if frame >= current.total_frames {
            return None;
        }
        let segment = frame / current.seg_frames.max(1);
        let clips = current.ready.get(&segment)?.clone();
        Some(Hit { clips })
    }

    /// Starts the worker the first time something is asked of it.
    fn wake(&self) {
        if self.shared.running.swap(true, Ordering::AcqRel) {
            return;
        }
        let shared = Arc::clone(&self.shared);
        let spawned = std::thread::Builder::new()
            .name("concat-render-cache".to_owned())
            .spawn(move || worker(shared));
        if spawned.is_err() {
            self.shared.running.store(false, Ordering::Release);
        }
    }
}

/// The chunk file for `segment` of `fingerprint` under `project`.
pub fn chunk_path(project: &Path, fingerprint: u64, segment: u32) -> PathBuf {
    project
        .join("cache")
        .join("render")
        .join(format!("{fingerprint:016x}-{segment:05}.mp4"))
}

fn worker(shared: Arc<Shared>) {
    let mut idle_since = Instant::now();
    loop {
        let want = shared.want.lock().ok().and_then(|slot| slot.clone());
        let Some(want) = want else {
            if idle_since.elapsed() > Duration::from_secs(4) {
                shared.running.store(false, Ordering::Release);
                // A submission between the check and the store loses its
                // wake-up; look once more and start a worker if one landed.
                if shared.want.lock().ok().is_some_and(|slot| slot.is_some())
                    && !shared.running.swap(true, Ordering::AcqRel)
                {
                    let shared2 = Arc::clone(&shared);
                    let _ = std::thread::Builder::new()
                        .name("concat-render-cache".to_owned())
                        .spawn(move || worker(shared2));
                }
                return;
            }
            std::thread::sleep(Duration::from_millis(80));
            continue;
        };
        idle_since = Instant::now();
        render_job(&shared, &want);
        if let Ok(mut slot) = shared.want.lock()
            && slot.as_ref().is_some_and(|current| current.id == want.id)
        {
            *slot = None;
        }
    }
}

fn still_current(shared: &Shared, id: u64) -> bool {
    shared
        .want
        .lock()
        .ok()
        .and_then(|want| want.as_ref().map(|want| want.id))
        .is_some_and(|current| current == id)
}

fn render_job(shared: &Shared, want: &Want) {
    let id = want.id;
    let job = &want.job;
    let monitor = Monitor::new();
    let seg_frames = ((job.fps * SEGMENT_SECONDS).round() as u32).max(1);
    let mut done = HashSet::new();
    for &segment in &job.segments {
        if !still_current(shared, id) {
            return;
        }
        let target = chunk_path(&job.project, job.fingerprint, segment);
        if target.is_file() {
            let clips = cached_clips(job, segment, seg_frames);
            mark_ready(shared, id, segment, clips);
            done.insert(segment);
            continue;
        }
        // Wait until the editor is quiet and the proxies this render reads
        // are written; a long render pauses at each chunk boundary when
        // someone starts playing.
        while still_current(shared, id) {
            if idle_for() >= QUIET && !proxy::any_preparing() {
                break;
            }
            std::thread::sleep(Duration::from_millis(120));
        }
        if !still_current(shared, id) {
            return;
        }
        match build_chunk(shared, id, job, segment, seg_frames, &monitor) {
            Ok(()) => {
                let clips = cached_clips(job, segment, seg_frames);
                mark_ready(shared, id, segment, clips);
                done.insert(segment);
            }
            Err(error) => {
                if still_current(shared, id) {
                    log::warn!(
                        "pre-render: {} chunk {segment}: {error}",
                        job.project.display()
                    );
                }
                mark_failed(shared, id, segment);
                done.insert(segment);
            }
        }
    }
    // Sweep leftovers and keep the folder within its budget. The keep set
    // is this job's chunks so a newly rendered timeline is never the one
    // swept out from under the playhead.
    let keep: HashSet<PathBuf> = job
        .segments
        .iter()
        .map(|segment| chunk_path(&job.project, job.fingerprint, *segment))
        .collect();
    sweep(&job.project, &keep);
    log::info!(
        "pre-render: {} finished, {} of {} chunks ready",
        job.project.display(),
        done.len(),
        job.segments.len()
    );
    if let Ok(mut current) = shared.current.lock()
        && current.id == id
    {
        current.building = None;
    }
}

fn build_chunk(
    shared: &Shared,
    id: u64,
    job: &Job,
    segment: u32,
    seg_frames: u32,
    monitor: &Monitor,
) -> Result<(), String> {
    let start_frame = segment * seg_frames;
    let end_frame = (start_frame + seg_frames).min(job.total_frames);
    if end_frame <= start_frame {
        return Ok(());
    }
    let target = chunk_path(&job.project, job.fingerprint, segment);
    if let Some(folder) = target.parent() {
        std::fs::create_dir_all(folder).map_err(|error| format!("{}: {error}", folder.display()))?;
    }
    let partial = target.with_extension("part.mp4");
    let _ = std::fs::remove_file(&partial);
    if let Ok(mut current) = shared.current.lock()
        && current.id == id
    {
        current.building = Some(segment);
        current.building_progress = 0.0;
    }
    let options = concat_media::EncodeOptions {
        codec: concat_media::VideoCodec::H264,
        preset: "veryfast".to_owned(),
        crf: 17,
        rate_mode: concat_media::RateMode::Vbr,
        bitrate_kbps: 0,
        ten_bit: false,
        color_range: concat_media::ColorRange::Limited,
        hardware: true,
        threads: 2,
        intra: true,
        software_only: false,
    };
    let mut encoder = concat_media::Encoder::create(
        &partial,
        job.cache_width,
        job.cache_height,
        job.rate,
        &options,
    )
    .map_err(|error| format!("encoder: {error}"))?;
    let count = end_frame - start_frame;
    for (index, frame_index) in (start_frame..end_frame).enumerate() {
        // Stand aside the moment the monitor asks for a frame: playback and
        // scrubbing must never wait behind background rendering.
        while still_current(shared, id) && idle_for() < QUIET {
            std::thread::sleep(Duration::from_millis(70));
        }
        if !still_current(shared, id) {
            drop(encoder);
            let _ = std::fs::remove_file(&partial);
            return Err("cancelled".to_owned());
        }
        let time = f64::from(frame_index) / job.fps;
        let spec = FrameSpec {
            time,
            width: job.cache_width,
            height: job.cache_height,
            moving: false,
            // The render reads the 1080p proxy copies: at the cache's own
            // size they carry the same detail the original has at 1080p,
            // and decode an order of magnitude faster than a 4K camera
            // file - which is what lets the background render keep up.
            proxy: true,
            color_space: job.color_space,
            canvas: job.canvas,
            nearest: false,
        };
        let pixels = match monitor.frame(Arc::clone(&job.clips), &job.settings, spec) {
            Ok(pixels) => pixels,
            Err(error) => {
                drop(encoder);
                let _ = std::fs::remove_file(&partial);
                return Err(format!("frame {frame_index}: {error}"));
            }
        };
        let Some(frame) = Frame::from_rgba(job.cache_width, job.cache_height, pixels) else {
            drop(encoder);
            let _ = std::fs::remove_file(&partial);
            return Err("compositor returned the wrong frame size".to_owned());
        };
        if let Err(error) = encoder.write_frame(&frame) {
            drop(encoder);
            let _ = std::fs::remove_file(&partial);
            return Err(format!("encode frame {frame_index}: {error}"));
        }
        if let Ok(mut current) = shared.current.lock()
            && current.id == id
        {
            current.building_progress = (index + 1) as f32 / count as f32;
        }
    }
    if let Err(error) = encoder.finish() {
        drop(encoder);
        let _ = std::fs::remove_file(&partial);
        return Err(format!("finish: {error}"));
    }
    drop(encoder);
    if target.exists() {
        let _ = std::fs::remove_file(&target);
    }
    std::fs::rename(&partial, &target)
        .map_err(|error| format!("{}: {error}", target.display()))?;
    if let Ok(mut current) = shared.current.lock()
        && current.id == id
    {
        current.building = None;
        current.building_progress = 0.0;
    }
    Ok(())
}

/// One cached chunk as a one-clip timeline. The file already carries the
/// finished picture at timeline rate, so the monitor only decodes and
/// scales it; no document clip, effect or transition is consulted.
fn cached_clips(job: &Job, segment: u32, seg_frames: u32) -> Arc<Vec<ExportClip>> {
    let start_frame = segment * seg_frames;
    let end_frame = (start_frame + seg_frames).min(job.total_frames);
    let start = f64::from(start_frame) / job.fps;
    let duration = f64::from(end_frame.saturating_sub(start_frame).max(1)) / job.fps;
    let path = chunk_path(&job.project, job.fingerprint, segment);
    let mut clip = ExportClip::blank(ClipKind::Video, start, duration, 0);
    clip.path = path.to_string_lossy().into_owned();
    clip.source_start = 0.0;
    clip.has_audio = Some(false);
    clip.muted = true;
    clip.volume = 0.0;
    Arc::new(vec![clip])
}

fn mark_ready(shared: &Shared, id: u64, segment: u32, clips: Arc<Vec<ExportClip>>) {
    if let Ok(mut current) = shared.current.lock()
        && current.id == id
    {
        current.ready.insert(segment, clips);
        current.done.insert(segment);
        current.building = None;
        current.building_progress = 0.0;
    }
}

fn mark_failed(shared: &Shared, id: u64, segment: u32) {
    if let Ok(mut current) = shared.current.lock()
        && current.id == id
    {
        current.failed.insert(segment);
        current.done.insert(segment);
        current.building = None;
        current.building_progress = 0.0;
    }
}

/// Removes half-written chunks and, once the folder is over budget, the
/// oldest files not in `keep`.
pub fn sweep(project: &Path, keep: &HashSet<PathBuf>) {
    let dir = project.join("cache").join("render");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    let mut files: Vec<(PathBuf, u64, std::time::SystemTime)> = Vec::new();
    let mut total = 0u64;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = path.file_name().and_then(|name| name.to_str()).unwrap_or("");
        if name.ends_with(".part.mp4") {
            let _ = std::fs::remove_file(&path);
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        total = total.saturating_add(meta.len());
        files.push((
            path,
            meta.len(),
            meta.modified().unwrap_or(std::time::UNIX_EPOCH),
        ));
    }
    if total <= CACHE_BUDGET_BYTES {
        return;
    }
    files.sort_by_key(|(_, _, modified)| *modified);
    for (path, size, _) in files {
        if total <= CACHE_BUDGET_BYTES {
            break;
        }
        if keep.contains(&path) {
            continue;
        }
        if std::fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(size);
        }
    }
}

/// The render cache's chunk size for a project at `width` by `height`: the
/// full picture up to 1080p, half of a 4K one, and 1080p at most for 6K
/// and larger, aspect kept and both sides even.
pub fn cache_size_for(width: u32, height: u32) -> (u32, u32) {
    let (width, height) = (width.max(2), height.max(2));
    let long = width.max(height);
    let target = long.min(1920);
    let scale = f64::from(target) / f64::from(long);
    let side = |px: u32| (((f64::from(px) * scale).round() as u32) & !1).max(2);
    (side(width), side(height))
}

/// The segment indices covering the stretches that carry something too
/// heavy to expect in real time from the live compositor.
pub fn segments_for(
    clips: &[ExportClip],
    duration: f64,
    fps: f64,
    seg_frames: u32,
) -> Vec<u32> {
    if duration <= 0.0 || fps <= 0.0 || seg_frames == 0 {
        return Vec::new();
    }
    let total_frames = (duration * fps + 1e-6).floor() as u32;
    if total_frames == 0 {
        return Vec::new();
    }
    let mut wanted = HashSet::new();
    for clip in clips {
        if !needs_render(clip) {
            continue;
        }
        let start = clip.start.max(0.0);
        let end = (clip.start + clip.duration).min(duration);
        if end <= start {
            continue;
        }
        let first = ((start * fps).floor() as u32).min(total_frames - 1);
        let last = (((end * fps) - 1e-6).floor().max(0.0) as u32).min(total_frames - 1);
        for segment in (first / seg_frames)..=(last / seg_frames) {
            wanted.insert(segment);
        }
    }
    let mut segments: Vec<u32> = wanted.into_iter().collect();
    segments.sort_unstable();
    segments
}

/// Whether `clip` asks enough of the live compositor that Final Cut would
/// pre-render it: effects, a filter chain, a transition, mirrored/blended
/// pictures, keyframes, a crop, a matte, a speed curve or frame
/// interpolation. Plain cuts of proxy footage already play in real time
/// and are left alone.
pub fn needs_render(clip: &ExportClip) -> bool {
    if clip.hidden || clip.path.is_empty() {
        return false;
    }
    if clip.muted && clip.kind == ClipKind::Audio {
        return false;
    }
    let blend = clip.blend.trim().to_ascii_lowercase();
    let blended = !blend.is_empty() && blend != "normal";
    !clip.effects.is_empty()
        || !clip.filter_chain.trim().is_empty()
        || !clip.animation.is_empty()
        || clip.kind == ClipKind::Transition
        || !clip.transition_shapes.is_empty()
        || blended
        || clip.opacity < 0.999
        || clip.crop.is_some()
        || clip.matte.is_some()
        || !clip.speed_curve.is_empty()
        || clip.frame_interp
        || clip.kind == ClipKind::Layer
}

/// A document's cache fingerprint. Hashes the recipe, cache size, the
/// document's own serialised form, and the flattened clips' paths and
/// spans - so an edit, a relink or a swapped media file is another cache,
/// while the same document reopens to the chunks it already has.
pub fn fingerprint(doc: &str, clips: &[ExportClip], width: u32, height: u32) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    RECIPE.hash(&mut hasher);
    width.hash(&mut hasher);
    height.hash(&mut hasher);
    doc.hash(&mut hasher);
    clips.len().hash(&mut hasher);
    for clip in clips {
        clip.path.hash(&mut hasher);
        clip.start.to_bits().hash(&mut hasher);
        clip.duration.to_bits().hash(&mut hasher);
        if let Ok(meta) = std::fs::metadata(&clip.path) {
            meta.len().hash(&mut hasher);
            if let Ok(modified) = meta.modified()
                && let Ok(since) = modified.duration_since(std::time::UNIX_EPOCH)
            {
                since.as_secs().hash(&mut hasher);
            }
        }
    }
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip(duration: f64) -> ExportClip {
        let mut clip = ExportClip::blank(ClipKind::Video, 0.0, duration, 0);
        clip.path = "clip.mp4".to_owned();
        clip
    }

    #[test]
    fn cache_size_caps_at_1080p() {
        assert_eq!(cache_size_for(3840, 2160), (1920, 1080));
        assert_eq!(cache_size_for(4096, 2160), (1920, 1012));
        assert_eq!(cache_size_for(7680, 4320), (1920, 1080));
        assert_eq!(cache_size_for(1920, 1080), (1920, 1080));
        assert_eq!(cache_size_for(1280, 720), (1280, 720));
    }

    #[test]
    fn plain_cuts_need_no_render_and_effects_do() {
        let plain = clip(3.0);
        assert!(!needs_render(&plain));
        assert!(segments_for(&[plain], 3.0, 30.0, 60).is_empty());

        let mut treated = clip(3.0);
        treated.opacity = 0.8;
        assert!(needs_render(&treated));
        // 3 s at 30 fps is 90 frames; two-second chunks 0..=1.
        assert_eq!(segments_for(&[treated], 3.0, 30.0, 60), vec![0, 1]);

        let mut audio = clip(3.0);
        audio.kind = ClipKind::Audio;
        audio.muted = true;
        audio.opacity = 0.5;
        assert!(!needs_render(&audio));
    }

    #[test]
    fn fingerprint_follows_document_and_media_meta() {
        let clips = [clip(3.0)];
        let a = fingerprint("doc-a", &clips, 3840, 2160);
        let b = fingerprint("doc-b", &clips, 3840, 2160);
        let c = fingerprint("doc-a", &clips, 1920, 1080);
        assert_ne!(a, b);
        assert_ne!(a, c);
        assert_eq!(a, fingerprint("doc-a", &clips, 3840, 2160));
    }
}