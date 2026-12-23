// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! Frame interpolation for slow-motion stretches.
//!
//! Before the picture is rendered, a clip that asks for interpolation and
//! plays slower than real time on any stretch gets a higher-frame-rate
//! stand-in for the source range it covers. RIFE (ncnn/Vulkan) is used when
//! a `rife-ncnn-vulkan` binary and its models ship beside Concat or are
//! named by `CONCAT_RIFE`; otherwise FFmpeg's motion-compensated
//! `minterpolate` filter does the same job in one process. The stand-in is
//! video-only: sound keeps reading the original file, so audio timing and
//! pitch handling are untouched.

use std::path::{Path, PathBuf};
use std::process::Command;

use concat_core::time::FrameRate;

use crate::{ClipKind, ExportClip};

/// The slowest speed a clip reaches, sampling a curve so smooth dips are
/// caught as well as its points.
fn slowest_speed(clip: &ExportClip) -> f64 {
    if let Some(curve) = clip.engine_curve() {
        let mut slowest = f64::INFINITY;
        for i in 0..=32 {
            slowest = slowest.min(curve.speed_at(i as f64 / 32.0));
        }
        slowest.min(clip.speed)
    } else {
        clip.speed
    }
}

/// The FFmpeg beside the app, `CONCAT_FFMPEG`, or the one on `PATH`.
fn locate_ffmpeg() -> PathBuf {
    if let Some(path) = std::env::var_os("CONCAT_FFMPEG") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return path;
        }
    }
    if let Ok(program) = std::env::current_exe()
        && let Some(folder) = program.parent()
    {
        for name in [
            "motion/ffmpeg.exe",
            "ffmpeg.exe",
            "tools/ffmpeg.exe",
            "motion/ffmpeg",
            "ffmpeg",
        ] {
            let candidate = folder.join(name);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    PathBuf::from("ffmpeg")
}

/// RIFE executable when one is shipped or configured, with the folder that
/// holds its `models` directory.
fn locate_rife() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("CONCAT_RIFE") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
        for name in ["rife-ncnn-vulkan.exe", "rife-ncnn-vulkan.exe"] {
            let candidate = path.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    if let Ok(program) = std::env::current_exe()
        && let Some(folder) = program.parent()
    {
        for name in [
            "rife/rife-ncnn-vulkan.exe",
            "rife-ncnn-vulkan.exe",
            "tools/rife/rife-ncnn-vulkan.exe",
            "motion/rife-ncnn-vulkan.exe",
            "rife/rife-ncnn-vulkan",
            "rife-ncnn-vulkan",
        ] {
            let candidate = folder.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn hidden_command(program: &Path) -> Command {
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command
}

fn run(mut command: Command, what: &str) -> Result<(), String> {
    let output = command
        .output()
        .map_err(|error| format!("{what}: could not start: {error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        let text = String::from_utf8_lossy(&output.stderr);
        let tail: Vec<&str> = text.lines().rev().take(6).collect();
        Err(format!(
            "{what} failed: {}",
            tail.into_iter().rev().collect::<Vec<_>>().join(" | ")
        ))
    }
}

/// Decides the frame rate multiplier and the source range a clip needs.
struct InterpPlan {
    seg_start: f64,
    seg_duration: f64,
    multiplier: u32,
    target_fps: f64,
}

fn plan(clip: &ExportClip, rate: FrameRate) -> Option<InterpPlan> {
    if clip.kind != ClipKind::Video || clip.hidden || !clip.frame_interp {
        return None;
    }
    let slowest = slowest_speed(clip);
    if !slowest.is_finite() || slowest <= 0.0 || slowest >= 0.995 {
        return None;
    }
    let info = concat_media::probe(&clip.path).ok()?;
    let video = info.video?;
    let native = video.frame_rate.fps().as_f64().max(1.0);
    let need = rate.fps().as_f64() / slowest;
    let mut multiplier = 1u32;
    while multiplier < 4 && native * f64::from(multiplier) < need * 0.999 {
        multiplier *= 2;
    }
    if multiplier == 1 {
        return None;
    }
    let span = match clip.engine_curve() {
        Some(curve) => clip.duration * curve.consumed(1.0),
        None => clip.duration * clip.speed.max(0.0),
    };
    let margin = 1.0;
    let media_len = clip.media_duration.unwrap_or(f64::INFINITY);
    let seg_start = (clip.source_start - margin).max(0.0);
    let seg_end = (clip.source_start + span + margin).min(media_len);
    if !seg_end.is_finite() || seg_end <= seg_start + 0.001 {
        return None;
    }
    Some(InterpPlan {
        seg_start,
        seg_duration: seg_end - seg_start,
        multiplier,
        target_fps: native * f64::from(multiplier),
    })
}

/// The FFmpeg `minterpolate` fallback: decode the range, synthesise
/// in-between frames with bidirectional motion estimation, encode a
/// high-quality video-only stand-in.
fn by_ffmpeg(
    ffmpeg: &Path,
    clip: &ExportClip,
    plan: &InterpPlan,
    destination: &Path,
) -> Result<(), String> {
    let filter = format!(
        "minterpolate=fps={:.3}:mi_mode=mci:mc_mode=aobmc:me_mode=bidir:me=epzs:mb_size=16:vsbmc=1:scd=fdiff",
        plan.target_fps
    );
    let mut command = hidden_command(ffmpeg);
    command.args(["-y", "-hide_banner", "-loglevel", "error", "-ss"]);
    command.arg(format!("{:.6}", plan.seg_start));
    command.args(["-t", &format!("{:.6}", plan.seg_duration), "-i"]);
    command.arg(&clip.path);
    command.args([
        "-an",
        "-vf",
        &filter,
        "-c:v",
        "libx264",
        "-preset",
        "veryfast",
        "-crf",
        "15",
        "-pix_fmt",
        "yuv420p",
        "-movflags",
        "+faststart",
    ]);
    command.arg(destination);
    run(command, "frame interpolation (FFmpeg)")
}

/// RIFE ncnn route: extract frames, run one or two interpolation passes
/// (2x per pass, giving 2x or 4x), then encode the sequence at the target
/// rate.
fn by_rife(
    ffmpeg: &Path,
    rife: &Path,
    clip: &ExportClip,
    plan: &InterpPlan,
    folder: &Path,
    destination: &Path,
) -> Result<(), String> {
    let _ = std::fs::remove_dir_all(folder);
    std::fs::create_dir_all(folder)
        .map_err(|error| format!("frame interpolation: could not make {}: {error}", folder.display()))?;
    let frames = folder.join("in");
    std::fs::create_dir_all(&frames)
        .map_err(|error| format!("frame interpolation: could not make {}: {error}", frames.display()))?;
    let mut extract = hidden_command(ffmpeg);
    extract.args(["-y", "-hide_banner", "-loglevel", "error", "-ss"]);
    extract.arg(format!("{:.6}", plan.seg_start));
    extract.args(["-t", &format!("{:.6}", plan.seg_duration), "-i"]);
    extract.arg(&clip.path);
    extract.args([
        "-an",
        "-fps_mode",
        "passthrough",
        "-start_number",
        "1",
    ]);
    extract.arg(frames.join("%08d.png"));
    run(extract, "frame interpolation (extract frames)")?;

    let passes = if plan.multiplier >= 4 { 2 } else { 1 };
    let exe_folder = rife.parent().unwrap_or(Path::new("."));
    let model = ["rife-v4.6", "models/rife-v4.6", "rife-v4.25", "models/rife-v4.25"]
        .into_iter()
        .find(|name| exe_folder.join(*name).is_dir());
    let mut input = frames.clone();
    for pass in 0..passes {
        let output = folder.join(format!("pass{pass}"));
        std::fs::create_dir_all(&output)
            .map_err(|error| format!("frame interpolation: could not make {}: {error}", output.display()))?;
        let mut command = hidden_command(rife);
        command.current_dir(exe_folder);
        command.arg("-i").arg(&input);
        command.arg("-o").arg(&output);
        if let Some(model) = model {
            command.arg("-m").arg(model);
        }
        run(command, "frame interpolation (RIFE)")?;
        let _ = std::fs::remove_dir_all(&input);
        input = output;
    }

    let mut encode = hidden_command(ffmpeg);
    encode.args(["-y", "-hide_banner", "-loglevel", "error", "-framerate"]);
    encode.arg(format!("{:.3}", plan.target_fps));
    encode.args(["-start_number", "1", "-i"]);
    encode.arg(input.join("%08d.png"));
    encode.args([
        "-c:v",
        "libx264",
        "-preset",
        "veryfast",
        "-crf",
        "15",
        "-pix_fmt",
        "yuv420p",
        "-movflags",
        "+faststart",
    ]);
    encode.arg(destination);
    run(encode, "frame interpolation (encode)")?;
    let _ = std::fs::remove_dir_all(folder);
    Ok(())
}

/// Makes higher-frame-rate stand-ins for every clip that wants them,
/// rewiring each clip's picture path to its stand-in. Returns the work
/// folder to remove when the export ends.
pub(crate) fn prepare(
    clips: &mut [ExportClip],
    rate: FrameRate,
    work: &Path,
    cancelled: &dyn Fn() -> bool,
) -> Result<Option<PathBuf>, String> {
    let mut folder: Option<PathBuf> = None;
    for (index, clip) in clips.iter_mut().enumerate() {
        if cancelled() {
            return Ok(folder);
        }
        let Some(plan) = plan(clip, rate) else {
            continue;
        };
        let folder = folder.get_or_insert_with(|| {
            let _ = std::fs::remove_dir_all(work);
            work.to_path_buf()
        });
        if let Err(error) = std::fs::create_dir_all(&*folder) {
            return Err(format!(
                "frame interpolation: could not make {}: {error}",
                folder.display()
            ));
        }
        let destination = folder.join(format!("clip-{index}.mp4"));
        let ffmpeg = locate_ffmpeg();
        let scratch = folder.join(format!("clip-{index}-frames"));
        let result = match locate_rife() {
            Some(rife) => by_rife(&ffmpeg, &rife, clip, &plan, &scratch, &destination).or_else(|error| {
                eprintln!("frame interpolation: RIFE unavailable ({error}); using FFmpeg minterpolate");
                by_ffmpeg(&ffmpeg, clip, &plan, &destination)
            }),
            None => by_ffmpeg(&ffmpeg, clip, &plan, &destination),
        };
        if let Err(error) = result {
            let _ = std::fs::remove_dir_all(folder);
            return Err(error);
        }
        clip.video_path_override = Some(destination.to_string_lossy().into_owned());
        clip.video_source_offset = plan.seg_start;
        clip.video_duration_override = Some(plan.seg_duration);
    }
    Ok(folder)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepare_makes_a_double_rate_standin_for_a_half_speed_clip() {
        let folder = std::env::temp_dir().join(format!("concat-interp-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let source = folder.join("source.mp4");
        let ffmpeg = locate_ffmpeg();
        let made = hidden_command(&ffmpeg)
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x180:rate=30:duration=1.5",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
            ])
            .arg(&source)
            .status();
        if !made.is_ok_and(|status| status.success()) {
            return; // ffmpeg is not on this test machine
        }
        let mut clip = ExportClip::blank(ClipKind::Video, 0.0, 1.0, 0);
        clip.path = source.to_string_lossy().into_owned();
        clip.speed = 0.5;
        clip.frame_interp = true;
        clip.media_duration = Some(1.5);
        let mut clips = vec![clip];
        let rate = FrameRate::checked(30, 1).unwrap();
        let work = folder.join("work");
        let made = prepare(&mut clips, rate, &work, &|| false).unwrap();
        assert!(made.is_some(), "a stand-in folder is reported");
        let standin = clips[0]
            .video_path_override
            .clone()
            .expect("the clip is rewired to its stand-in");
        let info = concat_media::probe(&standin).unwrap();
        let fps = info.video.unwrap().frame_rate.fps().as_f64();
        assert!((fps - 60.0).abs() < 1.0, "stand-in rate is {fps}");
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn exporting_a_half_speed_clip_with_interpolation_keeps_picture_audio_in_sync() {
        use crate::{ColorSpace, ExportRequest, RateMode, Reporter, VideoCodec, render};
        use std::sync::atomic::AtomicBool;

        let folder = std::env::temp_dir().join(format!(
            "concat-interp-export-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.as_nanos())
        ));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let source = folder.join("source.mp4");
        let ffmpeg = locate_ffmpeg();
        let made = hidden_command(&ffmpeg)
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x180:rate=30:duration=3",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=3",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-shortest",
            ])
            .arg(&source)
            .status();
        if !made.is_ok_and(|status| status.success()) {
            return; // ffmpeg is not on this test machine
        }
        let mut clip = ExportClip::blank(ClipKind::Video, 0.0, 2.0, 0);
        clip.path = source.to_string_lossy().into_owned();
        clip.speed = 0.5;
        clip.frame_interp = true;
        clip.media_duration = Some(3.0);
        clip.media_width = Some(320);
        clip.media_height = Some(180);
        clip.has_audio = Some(true);
        let output = folder.join("out.mp4");
        let request = ExportRequest {
            canvas: [0, 0, 0, 255],
            output: output.to_string_lossy().into_owned(),
            width: 320,
            height: 180,
            rate_num: 30,
            rate_den: 1,
            crf: 28,
            preset: "ultrafast".into(),
            codec: VideoCodec::H264,
            ten_bit: false,
            rate_mode: RateMode::Vbr,
            bitrate_kbps: 0,
            color_range: concat_media::ColorRange::Limited,
            color_space: ColorSpace::Sdr,
            hdr: false,
            effect_time_offset: 0.0,
            clips: vec![clip],
            resume: None,
        };
        let cancel = AtomicBool::new(false);
        let mut progress = |_: i64, _: i64, _: &'static str| {};
        let reporter = Reporter {
            progress: &mut progress,
            cancel: &cancel,
        };
        let result = render(&request, reporter);
        assert!(result.is_ok(), "export succeeds: {result:?}");
        let info = concat_media::probe(&output).unwrap();
        assert!(info.audio.is_some(), "the export keeps the clip's sound");
        let length = info
            .duration
            .map(|duration| duration.as_f64())
            .unwrap_or(0.0);
        assert!((length - 2.0).abs() < 0.2, "export lasts {length}s");
        let fps = info.video.unwrap().frame_rate.fps().as_f64();
        assert!((fps - 30.0).abs() < 0.5, "export rate is {fps}");
        let leftovers: Vec<_> = std::fs::read_dir(&folder)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().contains(".concat-interp-"))
            .collect();
        assert!(leftovers.is_empty(), "temporary interpolation frames are cleaned up");
        let _ = std::fs::remove_dir_all(&folder);
    }
}