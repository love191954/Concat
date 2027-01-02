// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! Proxies: a smaller copy of every video, written once into the project's
//! cache, with every frame a keyframe, that scrubbing, playback and the
//! filmstrips read instead of the original.
//!
//! Two costs, one copy. A 4K file decodes at a few frames a second on a
//! laptop without hardware decode; its half-size, 1080p copy at dozens,
//! and at the half-size monitor it is now shown at its own resolution
//! instead of being enlarged from a 540p blur. And a camera's or a phone's
//! file has a keyframe every second or two, so the frame under a scrub is
//! decoded from the keyframe before it through every frame between: on a
//! 1080x1920 phone clip, 440 ms a jump on an i5-6400, which is a scrub
//! that lags the hand. The copy has every frame a keyframe (see
//! [`EncodeOptions::intra`]), so any frame is one decode and every video
//! gets one, whatever its size: the seek is as slow on an HD file as on a
//! 4K one.
//!
//! Written on the scheduler's proxy lane - one at a time, on two threads,
//! so the machine stays usable meanwhile - and adopted into the reader
//! pool as the file's stand-in. A 4K-or-larger proxy takes the higher
//! `ProxyHigh` lane: still background work and still one proxy at a time,
//! but ahead of filmstrips and cards so a 4K timeline gets its affordable
//! picture as soon as possible. Its decode prefers the platform decoder
//! when one is enabled; smaller proxies stay on two software threads so
//! they do not take the GPU from playback. A request that asks for the proxy
//! reads it; the resting monitor and the export never do, and see the original.
//! The copy is named after the file's path, size and modification time, so
//! a file replaced on disk gets a fresh one and the old copy is swept with
//! the rest of the cache.

use std::collections::HashSet;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use concat_core::frame::Signal;
use concat_media::decode::{DecodeOptions, Decoder, FrameSource};
use concat_media::{ColorRange, EncodeOptions, Encoder, FrameSink, Priority, RateMode, VideoCodec};

/// A source's long side is halved for its proxy, the way Final Cut's
/// default 50% proxy halves 4K to a 1080p copy that the half-size monitor
/// shows pixel for pixel, never shorter than [`SHORTEST_LONG_SIDE`] and
/// never longer than [`LONGEST_LONG_SIDE`] (so 6K and 8K stay 1080p).
const DIVISOR: u32 = 2;
const SHORTEST_LONG_SIDE: u32 = 960;
const LONGEST_LONG_SIDE: u32 = 1920;
/// A source whose long side is at least this tall is 4K: its proxy is
/// queued on [`Priority::ProxyHigh`] and may use the platform decoder.
const UHD_LONG_SIDE: u32 = 3840;

/// The scheduler lane a proxy for a `width` by `height` file belongs on.
pub fn priority_for(width: u32, height: u32) -> Priority {
    if width.max(height) >= UHD_LONG_SIDE {
        Priority::ProxyHigh
    } else {
        Priority::Proxy
    }
}

/// Where a source stands on its proxy, as [`prepare`] reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// The file has no picture or cannot be stat'ed, so it gets no proxy.
    None,
    /// Queued on the scheduler, waiting for its worker.
    Queued,
    /// Being written now.
    Building,
    /// Complete and adopted by the reader pool.
    Ready,
}

/// What [`prepare`] found after asking for a proxy.
#[derive(Clone, Debug)]
pub struct Report {
    /// Where the proxy stands after the call.
    pub state: State,
    /// Whether the copy was already on disk before this call, so the call
    /// only adopted it - the cache-first path.
    pub cached: bool,
    /// The proxy's pixel width; zero when the file gets none.
    pub width: u32,
    /// The proxy's pixel height; zero when the file gets none.
    pub height: u32,
    /// 0 to 1: 1 when ready, the running fraction while building, 0 when
    /// queued or unavailable.
    pub progress: f32,
    /// Where the copy lives or will live, when the file gets one.
    pub path: Option<PathBuf>,
}

/// What a proxy is written as, in its name: a copy written to another
/// recipe is another copy. Bumped when the recipe changes, so the copies
/// an earlier build wrote - a keyframe every two seconds, before this -
/// are written again and the old ones swept.
const RECIPE: &str = "intra-h264-1080-1";

/// Whether a `width` by `height` file is worth a proxy: every video with
/// a picture. The seek a proxy saves costs as much on an HD file as on a
/// 4K one; only the decode it saves grows with the size.
pub fn wanted(width: u32, height: u32) -> bool {
    width > 0 && height > 0
}

