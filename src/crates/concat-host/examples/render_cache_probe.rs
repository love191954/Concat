// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! Background pre-render probe: builds proxies for one source, submits a
//! heavy single-clip timeline to the render cache, waits for its chunks,
//! and decodes cached frames through the real monitor.
//!
//! Usage: `render_cache_probe <source> <project-folder>`

use std::num::NonZeroU32;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use concat_doc::model as dm;
use concat_export::{ClipKind, ColorSpace, ExportClip};
use concat_host::preview::{FrameSpec, Monitor};
use concat_host::render_cache::{self, Job, RenderCache};

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let source = args
        .first()
        .ok_or_else(|| "usage: render_cache_probe <source> <project-folder>".to_owned())?;
    let project = Path::new(
        args.get(1)
            .ok_or_else(|| "usage: render_cache_probe <source> <project-folder>".to_owned())?,
    );
    concat_media::set_hardware_decode(std::env::var_os("PROBE_SW").is_none());
    std::fs::create_dir_all(project).map_err(|error| error.to_string())?;

    // Proxy first, as the editor does before background rendering.
    let proxy_start = Instant::now();
    let mut report = concat_host::proxy::prepare(project, source, 3840, 2160, None, false);
    while matches!(
        report.state,
        concat_host::proxy::State::Queued | concat_host::proxy::State::Building
    ) {
        if proxy_start.elapsed() > Duration::from_secs(120) {
            return Err("proxy build timed out".to_owned());
        }
        std::thread::sleep(Duration::from_millis(20));
        report = concat_host::proxy::prepare(project, source, 3840, 2160, None, false);
    }
    if report.state != concat_host::proxy::State::Ready {
        return Err(format!("proxy failed: {:?}", report.state));
    }
    println!(
        "proxy {:?} {}x{} cached={} in {:.2}s",
        report.state,
        report.width,
        report.height,
        report.cached,
        proxy_start.elapsed().as_secs_f64()
    );

    let mut clip = ExportClip::blank(ClipKind::Video, 0.0, 3.0, 0);
    clip.path = source.clone();
    clip.has_audio = Some(false);
    clip.muted = true;
    clip.volume = 0.0;
    // Any treatment makes the clip "heavy"; opacity keeps it simple.
    clip.opacity = 0.8;
    let clips = Arc::new(vec![clip]);
    let settings = dm::Frame {
        width: NonZeroU32::new(1920).unwrap(),
        height: NonZeroU32::new(1080).unwrap(),
        rate: concat_doc::Rate::FPS_50,
        canvas: dm::Color::BLACK,
        color: dm::ColorSpace::Sdr,
    };
    let fps = 50.0;
    let rate = concat_core::FrameRate::checked(50, 1).ok_or("bad rate")?;
    let seg_frames = (fps * render_cache::SEGMENT_SECONDS).round() as u32;
    let segments = render_cache::segments_for(&clips, 3.0, fps, seg_frames);
    let monitor = Monitor::new();
    // Baseline: the live compositor drawing the treated clip from proxies.
    let live = FrameSpec {
        time: 0.0,
        width: 1920,
        height: 1080,
        moving: true,
        proxy: true,
        color_space: ColorSpace::Sdr,
        canvas: [0, 0, 0, 255],
        nearest: false,
    };
    let mut live_total = 0.0;
    for index in 0..8 {
        let spec = FrameSpec {
            time: 0.2 + f64::from(index) * 0.3,
            ..live
        };
        let started = Instant::now();
        let pixels = monitor.frame(Arc::clone(&clips), &settings, spec)?;
        if pixels.len() != 1920 * 1080 * 4 {
            return Err("live frame wrong size".to_owned());
        }
        live_total += started.elapsed().as_secs_f64() * 1000.0;
    }
    println!(
        "live composite avg {:.1}ms/frame",
        live_total / 8.0
    );

    let fingerprint = render_cache::fingerprint("probe-doc", &clips, 1920, 1080);
    let cache = RenderCache::new();
    let start = Instant::now();
    cache.submit(Job {
        project: project.to_path_buf(),
        fingerprint,
        clips: Arc::clone(&clips),
        settings: settings.clone(),
        rate,
        fps,
        total_frames: 150,
        segments: segments.clone(),
        cache_width: 1920,
        cache_height: 1080,
        color_space: ColorSpace::Sdr,
        canvas: [0, 0, 0, 255],
    });

    let mut last = cache.report();
    loop {
        let now = cache.report();
        if now != last {
            println!(
                "progress ready={}/{} building={} complete={}",
                now.ready, now.total, now.building, now.complete
            );
            last = now;
        }
        if now.complete || (!now.building && now.progress >= 1.0 && now.total > 0) {
            break;
        }
        if start.elapsed() > Duration::from_secs(120) {
            return Err(format!("render cache timed out: {now:?}"));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let built = start.elapsed();
    let report = cache.report();
    println!(
        "render ready={}/{} complete={} in {:.2}s",
        report.ready,
        report.total,
        report.complete,
        built.as_secs_f64()
    );

    let mut cached_total = 0.0;
    for time in [0.4, 0.7, 1.0, 1.3, 1.6, 2.4, 2.6] {
        let hit = cache
            .hit(time, 1920, 1080)
            .ok_or_else(|| format!("no cache hit at {time}"))?;
        let spec = FrameSpec {
            time,
            width: 1920,
            height: 1080,
            moving: false,
            proxy: false,
            color_space: ColorSpace::Sdr,
            canvas: [0, 0, 0, 255],
            nearest: false,
        };
        let started = Instant::now();
        let pixels = monitor.frame(Arc::clone(&hit.clips), &settings, spec)?;
        let elapsed = started.elapsed().as_secs_f64() * 1000.0;
        cached_total += elapsed;
        // Decode alone, the work the window's GPU compositor does per frame.
        let clip = &hit.clips[0];
        let local = (time - clip.start).max(0.0);
        let at = concat_core::Rational::new((local * 1_000_000.0) as i64, 1_000_000);
        let frame_started = Instant::now();
        let decoded = concat_host::scheduler()
            .pool()
            .frame(&concat_media::FrameRequest::new(&clip.path, at, 1920, 1080))
            .map_err(|error| error.to_string())?;
        println!(
            "hit t={time:.2} clip={} full={:.1}ms decode_only={:.1}ms ({}x{})",
            clip.path,
            elapsed,
            frame_started.elapsed().as_secs_f64() * 1000.0,
            decoded.width(),
            decoded.height()
        );
        let _ = pixels;
    }
    println!(
        "cache decode avg {:.1}ms/frame",
        cached_total / 7.0
    );
    // Scrub path: nearest=true routes through the keyframe-aware reader.
    for local in [0.45, 1.15, 1.65] {
        let hit = cache.hit(local, 1920, 1080).ok_or("no chunk")?;
        let clip = &hit.clips[0];
        let at = concat_core::Rational::new(
            ((local - clip.start).max(0.0) * 1_000_000.0) as i64,
            1_000_000,
        );
        let started = Instant::now();
        let found = concat_host::scheduler()
            .pool()
            .frame_nearest(&concat_media::FrameRequest::new(&clip.path, at, 1920, 1080))
            .map_err(|error| error.to_string())?;
        println!(
            "scrub t={local:.2} exact={} in {:.1}ms",
            found.exact,
            started.elapsed().as_secs_f64() * 1000.0
        );
    }
    // Sequential playback over one cached chunk: the case playback hits.
    let chunk = cache.hit(0.4, 1920, 1080).ok_or("no chunk")?;
    let path = chunk.clips[0].path.clone();
    let started = Instant::now();
    for index in 0..50u64 {
        let at = concat_core::Rational::new(index as i64, 50);
        let decoded = concat_host::scheduler()
            .pool()
            .frame(&concat_media::FrameRequest::new(&path, at, 1920, 1080))
            .map_err(|error| error.to_string())?;
        if index == 0 || index == 49 {
            println!(
                "seq frame {index} {:.1}ms total {:.1}ms ({}x{})",
                started.elapsed().as_secs_f64() * 1000.0 / (index + 1) as f64,
                started.elapsed().as_secs_f64() * 1000.0,
                decoded.width(),
                decoded.height()
            );
        }
    }
    println!(
        "sequential avg {:.1}ms/frame",
        started.elapsed().as_secs_f64() * 1000.0 / 50.0
    );
    println!("fingerprint={fingerprint:016x}");
    Ok(())
}