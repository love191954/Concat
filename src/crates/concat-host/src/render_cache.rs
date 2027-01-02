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
//! project's proxies before rendering from them.
//!
//! Each chunk is named by a key of its own - the recipe, the cache size,
//! the frame's settings and every clip that touches that two seconds - so
//! an edit makes fresh the chunks it touches and leaves the rest of the
//! timeline standing. What a chunk needs, and the key it is named by, is
//! worked out on the worker: the window's thread hands over the flattened
//! clips and is done. The chunk under the playhead is built first and the
//! rest in order of distance from it; old chunks are swept as the folder
//! outgrows its budget, not only once the whole job is over.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use concat_core::FrameRate;
use concat_core::frame::Frame;
use concat_doc::model::Frame as DocumentSettings;
use concat_export::{ClipKind, ColorSpace, ExportClip};
use concat_media::FrameSink;

use crate::preview::{FrameSpec, Monitor};
use crate::proxy;

/// The recipe, in every chunk's key: another encoder or size setting is
/// another cache. Bumped when the chunks are named differently - the keys
/// are per chunk since the second recipe, so the chunks an earlier build
/// wrote are not found and are swept with the rest.
pub const RECIPE: &str = "prerender-h264-1080-intra-2";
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
/// How many chunks are built between two sweeps. The folder is swept as
/// the job goes, so a timeline edited again and again - each edit a few
/// fresh chunks - cannot outgrow its budget before the job that would
/// have swept it is over.
const SWEEP_EVERY: usize = 6;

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
    let millis = since_epoch().as_millis().min(u128::from(u64::MAX)) as u64;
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
/// monitor's plan can stay put, and where the chunk sits on the timeline.
#[derive(Clone)]
pub struct Hit {
    /// The one-clip timeline that shows the finished chunk.
    pub clips: Arc<Vec<ExportClip>>,
    /// Which chunk this is, by index.
    pub segment: u32,
    /// When the chunk starts on the timeline, in seconds.
    pub start: f64,
    /// When the chunk ends on the timeline, in seconds.
    pub end: f64,
}

/// One document's background render request: the flattened clips and the
/// frame they are drawn to. What is worth rendering, and the key each
/// chunk is named by, is worked out on the worker from these.
pub struct Job {
    /// The project folder the chunks are written under.
    pub project: PathBuf,
    /// Every clip of the document, flattened.
    pub clips: Arc<Vec<ExportClip>>,
    /// The document's settings, as the compositor reads them.
    pub settings: DocumentSettings,
    /// The timeline's frame rate.
    pub rate: FrameRate,
    /// Frames per second the chunks are rendered at.
    pub fps: f64,
    /// How long the timeline is, in seconds.
    pub duration: f64,
    /// Width of each rendered frame, in pixels.
    pub cache_width: u32,
    /// Height of each rendered frame, in pixels.
    pub cache_height: u32,
    /// The colour space the chunks are written in.
    pub color_space: ColorSpace,
    /// The canvas colour behind the clips.
    pub canvas: [u8; 4],
    /// Where the playhead is, in seconds: the chunk under it is built
    /// first, and the rest in order of distance from it.
    pub playhead: f64,
}

struct Want {
    id: u64,
    job: Job,
}