/// The proxy's size for a `width` by `height` original: half the long
/// side, not under [`SHORTEST_LONG_SIDE`] and not over
/// [`LONGEST_LONG_SIDE`] or the original, the aspect kept, both sides
/// even.
pub fn size_for(width: u32, height: u32) -> (u32, u32) {
    let (width, height) = (width.max(2), height.max(2));
    let long = width.max(height);
    let target = (long / DIVISOR)
        .clamp(SHORTEST_LONG_SIDE, LONGEST_LONG_SIDE)
        .min(long);
    let scale = f64::from(target) / f64::from(long);
    let side = |px: u32| (((f64::from(px) * scale).round() as u32) & !1).max(2);
    (side(width), side(height))
}

/// Where the proxy of `media` lives under `project`: named by the file's
/// path, size and modification time, and by the range it is read as,
/// since the copy is written from the corrected picture and a correction
/// changed is a different copy - and by whether the file is HDR, whose
/// proxy keeps its signal, so the tone-mapped copies earlier builds wrote
/// of one are written again. None for a file that cannot be stat'ed,
/// which cannot be read either.
pub fn path_for(
    project: &Path,
    media: &str,
    range: Option<ColorRange>,
    hdr: bool,
) -> Option<PathBuf> {
    let meta = std::fs::metadata(media).ok()?;
    let mut hasher = crate::media::StableHasher::new();
    RECIPE.hash(&mut hasher);
    media.hash(&mut hasher);
    meta.len().hash(&mut hasher);
    if let Some(range) = range {
        range.name().hash(&mut hasher);
    }
    if hdr {
        "hdr".hash(&mut hasher);
    }
    if let Ok(modified) = meta.modified()
        && let Ok(since) = modified.duration_since(std::time::UNIX_EPOCH)
    {
        // To the nanosecond: two writes inside one second used to leave a
        // proxy of the first standing for the second.
        since.as_nanos().hash(&mut hasher);
    }
    Some(
        project
            .join("cache")
            .join("proxy")
            .join(format!("{:016x}.mp4", hasher.finish())),
    )
}

/// The name `target`'s proxy is written under before it is moved into
/// place: beside the target, under a name the muxer still knows the format
/// of. A sweep deletes every `.mp4` it is not told to keep, so the writer
/// registers this alongside the target - see [`ensure`].
pub fn partial_of(target: &Path) -> PathBuf {
    target.with_extension("part.mp4")
}

/// The proxy of `media` under `project`, read as `range`, when it has
/// been written - an HDR one or an SDR one, whichever there is: a
/// filmstrip reads either.
pub fn existing(project: &Path, media: &str, range: Option<ColorRange>) -> Option<PathBuf> {
    [true, false]
        .into_iter()
        .filter_map(|hdr| path_for(project, media, range, hdr))
        .find(|path| path.is_file())
}

/// Sees to it that `media` - `width` by `height`, read as `range` - has
/// a proxy when it is worth one: an existing copy is adopted into the
/// reader pool at once; otherwise one is queued to be written on the
/// proxy lane and adopted when done. Asking again while it is being
/// written is free. Returns whether the file has, or will have, a proxy.
pub fn ensure(
    project: &Path,
    media: &str,
    width: u32,
    height: u32,
    range: Option<ColorRange>,
    hdr: bool,
) -> bool {
    if !wanted(width, height) {
        return false;
    }
    let Some(target) = path_for(project, media, range, hdr) else {
        return false;
    };
    let access = crate::projects::cache_access(project);
    let _using_cache = access.read().unwrap_or_else(|e| e.into_inner());
    let pool = crate::scheduler().pool();
    if target.is_file() {
        if pool.proxy_of(Path::new(media)).as_deref() != Some(target.as_path()) {
            pool.adopt_proxy(Path::new(media), target);
        }
        return true;
    }
    let writing = writing();
    let partial = partial_of(&target);
    {
        let mut writing = writing
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !writing.insert(target.clone()) {
            return true;
        }
        // The sweep takes every `.mp4` in the folder it is not told to keep,
        // and the copy is written under this name before it is moved into
        // place: registered as well, or a sweep while a copy is being
        // written takes the half-written file away and no proxy ever
        // arrives (audit 2026-12-23, finding 1).
        writing.insert(partial.clone());
    }
    let source = media.to_owned();
    let size = size_for(width, height);
    let priority = priority_for(width, height);
    set_progress(&target, &source, Some(0.0));
    let worker_access = std::sync::Arc::clone(&access);
    crate::scheduler().submit(priority, move || {
        let _using_cache = worker_access.read().unwrap_or_else(|e| e.into_inner());
        let written = write(&source, &target, size, range);
        set_progress(&target, &source, None);
        match written {
            Ok(()) => {
                crate::scheduler()
                    .pool()
                    .adopt_proxy(Path::new(&source), target.clone());
                log::info!("{source}: proxy written to {}", target.display());
            }
            Err(error) => log::warn!("{source}: no proxy: {error}"),
        }
        let mut writing = writing
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        writing.remove(&target);
        writing.remove(&partial);
        // A copy asked to stop has stopped: a later ask for the same file
        // is a new copy, and must not be stopped by the old request.
        cancelled()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&target);
    });
    true
}

