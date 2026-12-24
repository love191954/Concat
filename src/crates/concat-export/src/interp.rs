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

use std::collections::VecDeque;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, mpsc};
use std::thread;
use std::time::Duration;

use concat_core::frame::Signal;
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
        for name in ["rife-ncnn-vulkan.exe", "rife-ncnn-vulkan"] {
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
    let command = Command::new(program);
    #[cfg(windows)]
    let command = {
        use std::os::windows::process::CommandExt;
        let mut command = command;
        command.creation_flags(0x0800_0000);
        command
    };
    command
}

/// An H.264 encoder the FFmpeg beside the app has, and how to drive it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Encoder {
    name: &'static str,
    /// What to ask it for, between `-c:v` and the pixel format. Not every
    /// encoder takes `-crf`: OpenH264 has no constant-quality mode and Media
    /// Foundation's has one of its own.
    quality: &'static [&'static str],
    /// Whether it can hold ten bits a sample.
    ten_bit: bool,
}

/// The encoders a stand-in may be written with, best first. `libx264` is
/// what every FFmpeg Concat ships; the rest are what a build without it has
/// instead - an LGPL-only build, for one, has OpenH264 and Media Foundation
/// and no libx264 at all, so a hard-coded `libx264` failed every pass there
/// (audit 2026-12-23, batch 3).
const ENCODERS: [(&str, &[&str]); 3] = [
    ("libx264", &["-preset", "veryfast", "-crf", "15"]),
    // No constant-quality mode: a bitrate is the only lever it has. The
    // stand-in is a temporary file, so erring high costs disk, not quality.
    ("libopenh264", &["-b:v", "12M"]),
    ("h264_mf", &["-rate_control", "quality", "-quality", "90"]),
];

/// What `ffmpeg -h encoder=NAME` says: `None` when the build has no such
/// encoder (it answers "is not recognized", and still exits 0), else the
/// encoder with the pixel formats it takes.
fn parse_encoder_help(
    name: &'static str,
    quality: &'static [&'static str],
    help: &str,
) -> Option<Encoder> {
    if help.contains("is not recognized by FFmpeg") || !help.contains("Encoder ") {
        return None;
    }
    let formats = help
        .lines()
        .find_map(|line| line.trim().strip_prefix("Supported pixel formats:"))
        .unwrap_or_default();
    Some(Encoder {
        name,
        quality,
        ten_bit: formats
            .split_whitespace()
            .any(|format| format == "yuv420p10le"),
    })
}

/// What the FFmpeg at a path can encode, asked once per path: the encoders
/// of [`ENCODERS`] it has, in that order.
static ENCODER_CACHE: Mutex<Option<(String, Vec<Encoder>)>> = Mutex::new(None);

fn encoders_of(ffmpeg: &Path) -> Result<Vec<Encoder>, String> {
    let key = ffmpeg.to_string_lossy().into_owned();
    if let Ok(cache) = ENCODER_CACHE.lock()
        && let Some((path, encoders)) = cache.as_ref()
        && path == &key
    {
        return Ok(encoders.clone());
    }
    let mut found = Vec::new();
    for (name, quality) in ENCODERS {
        let output = hidden_command(ffmpeg)
            .args(["-hide_banner", "-h", &format!("encoder={name}")])
            .stdin(Stdio::null())
            .output()
            .map_err(|error| {
                format!(
                    "frame interpolation: could not start {}: {error}",
                    ffmpeg.display()
                )
            })?;
        let help = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        if let Some(encoder) = parse_encoder_help(name, quality, &help) {
            found.push(encoder);
        }
    }
    if let Ok(mut cache) = ENCODER_CACHE.lock() {
        *cache = Some((key, found.clone()));
    }
    Ok(found)
}

/// The encoder a stand-in is written with: the first the build has - and
/// for a ten-bit source, the first that can hold ten bits.
fn choose(encoders: &[Encoder], ten_bit: bool) -> Option<Encoder> {
    encoders
        .iter()
        .copied()
        .find(|encoder| !ten_bit || encoder.ten_bit)
}