struct Current {
    id: u64,
    fps: f64,
    seg_frames: u32,
    total_frames: u32,
    cache_width: u32,
    cache_height: u32,
    /// Chunks this document needs; zero until the worker has worked out
    /// what they are.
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
        // Only chunks that were built count towards the progress: a failed
        // one leaves the bar where it is, and the readout falls back to
        // "ready of total" once the worker has nothing left to try.
        let built = self.done.len() as f32;
        let partial = self.building_progress.clamp(0.0, 1.0);
        let progress = if self.building.is_some() {
            (built + partial) / total as f32
        } else {
            built / total as f32
        };
        let attempted = self.done.len() + self.failed.len();
        Report {
            ready,
            total,
            progress: progress.clamp(0.0, 1.0),
            building: self.building.is_some() && attempted < total as usize,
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

    /// Submits a render for the open document. What is worth rendering is
    /// worked out on the worker; a timeline with nothing heavy in it comes
    /// back as no job at all, and the previous one is dropped.
    pub fn submit(&self, job: Job) {
        let id = self.shared.next_id.fetch_add(1, Ordering::Relaxed);
        let seg_frames = ((job.fps * SEGMENT_SECONDS).round() as u32).max(1);
        let total_frames = (job.duration * job.fps + 1e-6).floor() as u32;
        if let Ok(mut current) = self.shared.current.lock() {
            // A new document's chunks are not the last one's: nothing is
            // ready until the worker says so.
            *current = Current {
                id,
                fps: job.fps,
                seg_frames,
                total_frames,
                cache_width: job.cache_width,
                cache_height: job.cache_height,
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
        let segment = segment_at(&current, time, preview_width, preview_height)?;
        let clips = current.ready.get(&segment)?.clone();
        Some(hit_of(&current, segment, clips))
    }

    /// The chunk after the one covering `time`, when that one is ready:
    /// what playback decodes ahead into while the chunk under the
    /// playhead is on screen, so a cut from one chunk into the next does
    /// not wait on the next file being opened. A one-clip timeline of a
    /// chunk ends where the chunk ends, so nothing else asks for it.
    pub fn next_hit(&self, time: f64, preview_width: u32, preview_height: u32) -> Option<Hit> {
        let current = self.shared.current.lock().ok()?;
        let segment = segment_at(&current, time, preview_width, preview_height)?;
        let clips = current.ready.get(&(segment + 1))?.clone();
        Some(hit_of(&current, segment + 1, clips))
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

/// Which chunk covers `time`, when this document's chunks are the right
/// size for the preview.
fn segment_at(
    current: &Current,
    time: f64,
    preview_width: u32,
    preview_height: u32,
) -> Option<u32> {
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
    Some(frame / current.seg_frames.max(1))
}

fn hit_of(current: &Current, segment: u32, clips: Arc<Vec<ExportClip>>) -> Hit {
    let start_frame = segment * current.seg_frames.max(1);
    let end_frame = (start_frame + current.seg_frames.max(1)).min(current.total_frames);
    Hit {
        clips,
        segment,
        start: f64::from(start_frame) / current.fps.max(1e-6),
        end: f64::from(end_frame) / current.fps.max(1e-6),
    }
}

/// The chunk file for `segment`, named by its own key, under `project`.
pub fn chunk_path(project: &Path, key: u64, segment: u32) -> PathBuf {
    project
        .join("cache")
        .join("render")
        .join(format!("{key:016x}-{segment:05}.mp4"))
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
    let seg_frames = ((job.fps * SEGMENT_SECONDS).round() as u32).max(1);
    let total_frames = (job.duration * job.fps + 1e-6).floor() as u32;
    // What this document needs, and what each chunk is named by: here, on
    // the worker, and not on the window's thread - a long timeline's clips
    // read from disk and hashed there held the window for as long as it
    // took (audit 2026-12-23, finding 6).
    let segments = segments_for(&job.clips, job.duration, job.fps, seg_frames);
    if segments.is_empty() || total_frames == 0 {
        if let Ok(mut current) = shared.current.lock()
            && current.id == id
        {
            *current = Current::idle();
        }
        return;
    }
    let order = chunk_keys(job, &segments, seg_frames, total_frames);
    if let Ok(mut current) = shared.current.lock()
        && current.id == id
    {
        current.segments = order.len() as u32;
    }
    let keep: HashSet<PathBuf> = order
        .iter()
        .map(|(segment, key)| chunk_path(&job.project, *key, *segment))
        .collect();
    let monitor = Monitor::new();
    let mut ready = 0usize;
    let mut failed = 0usize;
    let mut built = 0usize;
    for (segment, key) in &order {
        if !still_current(shared, id) {
            return;
        }
        let target = chunk_path(&job.project, *key, *segment);
        if target.is_file() {
            let clips = cached_clips(job, *key, *segment, seg_frames, total_frames);
            mark_ready(shared, id, *segment, clips);
            ready += 1;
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
        match build_chunk(
            shared,
            id,
            job,
            *segment,
            *key,
            seg_frames,
            total_frames,
            &monitor,
        ) {
            Ok(()) => {
                let clips = cached_clips(job, *key, *segment, seg_frames, total_frames);
                mark_ready(shared, id, *segment, clips);
                ready += 1;
            }
            Err(error) => {
                if still_current(shared, id) {
                    log::warn!(
                        "pre-render: {} chunk {segment}: {error}",
                        job.project.display()
                    );
                }
                mark_failed(shared, id, *segment);
                failed += 1;
            }
        }
        built += 1;
        if built.is_multiple_of(SWEEP_EVERY) {
            sweep(&job.project, &keep);
        }
    }
    // Sweep leftovers and keep the folder within its budget. The keep set
    // is this job's chunks so a newly rendered timeline is never the one
    // swept out from under the playhead.
    sweep(&job.project, &keep);
    log::info!(
        "pre-render: {} finished, {ready} of {} chunks ready, {failed} failed",
        job.project.display(),
        order.len()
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
    key: u64,
    seg_frames: u32,
    total_frames: u32,
    monitor: &Monitor,
) -> Result<(), String> {
    let access = crate::projects::cache_access(&job.project);
    let _using_cache = access.read().unwrap_or_else(|e| e.into_inner());
    if !still_current(shared, id) {
        return Err("cancelled".to_owned());
    }
    let start_frame = segment * seg_frames;
    let end_frame = (start_frame + seg_frames).min(total_frames);
    if end_frame <= start_frame {
        return Ok(());
    }
    let target = chunk_path(&job.project, key, segment);
    if let Some(folder) = target.parent() {
        std::fs::create_dir_all(folder)
            .map_err(|error| format!("{}: {error}", folder.display()))?;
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
        keyint: 0,
        software_only: false,
        skip_encoder: None,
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
    if !still_current(shared, id) {
        let _ = std::fs::remove_file(&partial);
        return Err("cancelled".to_owned());
    }
    if target.exists() {
        let _ = std::fs::remove_file(&target);
    }
    std::fs::rename(&partial, &target).map_err(|error| format!("{}: {error}", target.display()))?;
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
fn cached_clips(
    job: &Job,
    key: u64,
    segment: u32,
    seg_frames: u32,
    total_frames: u32,
) -> Arc<Vec<ExportClip>> {
    let start_frame = segment * seg_frames;
    let end_frame = (start_frame + seg_frames).min(total_frames);
    let start = f64::from(start_frame) / job.fps;
    let duration = f64::from(end_frame.saturating_sub(start_frame).max(1)) / job.fps;
    let path = chunk_path(&job.project, key, segment);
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
        // A chunk that failed is not a chunk that is done: it is not in
        // `ready`, so it must not be in `done` either, or the progress and
        // the "ready/total" readout count a chunk the monitor can never
        // show (audit 2026-12-23, finding 2).
        current.failed.insert(segment);
        current.building = None;
        current.building_progress = 0.0;
    }
}

/// Removes half-written chunks and, once the folder is over budget, the
/// oldest files not in `keep`.
pub fn sweep(project: &Path, keep: &HashSet<PathBuf>) {
    let access = crate::projects::cache_access(project);
    let _using_cache = access.read().unwrap_or_else(|e| e.into_inner());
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
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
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
pub fn segments_for(clips: &[ExportClip], duration: f64, fps: f64, seg_frames: u32) -> Vec<u32> {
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
/// pictures, keyframes, a crop, a matte, a mask, a speed curve. Plain cuts
/// of proxy footage already play in real time and are left alone.
///
/// A chunk holds picture only, so nothing that is sound alone asks for one.
/// A layer or a transition has no file of its own - its treatment runs over
/// what is beneath it - so their empty `path` is not a reason to skip them.
/// Frame interpolation is not asked for here: only the export builds the
/// stand-in, so to the monitor such a clip is plain footage at its speed.
pub fn needs_render(clip: &ExportClip) -> bool {
    if clip.hidden {
        return false;
    }
    if matches!(clip.kind, ClipKind::Audio | ClipKind::SoundLayer) {
        return false;
    }
    let own_picture = matches!(clip.kind, ClipKind::Video | ClipKind::Image);
    if own_picture && clip.path.is_empty() {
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
        || !clip.masks.is_empty()
        || !clip.speed_curve.is_empty()
        || clip.kind == ClipKind::Layer
}

/// One clip that touches a chunk the document wants, and what it is made
/// of: its whole content as text, and the stamp of the file it reads.
struct Touching {
    /// The first and last chunk the clip covers.
    first: u32,
    last: u32,
    /// The clip as its `Debug` text: every field it has, so an edit to any
    /// of them - a keyframe, an effect's knob, a mask - is another key,
    /// and a field added to `ExportClip` is covered without a list here
    /// to keep in step.
    text: String,
    /// The file's size and modification time, to the nanosecond; zero for
    /// a clip with no file of its own.
    media: u64,
}

/// The key each wanted chunk is named by, in the order the worker builds
/// them: the chunk under the playhead first, then outward from it.
///
/// A key is the recipe, the cache's size, the rate, the colour and canvas,
/// the frame's settings, the chunk's own frames and every clip that
/// touches it - so an edit to one clip makes new the chunks that clip
/// touches and leaves the rest of the timeline's chunks standing, where
/// one fingerprint for the whole document threw every chunk away for an
/// edit to a caption at the far end (audit 2026-12-23, finding 5).
pub fn chunk_keys(
    job: &Job,
    segments: &[u32],
    seg_frames: u32,
    total_frames: u32,
) -> Vec<(u32, u64)> {
    let wanted: HashSet<u32> = segments.iter().copied().collect();
    let mut touching: Vec<Touching> = Vec::new();
    for clip in job.clips.iter() {
        // A chunk holds picture: a hidden clip draws nothing and a sound
        // clip nothing to see, so neither is part of what a chunk looks
        // like - and turning a track's sound up must not cost a chunk.
        if clip.hidden || matches!(clip.kind, ClipKind::Audio | ClipKind::SoundLayer) {
            continue;
        }
        let start = clip.start.max(0.0);
        let end = clip.start + clip.duration;
        if end <= start || total_frames == 0 || seg_frames == 0 {
            continue;
        }
        let first = ((start * job.fps).floor() as u32).min(total_frames - 1) / seg_frames;
        let last =
            (((end * job.fps) - 1e-6).floor().max(0.0) as u32).min(total_frames - 1) / seg_frames;
        if !(first..=last).any(|segment| wanted.contains(&segment)) {
            continue;
        }
        touching.push(Touching {
            first,
            last,
            text: format!("{clip:?}"),
            media: media_stamp(&clip.path),
        });
    }
    let settings = format!("{:?}", job.settings);
    let colour = format!("{:?}", job.color_space);
    let mut keys: Vec<(u32, u64)> = segments
        .iter()
        .map(|&segment| {
            let start_frame = segment * seg_frames;
            let end_frame = (start_frame + seg_frames).min(total_frames);
            // A stable hash: these names are the chunk files on disk, and
            // `DefaultHasher` is free to change between Rust releases - an
            // upgrade would then orphan every project's chunks at once.
            let mut hasher = crate::media::StableHasher::new();
            RECIPE.hash(&mut hasher);
            job.cache_width.hash(&mut hasher);
            job.cache_height.hash(&mut hasher);
            job.fps.to_bits().hash(&mut hasher);
            colour.hash(&mut hasher);
            job.canvas.hash(&mut hasher);
            settings.hash(&mut hasher);
            start_frame.hash(&mut hasher);
            end_frame.hash(&mut hasher);
            for clip in touching
                .iter()
                .filter(|clip| clip.first <= segment && segment <= clip.last)
            {
                clip.text.hash(&mut hasher);
                clip.media.hash(&mut hasher);
            }
            (segment, hasher.finish())
        })
        .collect();
    let anchor = ((job.playhead.max(0.0) * job.fps) as u32) / seg_frames.max(1);
    keys.sort_by_key(|(segment, _)| (segment.abs_diff(anchor), *segment));
    keys
}

/// The stamp of the file at `path`: its size and modification time, to the
/// nanosecond - two writes inside one second used to leave a chunk of the
/// first standing for the second. Zero for no file, or one that cannot be
/// stat'ed.
fn media_stamp(path: &str) -> u64 {
    if path.is_empty() {
        return 0;
    }
    let Ok(meta) = std::fs::metadata(path) else {
        return 0;
    };
    let mut hasher = crate::media::StableHasher::new();
    meta.len().hash(&mut hasher);
    if let Ok(modified) = meta.modified()
        && let Ok(since) = modified.duration_since(std::time::UNIX_EPOCH)
    {
        since.as_nanos().hash(&mut hasher);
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

    /// A job over `clips`, four seconds long at 30 fps, with the playhead
    /// at the start.
    fn job(clips: Vec<ExportClip>) -> Job {
        use std::num::NonZeroU32;
        Job {
            project: std::env::temp_dir().join("concat-render-cache-keys"),
            clips: Arc::new(clips),
            settings: concat_doc::model::Frame {
                width: NonZeroU32::new(1920).expect("width"),
                height: NonZeroU32::new(1080).expect("height"),
                rate: concat_doc::Rate::FPS_30,
                canvas: concat_doc::model::Color::BLACK,
                color: concat_doc::model::ColorSpace::Sdr,
            },
            rate: FrameRate::THIRTY,
            fps: 30.0,
            duration: 4.0,
            cache_width: 1920,
            cache_height: 1080,
            color_space: ColorSpace::Sdr,
            canvas: [0, 0, 0, 255],
            playhead: 0.0,
        }
    }

    /// The keys of the chunks `segments` names, by segment.
    fn keys(job: &Job, segments: &[u32]) -> HashMap<u32, u64> {
        chunk_keys(job, segments, 60, 120).into_iter().collect()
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
    fn a_layer_and_a_transition_are_rendered_though_they_have_no_file() {
        // Neither carries a path of its own: the treatment runs over what
        // is beneath. Both used to be skipped for that reason alone, so a
        // timeline's adjustments and transitions were never pre-rendered.
        let mut layer = ExportClip::blank(ClipKind::Layer, 0.0, 2.0, 1);
        layer.path.clear();
        assert!(needs_render(&layer));

        let mut transition = ExportClip::blank(ClipKind::Transition, 0.0, 1.0, 2);
        transition.path.clear();
        assert!(needs_render(&transition));

        // A picture with no file draws nothing and asks for nothing.
        let mut missing = clip(2.0);
        missing.path.clear();
        assert!(!needs_render(&missing));
    }

    #[test]
    fn masks_ask_for_a_render_and_frame_interpolation_does_not() {
        use concat_core::animate::RidingMask;
        use concat_core::mask::{ShapeMask, StackedMask};

        let mut masked = clip(2.0);
        masked
            .masks
            .push(RidingMask::still(StackedMask::adding(ShapeMask::default())));
        assert!(needs_render(&masked), "a mask is drawn by the compositor");

        // Only the export builds the interpolated stand-in; to the monitor
        // such a clip is plain footage, so it used to trigger a whole
        // chunk of pre-rendering for nothing.
        let mut interpolated = clip(2.0);
        interpolated.frame_interp = true;
        assert!(!needs_render(&interpolated));
    }

    #[test]
    fn sound_alone_never_asks_for_a_chunk() {
        // A chunk holds picture only: an audible clip with effects used to
        // have its stretch rendered as silent video.
        let mut treated = clip(2.0);
        treated.kind = ClipKind::Audio;
        treated.opacity = 0.5;
        treated.filter_chain = "aecho=0.8:0.9:1000:0.3".to_owned();
        assert!(!needs_render(&treated));

        let mut layer = ExportClip::blank(ClipKind::SoundLayer, 0.0, 2.0, 1);
        layer.filter_chain = "acompressor".to_owned();
        assert!(!needs_render(&layer));
    }

    #[test]
    fn a_failed_chunk_is_never_counted_as_ready() {
        let shared = Shared::default();
        {
            let mut current = shared.current.lock().expect("the cache's state");
            current.id = 7;
            current.segments = 2;
        }
        mark_ready(&shared, 7, 0, Arc::new(vec![clip(1.0)]));
        mark_failed(&shared, 7, 1);
        let report = shared.current.lock().expect("the cache's state").report();
        assert_eq!(report.ready, 1);
        assert_eq!(report.total, 2);
        assert!(!report.complete, "a chunk that failed is not a chunk ready");
        assert!(!report.building);
        assert!((report.progress - 0.5).abs() < 1e-6, "{}", report.progress);
    }

    /// Two clips, one in each chunk: an edit to the far one leaves the
    /// near one's key alone, and an edit to the near one changes it. One
    /// fingerprint for the whole document threw both away.
    #[test]
    fn a_chunk_key_follows_only_the_clips_that_touch_it() {
        let mut near = clip(2.0);
        near.opacity = 0.8;
        let mut far = clip(2.0);
        far.start = 2.0;
        far.opacity = 0.8;
        let segments = [0, 1];
        let both = keys(&job(vec![near.clone(), far.clone()]), &segments);
        assert_eq!(both.len(), 2);
        assert_ne!(both[&0], both[&1], "different clips, different keys");

        // The same document again is the same keys.
        let again = keys(&job(vec![near.clone(), far.clone()]), &segments);
        assert_eq!(both, again);

        // An edit at the far end costs the far chunk only.
        let mut moved = far.clone();
        moved.rotation = 3.0;
        let edited = keys(&job(vec![near.clone(), moved]), &segments);
        assert_eq!(edited[&0], both[&0], "the near chunk still stands");
        assert_ne!(edited[&1], both[&1]);

        // An edit to the near clip costs the near chunk.
        let mut nearer = near.clone();
        nearer.rotation = 3.0;
        let edited = keys(&job(vec![nearer, far.clone()]), &segments);
        assert_ne!(edited[&0], both[&0]);

        // A sound clip is not part of what a chunk looks like: adding one
        // over the picture, or turning it up, costs no chunk. (Turning the
        // picture clip itself into sound does - the chunk no longer shows
        // it.)
        let mut loud = clip(2.0);
        loud.kind = ClipKind::Audio;
        loud.volume = 2.0;
        let edited = keys(&job(vec![near.clone(), far.clone(), loud]), &segments);
        assert_eq!(edited[&0], both[&0]);
        assert_eq!(edited[&1], both[&1]);
    }

    /// A file replaced on disk is another chunk, though nothing in the
    /// document says so.
    #[test]
    fn a_chunk_key_follows_the_file_it_reads() {
        let dir = std::env::temp_dir().join(format!("concat-render-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let media = dir.join("clip.mp4");
        std::fs::write(&media, b"one").expect("writes");
        let mut reading = clip(2.0);
        reading.path = media.to_string_lossy().into_owned();
        reading.opacity = 0.8;
        let segments = [0];
        let first = keys(&job(vec![reading.clone()]), &segments)[&0];
        std::fs::write(&media, b"one more byte").expect("writes");
        let second = keys(&job(vec![reading.clone()]), &segments)[&0];
        assert_ne!(first, second, "a changed file is another chunk");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The chunk under the playhead is built first, then outward from it.
    #[test]
    fn chunks_are_built_from_the_playhead_outwards() {
        let mut near = clip(2.0);
        near.opacity = 0.8;
        let mut middle = clip(2.0);
        middle.start = 2.0;
        middle.opacity = 0.8;
        let mut far = clip(2.0);
        far.start = 4.0;
        far.opacity = 0.8;
        let mut asked = job(vec![near, middle, far]);
        asked.duration = 6.0;
        let segments = [0, 1, 2];
        let order: Vec<u32> = chunk_keys(&asked, &segments, 60, 180)
            .into_iter()
            .map(|(segment, _)| segment)
            .collect();
        assert_eq!(order, [0, 1, 2], "the playhead at the start");
        asked.playhead = 5.0;
        let order: Vec<u32> = chunk_keys(&asked, &segments, 60, 180)
            .into_iter()
            .map(|(segment, _)| segment)
            .collect();
        assert_eq!(order, [2, 1, 0], "the playhead at the end");
        asked.playhead = 2.5;
        let order: Vec<u32> = chunk_keys(&asked, &segments, 60, 180)
            .into_iter()
            .map(|(segment, _)| segment)
            .collect();
        assert_eq!(order, [1, 0, 2], "the playhead in the middle");
    }
}