/// Asks for `media`'s proxy and reports where it stands, for callers that
/// need to tell a cache hit from a build in progress (the headless API's
/// `proxy.ensure`). A copy already in the cache is adopted immediately and
/// reports `Ready` with `cached: true`.
pub fn prepare(
    project: &Path,
    media: &str,
    width: u32,
    height: u32,
    range: Option<ColorRange>,
    hdr: bool,
) -> Report {
    let target = if wanted(width, height) {
        path_for(project, media, range, hdr)
    } else {
        None
    };
    let existed = target.as_ref().is_some_and(|path| path.is_file());
    let queued = ensure(project, media, width, height, range, hdr);
    let Some(target) = target.filter(|_| queued) else {
        return Report {
            state: State::None,
            cached: false,
            width: 0,
            height: 0,
            progress: 0.0,
            path: None,
        };
    };
    let (proxy_width, proxy_height) = size_for(width, height);
    if target.is_file() {
        return Report {
            state: State::Ready,
            cached: existed,
            width: proxy_width,
            height: proxy_height,
            progress: 1.0,
            path: Some(target),
        };
    }
    let (state, progress) = match progress(media) {
        Some(fraction) if fraction > 0.0 => (State::Building, fraction),
        Some(_) => (State::Queued, 0.0),
        // The job failed and removed its partial file between the checks.
        None => (State::None, 0.0),
    };
    Report {
        state,
        cached: false,
        width: proxy_width,
        height: proxy_height,
        progress,
        path: Some(target),
    }
}

/// The proxies being written now, by target, so one is never queued
/// twice and a sweep leaves it for its writer to finish.
fn writing() -> &'static Mutex<HashSet<PathBuf>> {
    static WRITING: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    WRITING.get_or_init(|| Mutex::new(HashSet::new()))
}

/// The proxies asked to stop, by target: a project that closed, or a file
/// that left it, while its copy was still being written. The writer sees
/// it between two frames, drops what it has and removes its partial file.
fn cancelled() -> &'static Mutex<HashSet<PathBuf>> {
    static CANCELLED: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    CANCELLED.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Whether the copy being written to `target` has been asked to stop.
fn is_cancelled(target: &Path) -> bool {
    cancelled()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains(target)
}

/// Asks for every proxy being written under `project` to stop: the project
/// is closing, and a copy of a file it no longer holds is a copy nobody
/// will read. Only what is being written now is asked; a copy that starts
/// later is a new one.
pub fn cancel_under(project: &Path) {
    let folder = project.join("cache").join("proxy");
    let writing = writing()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut cancelled = cancelled()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    for target in writing.iter() {
        if target.starts_with(&folder) {
            cancelled.insert(target.clone());
        }
    }
}

/// Asks for every proxy being written to stop - the window is going away,
/// and a copy half written is a copy that will be written again.
pub fn cancel_all() {
    let writing = writing()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut cancelled = cancelled()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    cancelled.extend(writing.iter().cloned());
}

/// How far each copy being written is, 0 to 1, by the file it is written
/// to, with the media it stands in for beside it. Keyed by the target and
/// not by the media: one file can be asked for twice over - read as
/// another range, or as HDR and as SDR - and each copy has a progress of
/// its own, where keyed by the media they wrote over each other's. What a
/// card says while a scrub over the file still lags.
fn preparing() -> &'static Mutex<std::collections::HashMap<PathBuf, (String, f32)>> {
    static PREPARING: OnceLock<Mutex<std::collections::HashMap<PathBuf, (String, f32)>>> =
        OnceLock::new();
    PREPARING.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