fn pick_encoder(ffmpeg: &Path, ten_bit: bool) -> Result<Option<Encoder>, String> {
    Ok(choose(&encoders_of(ffmpeg)?, ten_bit))
}

/// The pixel format a stand-in is written in: the source's depth, kept.
/// Forcing 8 bits over an HDR or 10-bit source is what turned the slow
/// stretch into a washed-out one (audit 2026-12-23, batch 3).
fn pixel_format(ten_bit: bool) -> &'static str {
    if ten_bit { "yuv420p10le" } else { "yuv420p" }
}

// A ten-bit encoder alone is insufficient. FFmpeg can silently put an
// 8-bit conversion on either side of minterpolate. Negotiate one real
// frame without automatic conversions before processing any HDR footage.
fn supports_deep_interpolation(ffmpeg: &Path, cancelled: &dyn Fn() -> bool) -> bool {
    let mut probe = hidden_command(ffmpeg);
    probe.args([
        "-v",
        "error",
        "-noauto_conversion_filters",
        "-f",
        "lavfi",
        "-i",
        "nullsrc=s=64x64:r=24:d=1,format=yuv420p10le",
        "-vf",
        "minterpolate=fps=48,format=yuv420p10le",
        "-frames:v",
        "1",
        "-f",
        "null",
        "-",
    ]);
    run(probe, "10-bit interpolation probe", cancelled).is_ok()
}

/// Stops a helper and everything it started.
fn kill(child: &mut Child) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // FFmpeg and RIFE are single processes, but a wrapper around them is
        // not: a tree kill leaves no orphan holding the scratch folder.
        let pid = child.id().to_string();
        let _ = Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid])
            .creation_flags(0x0800_0000)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Keeps the last few stderr lines, the ones that say why a pass failed.
fn push_tail(tail: &mut VecDeque<String>, line: String) {
    if tail.len() == 6 {
        tail.pop_front();
    }
    tail.push_back(line);
}

/// Runs a helper to the end, stopping it as soon as the export is cancelled.
///
/// `Command::output()` used to wait for the whole pass and held every stderr
/// line in memory: RIFE writes one per frame, and a cancelled export still
/// paid for the full interpolation (audit 2026-12-23, batch 2). Now stderr
/// is read on a thread of its own, only the last lines are kept, and the
/// child is polled so a cancel lands within a fraction of a second.
fn run(mut command: Command, what: &str, cancelled: &dyn Fn() -> bool) -> Result<(), String> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|error| format!("{what}: could not start: {error}"))?;
    let (sender, receiver) = mpsc::channel::<String>();
    let reader = child.stderr.take().map(|stream| {
        thread::spawn(move || {
            for line in BufReader::new(stream).lines().map_while(Result::ok) {
                if sender.send(line).is_err() {
                    break;
                }
            }
        })
    });
    let mut tail: VecDeque<String> = VecDeque::new();
    loop {
        while let Ok(line) = receiver.try_recv() {
            push_tail(&mut tail, line);
        }
        if cancelled() {
            kill(&mut child);
            // The reader stops when its receiver is dropped; no join here,
            // a grandchild may still hold the pipe.
            return Err(format!("{what}: cancelled"));
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                // The pipe closes with the child, so this ends on its own;
                // the timeout only guards a grandchild that still holds it.
                while let Ok(line) = receiver.recv_timeout(Duration::from_millis(300)) {
                    push_tail(&mut tail, line);
                }
                if let Some(reader) = reader {
                    let _ = reader.join();
                }
                return if status.success() {
                    Ok(())
                } else {
                    Err(format!(
                        "{what} failed: {}",
                        tail.iter().cloned().collect::<Vec<_>>().join(" | ")
                    ))
                };
            }
            Ok(None) => thread::sleep(Duration::from_millis(120)),
            Err(error) => {
                kill(&mut child);
                return Err(format!("{what}: could not wait: {error}"));
            }
        }
    }
}

