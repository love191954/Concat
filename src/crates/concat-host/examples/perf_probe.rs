// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! R16 performance probe: runs one 4K clip through the real host preview
//! stack and prints a JSON report on stdout.
//!
//! Usage: `perf_probe <project-folder>` where the project's bin holds one
//! non-placeholder video placed on the active timeline. The program:
//!   1. prepares the proxy, timing a cold build (or a cache hit),
//!   2. simulates 60 Hz display playback for the whole timeline reading
//!      the original and then the proxy, counting skipped timeline frames,
//!   3. scrubs to fixed instants and reports the median latency for each.
//!
//! It is a developer benchmark (not part of the editor), built with the
//! `gpu` feature so compositing matches the window's renderer family.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use concat_doc::model as dm;
use concat_export::ColorSpace;
use concat_host::preview::{FrameSpec, Monitor};
use concat_host::{Session, projects, proxy};
use serde_json::json;

const PROBE_WIDTH: u32 = 1920;
const PROBE_HEIGHT: u32 = 1080;
const DISPLAY_HZ: f64 = 60.0;
const SCRUB_TIMES: [f64; 8] = [2.4, 0.6, 1.8, 0.2, 2.7, 1.0, 2.1, 1.4];

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let project = args
        .first()
        .ok_or_else(|| "usage: perf_probe <project-folder>".to_owned())?;
    // Match the window/worker/headless entry points: platform decoder on
    // unless CONCAT_HARDWARE_DECODE=0 switches it off.
    concat_media::set_hardware_decode(true);
    let info = projects::open(project)?;
    let session = Session::open_info(&info)?;
    let settings = session.frame();
    let fps = f64::from(settings.rate.num()) / f64::from(settings.rate.den().max(1));
    let document = session.document();
    let (media_path, width, height, range, hdr) = document
        .media
        .iter()
        .find_map(|(_, media)| {
            if media.kind != dm::MediaKind::Video || media.placeholder {
                return None;
            }
            let size = media.size?;
            let range = media.range.as_ref().and_then(concat_export::engine_range);
            let hdr = matches!(media.color, dm::ColorSpace::Hlg | dm::ColorSpace::Pq);
            Some((
                media.path.clone(),
                size.width.get(),
                size.height.get(),
                range,
                hdr,
            ))
        })
        .ok_or_else(|| "the project has no video in its bin".to_owned())?;
    let length = document.showing_end().display_seconds();
    let frames_total = ((length * fps).round() as usize).max(1);
    let clips = Arc::new(session.flattened_clips());
    let monitor = Monitor::new();

    // 1. Proxy: cold build timing or cache hit.
    let prepare_start = Instant::now();
    let mut report = proxy::prepare(
        Path::new(session.path()),
        &media_path,
        width,
        height,
        range,
        hdr,
    );
    let first_cached = report.cached;
    let first_state = format!("{:?}", report.state);
    while matches!(
        report.state,
        proxy::State::Queued | proxy::State::Building
    ) {
        if prepare_start.elapsed() > Duration::from_secs(300) {
            return Err("proxy build timed out after 300 s".to_owned());
        }
        std::thread::sleep(Duration::from_millis(10));
        report = proxy::prepare(
            Path::new(session.path()),
            &media_path,
            width,
            height,
            range,
            hdr,
        );
    }
    if report.state != proxy::State::Ready {
        return Err(format!(
            "proxy unavailable after {first_state:?}: {report:?}"
        ));
    }
    let build_ms = if first_cached {
        0.0
    } else {
        prepare_start.elapsed().as_secs_f64() * 1000.0
    };

    // One cold frame: opening the 4K file, decoder setup and renderer
    // initialisation, before the steady playback measurements begin.
    let cold_start = Instant::now();
    let cold_pixels = monitor.frame(
        Arc::clone(&clips),
        &settings,
        spec_for(&settings, 0.0, false, false),
    )?;
    if cold_pixels.is_empty() {
        return Err("monitor returned an empty cold frame".to_owned());
    }
    let cold_ms = cold_start.elapsed().as_secs_f64() * 1000.0;

    // 2. Playback at 60 Hz display ticks with prefetch, original then proxy.
    let original = playback(
        &monitor,
        &clips,
        &settings,
        fps,
        length,
        frames_total,
        false,
    )?;
    let proxy_play = playback(
        &monitor,
        &clips,
        &settings,
        fps,
        length,
        frames_total,
        true,
    )?;

    // 3. Scrub latency to fixed instants, original then proxy, through a
    // fresh monitor so the reader pool holds nothing playback cached.
    let scrub_monitor = Monitor::new();
    let scrub_original = scrub(&scrub_monitor, &clips, &settings, length, false)?;
    let scrub_proxy = scrub(&scrub_monitor, &clips, &settings, length, true)?;

    let output = json!({
        "project": session.path(),
        "media": media_path,
        "width": width,
        "height": height,
        "fps": fps,
        "durationSeconds": length,
        "probeWidth": PROBE_WIDTH,
        "probeHeight": PROBE_HEIGHT,
        "firstFrameColdMs": cold_ms,
        "hardwareDecode": concat_media::hardware_decode(),
        "proxy": {
            "cachedBefore": first_cached,
            "firstState": first_state,
            "buildMs": build_ms,
            "width": report.width,
            "height": report.height,
            "path": report.path.as_ref().map(|path| path.display().to_string()),
        },
        "playback": {
            "original": original,
            "proxy": proxy_play,
        },
        "scrub": {
            "original": scrub_original,
            "proxy": scrub_proxy,
        },
    });
    println!("{output}");
    Ok(())
}