/// How far the proxy of the file at `media` is, 0 to 1, while it is queued
/// or being written; None once it is there, or for a file that gets none.
pub fn progress(media: &str) -> Option<f32> {
    preparing()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .values()
        .find(|(source, _)| source == media)
        .map(|(_, fraction)| *fraction)
}

/// How far the copy being written to `target` is, 0 to 1; None when
/// nothing is writing it.
pub fn progress_of(target: &Path) -> Option<f32> {
    preparing()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(target)
        .map(|(_, fraction)| *fraction)
}

/// Whether any proxy is queued or being written: while one is, a window
/// showing [`progress`] has something to redraw.
pub fn any_preparing() -> bool {
    !preparing()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .is_empty()
}

fn set_progress(target: &Path, media: &str, done: Option<f32>) {
    let mut preparing = preparing()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match done {
        Some(fraction) => {
            preparing.insert(
                target.to_path_buf(),
                (media.to_owned(), fraction.clamp(0.0, 1.0)),
            );
        }
        None => {
            preparing.remove(target);
        }
    }
}

/// Removes the proxies under `project` that `keep` does not name: the
/// copies of media no longer in the project, or read as a range they no
/// longer are. Nothing else sweeps this folder, and there is a proxy of
/// every video the project ever held (audit 2026-09-23, #15). One being
/// written is left for its writer - the target and the `.part.mp4` it is
/// written under are both registered while it is.
/// Returns how many files went.
pub fn sweep(project: &Path, keep: &HashSet<PathBuf>) -> usize {
    let access = crate::projects::cache_access(project);
    let _using_cache = access.read().unwrap_or_else(|e| e.into_inner());
    let dir = project.join("cache").join("proxy");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return 0;
    };
    let writing = writing()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // A copy still being written for a file the project no longer holds is
    // asked to stop: nothing will read it, and it is taking the proxy lane
    // from the copies that will be.
    {
        let mut cancelled = cancelled()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for target in writing.iter() {
            if target.starts_with(&dir) && !keep.contains(target) {
                cancelled.insert(target.clone());
            }
        }
    }
    let mut removed = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|extension| extension == "mp4")
            && !keep.contains(&path)
            && !writing.contains(&path)
            && std::fs::remove_file(&path).is_ok()
        {
            removed += 1;
        }
    }
    removed
}

/// Writes the proxy of `source`, read as `range`, at `size` to `target`:
/// H.264 in High profile, every frame a keyframe, two threads, into a
/// temporary name that is moved into place only when whole, so a copy that
/// is there is a copy that is complete. The copy is tagged video range and
/// converted to match, so it is read as it is and needs no correction of
/// its own. An HDR source's copy keeps its signal - HEVC in ten bits, HLG
/// or PQ as the source is, on the hardware encoder where there is one - so
/// an HDR timeline plays it as the original draws when paused.
pub fn write(
    source: &str,
    target: &Path,
    (width, height): (u32, u32),
    range: Option<ColorRange>,
) -> Result<(), String> {
    match write_once(source, target, (width, height), range, false) {
        Ok(()) => Ok(()),
        Err(Stopped::Said(reason)) => Err(reason),
        Err(Stopped::Stalled(detail)) => {
            // A hardware encoder that stopped taking frames part way
            // through left a file it will never finish: the copy is
            // started again on the CPU's encoder rather than dropped.
            log::warn!("{source}: {detail}; writing the proxy again on the software encoder");
            write_once(source, target, (width, height), range, true).map_err(
                |stopped| match stopped {
                    Stopped::Said(reason) => reason,
                    Stopped::Stalled(detail) => format!(
                        "the hardware encoder stopped taking frames part way through, and the \
                         software encoder the copy went on with failed too: {detail}"
                    ),
                },
            )
        }
    }
}

/// Why a copy stopped being written.
enum Stopped {
    /// Its reason, in words.
    Said(String),
    /// The platform's hardware encoder stopped taking frames part way
    /// through.
    Stalled(String),
}