/// Decides the frame rate multiplier and the source range a clip needs.
struct InterpPlan {
    seg_start: f64,
    seg_duration: f64,
    multiplier: u32,
    target_fps: f64,
    /// The source keeps more than eight bits a sample, or is HDR: the
    /// stand-in has to hold them too, or the slow stretch comes out
    /// washed out.
    ten_bit: bool,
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
    // HDR is ten bits in all but name; a stream that says it is HLG or PQ
    // while carrying eight is a mis-tagged file, and writing ten bits over
    // it costs nothing.
    let ten_bit = video.bit_depth > 8 || matches!(video.signal, Signal::Hlg | Signal::Pq);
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
    // A clip saved without its probed length still has one on disk: without
    // this fallback the range ran to the end of the file and the stand-in
    // carried seconds the export never shows.
    let media_len = clip
        .media_duration
        .or_else(|| info.duration.map(|duration| duration.as_f64()))
        .unwrap_or(f64::INFINITY);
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
        ten_bit,
    })
}

/// The FFmpeg `minterpolate` fallback: decode the range, synthesise
/// in-between frames with bidirectional motion estimation, encode a
/// high-quality video-only stand-in.
fn by_ffmpeg(
    ffmpeg: &Path,
    encoder: &Encoder,
    clip: &ExportClip,
    plan: &InterpPlan,
    destination: &Path,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), String> {
    let mut filter = format!(
        "minterpolate=fps={:.6}:mi_mode=mci:mc_mode=aobmc:me_mode=bidir:me=epzs:mb_size=16:vsbmc=1:scd=fdiff",
        plan.target_fps
    );
    let mut command = hidden_command(ffmpeg);
    if plan.ten_bit {
        // Convert chroma subsampling explicitly before the filter, keeping
        // its input and output at the exact depth tested by the probe.
        command.arg("-noauto_conversion_filters");
        filter = format!("scale=iw:ih,format=yuv420p10le,{filter},format=yuv420p10le");
    }
    command.args(["-y", "-hide_banner", "-loglevel", "error", "-ss"]);
    command.arg(format!("{:.6}", plan.seg_start));
    command.args(["-t", &format!("{:.6}", plan.seg_duration), "-i"]);
    command.arg(&clip.path);
    command.args(["-an", "-vf", &filter, "-c:v", encoder.name]);
    command.args(encoder.quality);
    command.args([
        "-pix_fmt",
        pixel_format(plan.ten_bit),
        "-movflags",
        "+faststart",
    ]);
    command.arg(destination);
    run(command, "frame interpolation (FFmpeg)", cancelled)
}