fn spec_for(settings: &dm::Frame, time: f64, proxy_mode: bool, moving: bool) -> FrameSpec {
    FrameSpec {
        time,
        width: PROBE_WIDTH,
        height: PROBE_HEIGHT,
        moving,
        proxy: proxy_mode,
        color_space: ColorSpace::of(&settings.color),
        canvas: [
            settings.canvas.r,
            settings.canvas.g,
            settings.canvas.b,
            settings.canvas.a,
        ],
        nearest: false,
    }
}

#[allow(clippy::too_many_arguments)]
fn playback(
    monitor: &Monitor,
    clips: &Arc<Vec<concat_export::ExportClip>>,
    settings: &dm::Frame,
    fps: f64,
    length: f64,
    frames_total: usize,
    proxy_mode: bool,
) -> Result<serde_json::Value, String> {
    let tick = 1.0 / DISPLAY_HZ;
    let start = Instant::now();
    let mut shown = 0usize;
    let mut skipped = 0u64;
    let mut repeated = 0u64;
    let mut prev_index: i64 = -1;
    let mut worst_ms = 0.0f64;
    let mut total_ms = 0.0f64;
    let mut first_request_latency_ms: Option<f64> = None;
    while start.elapsed().as_secs_f64() < length {
        let wall = start.elapsed().as_secs_f64();
        let index = ((wall * fps).floor() as i64).min(frames_total as i64 - 1);
        if prev_index >= 0 {
            if index > prev_index + 1 {
                skipped += (index - prev_index - 1) as u64;
            } else if index == prev_index {
                repeated += 1;
            }
        }
        let time = index as f64 / fps;
        let spec = spec_for(settings, time, proxy_mode, true);
        let call_start = Instant::now();
        let pixels = monitor.frame(Arc::clone(clips), settings, spec)?;
        let call_ms = call_start.elapsed().as_secs_f64() * 1000.0;
        if pixels.is_empty() {
            return Err("monitor returned an empty frame".to_owned());
        }
        first_request_latency_ms.get_or_insert(call_ms);
        shown += 1;
        total_ms += call_ms;
        worst_ms = worst_ms.max(call_ms);
        prev_index = index;
        // Hand the scheduler the next instants the way the window does.
        monitor.prefetch(Arc::clone(clips), settings, spec, 8);
        // Wait until the next 60 Hz display tick, as the window's timer does.
        let finished = start.elapsed().as_secs_f64();
        let next_tick = (finished / tick).ceil() * tick;
        let wait = next_tick - finished;
        if wait > 0.001 {
            std::thread::sleep(Duration::from_secs_f64(wait));
        }
    }
    let wall_s = start.elapsed().as_secs_f64();
    let dropped_pct = if frames_total > 0 {
        skipped as f64 / frames_total as f64 * 100.0
    } else {
        0.0
    };
    Ok(json!({
        "shownCalls": shown,
        "framesTotal": frames_total,
        "skippedFrames": skipped,
        "repeatedCalls": repeated,
        "droppedPercent": dropped_pct,
        "wallMs": wall_s * 1000.0,
        "avgFrameMs": if shown > 0 { total_ms / shown as f64 } else { 0.0 },
        "worstFrameMs": worst_ms,
        "firstFrameMs": first_request_latency_ms.unwrap_or(0.0),
        "effectiveFps": if wall_s > 0.0 { shown as f64 / wall_s } else { 0.0 },
    }))
}

fn scrub(
    monitor: &Monitor,
    clips: &Arc<Vec<concat_export::ExportClip>>,
    settings: &dm::Frame,
    length: f64,
    proxy_mode: bool,
) -> Result<serde_json::Value, String> {
    let mut samples = Vec::with_capacity(SCRUB_TIMES.len());
    for time in SCRUB_TIMES {
        let time = time.min((length - 0.01).max(0.0));
        let spec = spec_for(settings, time, proxy_mode, false);
        let started = Instant::now();
        let pixels = monitor.frame(Arc::clone(clips), settings, spec)?;
        if pixels.is_empty() {
            return Err("monitor returned an empty scrub frame".to_owned());
        }
        samples.push(started.elapsed().as_secs_f64() * 1000.0);
    }
    let mut sorted = samples.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let median = if sorted.len() % 2 == 1 {
        sorted[sorted.len() / 2]
    } else {
        (sorted[sorted.len() / 2 - 1] + sorted[sorted.len() / 2]) / 2.0
    };
    Ok(json!({
        "medianMs": median,
        "maxMs": sorted.last().copied().unwrap_or(0.0),
        "minMs": sorted.first().copied().unwrap_or(0.0),
        "samplesMs": samples,
    }))
}