/// One pass at writing the copy: as asked, or on the CPU's encoder alone
/// when `software_only` is set - the second pass after the hardware
/// encoder stopped taking frames.
fn write_once(
    source: &str,
    target: &Path,
    (width, height): (u32, u32),
    range: Option<ColorRange>,
    software_only: bool,
) -> Result<(), Stopped> {
    let info = concat_media::probe(source).map_err(|error| Stopped::Said(error.to_string()))?;
    let (rate, signal) = info
        .video
        .as_ref()
        .map(|video| (video.frame_rate, video.signal))
        .ok_or_else(|| Stopped::Said("no video stream".to_owned()))?;
    // A proxy has no alpha channel, so a see-through file's copy would
    // play with its clear parts black, over everything below it. Such a
    // file plays from itself.
    if info.video.as_ref().is_some_and(|video| video.alpha) {
        return Err(Stopped::Said(
            "its picture has an alpha channel, which a proxy would lose".to_owned(),
        ));
    }
    let hdr = matches!(signal, Signal::Hlg | Signal::Pq);
    let source_uhd = info
        .video
        .as_ref()
        .is_some_and(|video| video.width.max(video.height) >= UHD_LONG_SIDE);
    if let Some(folder) = target.parent() {
        std::fs::create_dir_all(folder)
            .map_err(|error| Stopped::Said(format!("{}: {error}", folder.display())))?;
    }
    // Written beside the target under a name the muxer still knows the
    // format of, and moved into place only when whole.
    let partial = partial_of(target);
    let mut options = DecodeOptions::default()
        .scaled_to(width, height)
        .threaded(2)
        .in_range(range)
        .deep(hdr);
    // HD proxies stay two software threads so they never take the GPU from
    // playback; a 4K source's proxy prefers the platform decoder (still
    // falling back to software on failure) so its build finishes sooner.
    if !source_uhd {
        options = options.in_software();
    }
    let mut decoder =
        Decoder::open(source, &options).map_err(|error| Stopped::Said(error.to_string()))?;
    let encoding = EncodeOptions {
        codec: if hdr {
            VideoCodec::Hevc
        } else {
            VideoCodec::H264
        },
        preset: "veryfast".to_owned(),
        // 18 keeps a 1080p proxy visually clean at 100% and still decodes
        // far faster than the 4K camera file it stands in for.
        crf: if hdr { 23 } else { 18 },
        // A proxy is a working copy: the CRF says how good, and no
        // bitrate target ever applies to it.
        rate_mode: RateMode::Vbr,
        bitrate_kbps: 0,
        ten_bit: false,
        color_range: ColorRange::Limited,
        // A hardware H.264 encoder writes the copy several times faster and
        // leaves the CPU for the editor; H.264 in software is the fallback.
        // HEVC in ten bits costs the CPU far more than H.264 does; the
        // media engine does it for nothing where there is one.
        hardware: true,
        threads: 2,
        // Every frame a keyframe is what a scrub wants, and what an SDR
        // copy gets. Ten-bit HEVC keyframes cost far more than H.264's, so
        // an HDR copy is not all-intra - but it is still jumped about in,
        // so it is given a keyframe every second rather than the hundreds
        // of frames the hardware encoders space them at by default.
        intra: !hdr,
        keyint: if hdr {
            (rate.fps().as_f64().round() as u32).max(1)
        } else {
            0
        },
        software_only,
        skip_encoder: None,
    };
    let mut encoder = if hdr {
        Encoder::create_hdr(&partial, width, height, rate, &encoding, signal)
    } else {
        Encoder::create(&partial, width, height, rate, &encoding)
    }
    .map_err(|error| Stopped::Said(error.to_string()))?;
    // How many frames to expect, for the card's progress; a file whose
    // length is unknown says nothing until it is done.
    let expected = info
        .duration
        .map(|duration| duration.as_f64() * rate.fps().as_f64())
        .filter(|frames| *frames >= 1.0);
    let result = (|| {
        let mut written = 0u64;
        while let Some(frame) = decoder
            .next_frame()
            .map_err(|error| Stopped::Said(error.to_string()))?
        {
            // Asked to stop - the project closed, or the file left it:
            // what has been written is dropped rather than finished for a
            // reader that is not there.
            if is_cancelled(target) {
                return Err(Stopped::Said("cancelled".to_owned()));
            }
            if let Err(error) = encoder.write_frame(&frame) {
                return Err(if error.stalled_on_hardware() {
                    Stopped::Stalled(error.to_string())
                } else {
                    Stopped::Said(error.to_string())
                });
            }
            written += 1;
            // A percent at a time: the lock is shared with the window,
            // which reads it on every publish of the bin.
            if let Some(expected) = expected
                && written.is_multiple_of((expected / 100.0).ceil().max(1.0) as u64)
            {
                set_progress(target, source, Some((written as f64 / expected) as f32));
            }
        }
        encoder.finish().map_err(|error| {
            if error.stalled_on_hardware() {
                Stopped::Stalled(error.to_string())
            } else {
                Stopped::Said(error.to_string())
            }
        })
    })();
    // Windows will not rename or delete a file something still holds open,
    // and a finished encoder keeps its output open until it is dropped.
    drop(encoder);
    drop(decoder);
    match result {
        Ok(()) => std::fs::rename(&partial, target)
            .map_err(|error| Stopped::Said(format!("{}: {error}", target.display()))),
        Err(error) => {
            let _ = std::fs::remove_file(&partial);
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An HDR file's proxy keeps its signal: HEVC, HLG as the file is,
    /// its grey coming back as the same signal - under a name of its own,
    /// so the tone-mapped copy an earlier build wrote is written again.
    #[test]
    fn an_hdr_file_gets_an_hdr_proxy() {
        use concat_core::frame::{Depth, Frame};
        use concat_core::time::FrameRate;
        if !VideoCodec::Hevc.available() {
            eprintln!("no HEVC encoder in the linked FFmpeg; skipped");
            return;
        }
        let dir = std::env::temp_dir().join(format!("concat-proxy-hdr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let media = dir.join("iphone.mp4");
        let value = (0.6f64 * 65_535.0).round() as u16;
        {
            let encoder = Encoder::create_hdr(
                &media,
                640,
                360,
                FrameRate::THIRTY,
                &EncodeOptions {
                    codec: VideoCodec::Hevc,
                    preset: "ultrafast".to_owned(),
                    hardware: false,
                    ..EncodeOptions::default()
                },
                Signal::Hlg,
            );
            let mut encoder = match encoder {
                Ok(encoder) => encoder,
                Err(error) if VideoCodec::Hevc.ten_bit_only_on_hardware() => {
                    eprintln!("no ten-bit HEVC encoder opens here ({error}); skipped");
                    return;
                }
                Err(error) => panic!("encodes: {error}"),
            };
            let pixel: Vec<u8> = [value, value, value, u16::MAX]
                .iter()
                .flat_map(|channel| channel.to_le_bytes())
                .collect();
            let frame = Frame::from_rgba64(640, 360, pixel.repeat(640 * 360), Signal::Hlg)
                .expect("a deep frame");
            for _ in 0..6 {
                encoder.write_frame(&frame).expect("writes");
            }
            encoder.finish().expect("finishes");
        }
        let source = media.to_string_lossy().into_owned();
        let project = dir.join("project");
        let target = path_for(&project, &source, None, true).expect("a path");
        assert_ne!(
            Some(&target),
            path_for(&project, &source, None, false).as_ref()
        );
        write(&source, &target, (320, 180), None).expect("writes the proxy");
        let info = concat_media::probe(&target).expect("probes");
        let video = info.video.expect("has pictures");
        assert_eq!((video.codec.as_str(), video.signal), ("hevc", Signal::Hlg));
        let mut decoder =
            Decoder::open(&target, &DecodeOptions::default().deep(true)).expect("opens");
        let frame = decoder.next_frame().expect("decodes").expect("a frame");
        assert_eq!(frame.depth(), Depth::Sixteen);
        let at = ((90 * 320 + 160) * 8) as usize;
        let got = u16::from_le_bytes([frame.pixels()[at], frame.pixels()[at + 1]]);
        assert!(
            got.abs_diff(value) < 1_000,
            "the HLG grey {value} came back {got}"
        );
        assert_eq!(existing(&project, &source, None), Some(target));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn every_video_with_a_picture_gets_a_proxy() {
        assert!(wanted(1920, 1080));
        assert!(wanted(1080, 1920));
        assert!(wanted(1280, 720));
        assert!(wanted(3840, 2160));
        assert!(!wanted(0, 0));
    }

    /// A file with an alpha channel gets no proxy: the copy would be
    /// opaque, and play black where the file is clear.
    #[test]
    fn a_file_with_alpha_gets_no_proxy() {
        let source = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../concat-media/fixtures/alpha-vp9.webm"
        );
        let dir = std::env::temp_dir().join(format!("concat-proxy-alpha-{}", std::process::id()));
        let target = dir.join("proxy.mp4");
        assert!(write(source, &target, (64, 64), None).is_err());
        assert!(!target.exists(), "nothing written");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A proxy's every frame is a keyframe, so a scrub anywhere in it is
    /// one decode, never a walk from a keyframe seconds back.
    #[test]
    fn a_proxy_has_every_frame_a_keyframe() {
        use concat_core::frame::Frame;
        use concat_core::time::FrameRate;
        let dir = std::env::temp_dir().join(format!("concat-proxy-intra-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let media = dir.join("phone.mp4");
        {
            let mut encoder = Encoder::create(
                &media,
                320,
                576,
                FrameRate::THIRTY,
                &EncodeOptions {
                    codec: VideoCodec::Mpeg4,
                    preset: "ultrafast".to_owned(),
                    hardware: false,
                    ..EncodeOptions::default()
                },
            )
            .expect("encodes");
            for index in 0..90u8 {
                let mut frame = Frame::black(320, 576);
                frame.fill([index.wrapping_mul(3), 40, 160, 255]);
                encoder.write_frame(&frame).expect("writes");
            }
            encoder.finish().expect("finishes");
        }
        let source = media.to_string_lossy().into_owned();
        let target = dir.join("proxy.mp4");
        write(&source, &target, size_for(320, 576), None).expect("writes the proxy");
        let info = concat_media::probe(&target).expect("probes");
        let video = info.video.expect("has pictures");
        assert_eq!(
            video.keyframes.len(),
            90,
            "every one of the 90 frames is a keyframe"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_proxy_is_half_the_long_side_capped_at_1080p() {
        // Half of 4K is 1080p; bigger files are capped there and smaller
        // ones never fall below 960 with no upscaling.
        assert_eq!(size_for(3840, 2160), (1920, 1080));
        assert_eq!(size_for(7680, 4320), (1920, 1080));
        // A tall file keeps its way up.
        assert_eq!(size_for(2160, 3840), (1080, 1920));
        assert_eq!(size_for(2560, 1440), (1280, 720));
        assert_eq!(size_for(640, 480), (640, 480));
        // Odd sizes come out even, and nothing is ever under two.
        let (w, h) = size_for(3841, 2161);
        assert!(w % 2 == 0 && h % 2 == 0);
        assert_eq!(size_for(1, 1), (2, 2));
        // 4K and larger proxies take the high lane; HD ones the ordinary one.
        assert_eq!(priority_for(3840, 2160), Priority::ProxyHigh);
        assert_eq!(priority_for(2160, 3840), Priority::ProxyHigh);
        assert_eq!(priority_for(7680, 4320), Priority::ProxyHigh);
        assert_eq!(priority_for(1920, 1080), Priority::Proxy);
        assert_eq!(priority_for(2560, 1440), Priority::Proxy);
    }

    /// A cached copy is adopted at once and reported as a cache hit; a
    /// file with no picture reports no proxy.
    #[test]
    fn prepare_reports_cache_hits_and_missing_pictures() {
        let dir = std::env::temp_dir().join(format!("concat-proxy-report-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let project = dir.join("project");
        let media = dir.join("clip.mp4");
        std::fs::write(&media, b"not a video").expect("writes");
        let source = media.to_string_lossy().into_owned();
        let target = path_for(&project, &source, None, false).expect("a path");
        std::fs::create_dir_all(target.parent().expect("parent")).expect("cache dir");
        std::fs::write(&target, b"cached").expect("cached proxy");
        let report = prepare(&project, &source, 1920, 1080, None, false);
        assert_eq!(report.state, State::Ready);
        assert!(report.cached);
        assert_eq!((report.width, report.height), (960, 540));
        assert_eq!(report.progress, 1.0);
        let none = prepare(&project, &source, 0, 0, None, false);
        assert_eq!(none.state, State::None);
        assert!(!none.cached);
        assert!(none.path.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A proxy written from a file larger than HD is a quarter of it, is
    /// adopted by the pool, and serves a moving request while the paused
    /// one still reads the original.
    #[test]
    fn a_written_proxy_is_read_for_a_moving_picture_only() {
        use concat_core::frame::Frame;
        use concat_core::time::FrameRate;
        let dir = std::env::temp_dir().join(format!("concat-proxy-write-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let media = dir.join("big.mp4");
        {
            let mut encoder = Encoder::create(
                &media,
                2560,
                1440,
                FrameRate::THIRTY,
                &EncodeOptions {
                    preset: "ultrafast".to_owned(),
                    hardware: false,
                    ..EncodeOptions::default()
                },
            )
            .expect("encodes");
            for index in 0..6u8 {
                let mut frame = Frame::black(2560, 1440);
                frame.fill([index * 40, 20, 200, 255]);
                encoder.write_frame(&frame).expect("writes");
            }
            encoder.finish().expect("finishes");
        }
        let project = dir.join("project");
        let source = media.to_string_lossy().into_owned();
        assert!(
            ensure(&project, &source, 2560, 1440, None, false),
            "worth a proxy"
        );
        crate::scheduler().drain();
        let proxy = existing(&project, &source, None).expect("the proxy was written");
        let info = concat_media::probe(&proxy).expect("probes");
        let video = info.video.expect("has pictures");
        assert_eq!((video.width, video.height), (1280, 720));
        let pool = crate::scheduler().pool();
        assert_eq!(
            pool.proxy_of(Path::new(&source)).as_deref(),
            Some(proxy.as_path())
        );
        // Second time round: nothing to write, still adopted.
        assert!(ensure(&project, &source, 2560, 1440, None, false));
        let time = FrameRate::THIRTY.time_of_frame(2);
        let moving = pool
            .frame(&concat_media::FrameRequest::new(&source, time, 480, 270).from_proxy(true))
            .expect("reads the proxy");
        assert_eq!((moving.width(), moving.height()), (480, 270));
        let paused = pool
            .frame(&concat_media::FrameRequest::new(&source, time, 480, 270))
            .expect("reads the original");
        assert_eq!((paused.width(), paused.height()), (480, 270));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_proxy_path_follows_the_file_and_changes_when_the_file_does() {
        let dir = std::env::temp_dir().join(format!("concat-proxy-path-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let media = dir.join("clip.mp4");
        std::fs::write(&media, b"one").expect("writes");
        let project = dir.join("project");
        let first = path_for(&project, &media.to_string_lossy(), None, false).expect("a path");
        assert!(first.starts_with(project.join("cache").join("proxy")));
        assert!(existing(&project, &media.to_string_lossy(), None).is_none());
        // Read as another range, the file is another proxy too: the copy
        // holds the corrected picture.
        let full = path_for(
            &project,
            &media.to_string_lossy(),
            Some(ColorRange::Full),
            false,
        )
        .expect("a path");
        assert_ne!(first, full, "a file read as full range is another proxy");
        std::fs::write(&media, b"one more byte").expect("writes");
        let second = path_for(&project, &media.to_string_lossy(), None, false).expect("a path");
        assert_ne!(first, second, "a changed file is another proxy");
        assert!(
            path_for(
                &project,
                &dir.join("missing.mp4").to_string_lossy(),
                None,
                false
            )
            .is_none()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_sweep_keeps_what_is_named_and_what_is_being_written() {
        let scratch =
            std::env::temp_dir().join(format!("concat-proxy-sweep-{}", std::process::id()));
        let dir = scratch.join("cache").join("proxy");
        std::fs::create_dir_all(&dir).expect("a proxy folder");
        let kept = dir.join("1111111111111111.mp4");
        let stale = dir.join("2222222222222222.mp4");
        let busy = dir.join("3333333333333333.mp4");
        // The name a copy is really written under - `write` writes
        // `{hash}.part.mp4`, which a sweep reads as just another `.mp4`.
        let busy_partial = partial_of(&busy);
        // A copy whose writer died long ago: nobody registered it, so the
        // sweep takes it.
        let orphan = partial_of(&dir.join("4444444444444444.mp4"));
        for file in [&kept, &stale, &busy, &busy_partial, &orphan] {
            std::fs::write(file, b"x").expect("writes");
        }
        {
            let mut writing = writing()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            writing.insert(busy.clone());
            writing.insert(busy_partial.clone());
        }
        let keep: HashSet<PathBuf> = [kept.clone()].into_iter().collect();
        assert_eq!(sweep(&scratch, &keep), 2);
        assert!(kept.is_file() && busy.is_file() && busy_partial.is_file());
        assert!(!stale.is_file() && !orphan.is_file());
        {
            let mut writing = writing()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            writing.remove(&busy);
            writing.remove(&busy_partial);
        }
        let _ = std::fs::remove_dir_all(&scratch);
    }
}