/// RIFE ncnn route: extract frames, run one or two interpolation passes
/// (2x per pass, giving 2x or 4x), then encode the sequence at the target
/// rate.
fn by_rife(
    ffmpeg: &Path,
    encoder: &Encoder,
    rife: &Path,
    clip: &ExportClip,
    plan: &InterpPlan,
    folder: &Path,
    destination: &Path,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), String> {
    let _ = std::fs::remove_dir_all(folder);
    std::fs::create_dir_all(folder).map_err(|error| {
        format!(
            "frame interpolation: could not make {}: {error}",
            folder.display()
        )
    })?;
    let frames = folder.join("in");
    std::fs::create_dir_all(&frames).map_err(|error| {
        format!(
            "frame interpolation: could not make {}: {error}",
            frames.display()
        )
    })?;
    let mut extract = hidden_command(ffmpeg);
    extract.args(["-y", "-hide_banner", "-loglevel", "error", "-ss"]);
    extract.arg(format!("{:.6}", plan.seg_start));
    extract.args(["-t", &format!("{:.6}", plan.seg_duration), "-i"]);
    extract.arg(&clip.path);
    extract.args(["-an", "-fps_mode", "passthrough", "-start_number", "1"]);
    extract.arg(frames.join("%08d.png"));
    run(extract, "frame interpolation (extract frames)", cancelled)?;

    let passes = if plan.multiplier >= 4 { 2 } else { 1 };
    let exe_folder = rife.parent().unwrap_or(Path::new("."));
    let model = [
        "rife-v4.6",
        "models/rife-v4.6",
        "rife-v4.25",
        "models/rife-v4.25",
    ]
    .into_iter()
    .find(|name| exe_folder.join(*name).is_dir());
    let mut input = frames.clone();
    for pass in 0..passes {
        let output = folder.join(format!("pass{pass}"));
        std::fs::create_dir_all(&output).map_err(|error| {
            format!(
                "frame interpolation: could not make {}: {error}",
                output.display()
            )
        })?;
        let mut command = hidden_command(rife);
        command.current_dir(exe_folder);
        command.arg("-i").arg(&input);
        command.arg("-o").arg(&output);
        if let Some(model) = model {
            command.arg("-m").arg(model);
        }
        run(command, "frame interpolation (RIFE)", cancelled)?;
        let _ = std::fs::remove_dir_all(&input);
        input = output;
    }

    let mut encode = hidden_command(ffmpeg);
    encode.args(["-y", "-hide_banner", "-loglevel", "error", "-framerate"]);
    encode.arg(format!("{:.6}", plan.target_fps));
    encode.args(["-start_number", "1", "-i"]);
    encode.arg(input.join("%08d.png"));
    encode.args(["-c:v", encoder.name]);
    encode.args(encoder.quality);
    encode.args([
        "-pix_fmt",
        pixel_format(plan.ten_bit),
        "-movflags",
        "+faststart",
    ]);
    encode.arg(destination);
    run(encode, "frame interpolation (encode)", cancelled)?;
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
    let mut deep_interpolation = None;
    for (index, clip) in clips.iter_mut().enumerate() {
        if cancelled() {
            return Ok(folder);
        }
        let Some(plan) = plan(clip, rate) else {
            continue;
        };
        let ffmpeg = locate_ffmpeg();
        if plan.ten_bit
            && !*deep_interpolation
                .get_or_insert_with(|| supports_deep_interpolation(&ffmpeg, cancelled))
        {
            log::warn!(
                "clip {index}: no native 10-bit minterpolate, retaining original slow motion"
            );
            continue;
        }
        let Some(encoder) = pick_encoder(&ffmpeg, plan.ten_bit)? else {
            if plan.ten_bit {
                log::warn!("clip {index}: no 10-bit H.264 encoder, retaining original slow motion");
                continue;
            }
            return Err(format!(
                "frame interpolation: {} has no H.264 encoder (libx264, libopenh264 or h264_mf)",
                ffmpeg.display()
            ));
        };
        let folder = folder.get_or_insert_with(|| {
            let _ = std::fs::remove_dir_all(work);
            work.to_path_buf()
        });
        if let Err(error) = std::fs::create_dir_all(&*folder) {
            let _ = std::fs::remove_dir_all(&*folder);
            return Err(format!(
                "frame interpolation: could not make {}: {error}",
                folder.display()
            ));
        }
        let destination = folder.join(format!("clip-{index}.mp4"));
        let scratch = folder.join(format!("clip-{index}-frames"));
        // RIFE reads and writes 8-bit PNG frames.
        let result = if plan.ten_bit {
            by_ffmpeg(&ffmpeg, &encoder, clip, &plan, &destination, cancelled)
        } else {
            match locate_rife() {
                Some(rife) => by_rife(
                    &ffmpeg,
                    &encoder,
                    &rife,
                    clip,
                    &plan,
                    &scratch,
                    &destination,
                    cancelled,
                )
                .or_else(|error| {
                    if cancelled() {
                        return Err(error);
                    }
                    eprintln!(
                        "frame interpolation: RIFE unavailable ({error}); using FFmpeg minterpolate"
                    );
                    by_ffmpeg(&ffmpeg, &encoder, clip, &plan, &destination, cancelled)
                }),
                None => by_ffmpeg(&ffmpeg, &encoder, clip, &plan, &destination, cancelled),
            }
        };
        // Whichever route ran, the frames it extracted go: a RIFE run that
        // failed halfway and fell back to FFmpeg used to leave a folder of
        // PNGs behind for every such clip (audit 2026-12-23, finding 4).
        let _ = std::fs::remove_dir_all(&scratch);
        if let Err(error) = result {
            if cancelled() {
                // The export is stopping: no stand-in for this clip, and no
                // error to report - the render loop reports the cancel.
                return Ok(Some(folder.clone()));
            }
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

    /// A source clip for the tests, written with an encoder every FFmpeg
    /// build has (FFV1 in Matroska). A build without libx264 - the LGPL one
    /// the development links against - would otherwise make the tests that
    /// build an H.264 source skip themselves.
    fn make_source(
        folder: &Path,
        name: &str,
        seconds: f64,
        ten_bit: bool,
        sound: bool,
    ) -> Option<PathBuf> {
        let path = folder.join(name);
        let mut command = hidden_command(&locate_ffmpeg());
        command.args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
        ]);
        command.arg(format!("testsrc2=size=320x180:rate=30:duration={seconds}"));
        if sound {
            command.args(["-f", "lavfi", "-i"]);
            command.arg(format!("sine=frequency=440:duration={seconds}"));
        }
        command.args(["-c:v", "ffv1", "-pix_fmt", pixel_format(ten_bit)]);
        if sound {
            command.args(["-c:a", "aac", "-shortest"]);
        }
        command.arg(&path);
        command
            .status()
            .ok()
            .and_then(|status| status.success().then_some(path))
    }

    fn scratch(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!(
            "concat-interp-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.as_nanos())
        ));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).expect("a scratch folder");
        folder
    }

    #[test]
    fn an_encoder_the_build_has_is_read_from_its_help() {
        let help = "Encoder libx264 [libx264 H.264 / AVC / MPEG-4 AVC / MPEG-4 part 10]:\n    General capabilities: dr1 delay threads \n    Supported pixel formats: yuv420p yuvj420p yuv420p10le yuv422p10le\n";
        let encoder = parse_encoder_help("libx264", &["-preset", "veryfast", "-crf", "15"], help)
            .expect("libx264 is there");
        assert_eq!(encoder.name, "libx264");
        assert_eq!(encoder.quality, ["-preset", "veryfast", "-crf", "15"]);
        assert!(encoder.ten_bit, "it lists yuv420p10le");
    }

    #[test]
    fn an_encoder_the_build_lacks_is_none() {
        // What FFmpeg answers for an encoder it does not have - and it still
        // exits 0, so the text is all there is to go on.
        let missing = "Codec 'libx264' is not recognized by FFmpeg.\n\nExiting with exit code 0\n";
        assert!(parse_encoder_help("libx264", &[], missing).is_none());
        assert!(parse_encoder_help("libx264", &[], "").is_none());
    }

    #[test]
    fn a_ten_bit_source_only_takes_an_encoder_that_holds_ten_bits() {
        let x264 = parse_encoder_help(
            "libx264",
            &["-crf", "15"],
            "Encoder libx264 [libx264]:\n    Supported pixel formats: yuv420p yuv420p10le\n",
        )
        .expect("libx264");
        let openh264 = parse_encoder_help(
            "libopenh264",
            &["-b:v", "12M"],
            "Encoder libopenh264 [OpenH264]:\n    Supported pixel formats: yuv420p yuvj420p\n",
        )
        .expect("libopenh264");
        assert!(!openh264.ten_bit);
        // Eight bits: the first the build has. Ten: the first that can.
        assert_eq!(choose(&[openh264, x264], false), Some(openh264));
        assert_eq!(choose(&[openh264, x264], true), Some(x264));
        assert!(
            choose(&[openh264], true).is_none(),
            "nothing here can hold it"
        );
        assert!(choose(&[], false).is_none());
        assert_eq!(pixel_format(false), "yuv420p");
        assert_eq!(pixel_format(true), "yuv420p10le");
    }

    #[test]
    fn a_ten_bit_source_is_never_given_an_eight_bit_standin() {
        let folder = scratch("ten-bit");
        let Some(source) = make_source(&folder, "source.mkv", 1.5, true, false) else {
            let _ = std::fs::remove_dir_all(&folder);
            return; // ffmpeg is not on this test machine
        };
        let info = concat_media::probe(&source).expect("the source probes");
        assert_eq!(
            info.video.as_ref().expect("a video stream").bit_depth,
            10,
            "the probe reads the source's depth"
        );
        let mut clip = ExportClip::blank(ClipKind::Video, 0.0, 1.0, 0);
        clip.path = source.to_string_lossy().into_owned();
        clip.speed = 0.5;
        clip.frame_interp = true;
        clip.media_duration = Some(1.5);
        let rate = FrameRate::checked(30, 1).unwrap();
        assert!(
            plan(&clip, rate)
                .expect("a half-speed ten-bit clip is planned")
                .ten_bit,
            "a ten-bit source asks for a ten-bit stand-in"
        );

        let mut clips = vec![clip];
        prepare(&mut clips, rate, &folder.join("work"), &|| false)
            .expect("preparing does not fail");
        match clips[0].video_path_override.as_deref() {
            Some(standin) => {
                assert!(supports_deep_interpolation(&locate_ffmpeg(), &|| false));
                let info = concat_media::probe(standin).expect("the stand-in probes");
                let depth = info.video.expect("a video stream").bit_depth;
                assert!(
                    depth > 8,
                    "the stand-in keeps the source's depth, not {depth}"
                );
            }
            None => {
                // Left alone is the one right answer when nothing here can
                // hold ten bits; an 8-bit stand-in would not be.
                let ten_bit = encoders_of(&locate_ffmpeg())
                    .map(|list| list.iter().any(|encoder| encoder.ten_bit))
                    .unwrap_or(false);
                assert!(
                    !ten_bit || !supports_deep_interpolation(&locate_ffmpeg(), &|| false),
                    "both filter and encoder support ten bits, so a stand-in was expected"
                );
                assert_eq!(clips[0].path, source.to_string_lossy());
                assert_eq!(clips[0].speed, 0.5);
                assert!(!folder.join("work").exists());
            }
        }
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn prepare_makes_a_double_rate_standin_for_a_half_speed_clip() {
        let folder = scratch("double-rate");
        let Some(source) = make_source(&folder, "source.mkv", 1.5, false, false) else {
            let _ = std::fs::remove_dir_all(&folder);
            return; // ffmpeg is not on this test machine
        };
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
        let video = info.video.unwrap();
        let fps = video.frame_rate.fps().as_f64();
        assert!((fps - 60.0).abs() < 1.0, "stand-in rate is {fps}");
        assert_eq!(video.bit_depth, 8, "an 8-bit source stays 8-bit");
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_cancelled_pass_is_stopped_at_once() {
        let ffmpeg = locate_ffmpeg();
        let mut command = hidden_command(&ffmpeg);
        command.args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x180:rate=30:duration=600",
            "-f",
            "null",
            "-",
        ]);
        let started = std::time::Instant::now();
        let error = match run(command, "frame interpolation (test)", &|| true) {
            Err(error) => error,
            Ok(()) => panic!("a cancelled pass must not run to the end"),
        };
        if error.contains("could not start") {
            return; // ffmpeg is not on this test machine
        }
        assert!(error.contains("cancelled"), "{error}");
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "the cancel landed after {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn exporting_a_half_speed_clip_with_interpolation_keeps_picture_audio_in_sync() {
        use crate::{ColorSpace, ExportRequest, RateMode, Reporter, VideoCodec, render};
        use std::sync::atomic::AtomicBool;

        let folder = scratch("export");
        let Some(source) = make_source(&folder, "source.mkv", 3.0, false, true) else {
            let _ = std::fs::remove_dir_all(&folder);
            return; // ffmpeg is not on this test machine
        };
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
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .contains(".concat-interp-")
            })
            .collect();
        assert!(
            leftovers.is_empty(),
            "temporary interpolation frames are cleaned up"
        );
        let _ = std::fs::remove_dir_all(&folder);
    }
}
