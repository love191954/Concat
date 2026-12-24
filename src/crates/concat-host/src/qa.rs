// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! Export quality assurance: the pre-flight check from the DirectCut
//! workflow, run on a finished file.
//!
//! One FFmpeg pass reports black spans (`blackdetect`), frozen spans
//! (`freezedetect`) and the loudness outline (`loudnorm`'s JSON summary),
//! and a second writes a 4×3 contact sheet so a person or an agent can
//! see what the checker saw. A file without an audio stream skips the
//! loudness checks instead of failing.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

/// A span of the file, in seconds.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Span {
    /// Where it starts, in seconds.
    pub start: f64,
    /// Where it ends, in seconds.
    pub end: f64,
    /// Its length, in seconds.
    pub duration: f64,
}

/// A measured audio summary, from `loudnorm`'s JSON report.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Audio {
    /// Integrated loudness, LUFS.
    pub integrated_lufs: f64,
    /// True peak, dBTP.
    pub true_peak_db: f64,
    /// Loudness range, LU.
    pub loudness_range: f64,
    /// The loudness target the report was measured against, LUFS.
    pub target_lufs: f64,
    /// Whether the true peak passed 0 dBFS.
    pub clipping: bool,
}

/// One finding that deserves attention.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Issue {
    /// "black", "freeze", "clipping" or "loudness".
    pub kind: String,
    /// "error" fails the report; "warning" is advisory.
    pub severity: String,
    /// Where the problem starts, when it is a span.
    pub start: Option<f64>,
    /// Where it ends, when it is a span.
    pub end: Option<f64>,
    /// Plain-language explanation.
    pub message: String,
}

/// What [`check`] found.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    /// The file checked.
    pub file: String,
    /// Its duration in seconds; zero when the probe could not read it.
    pub duration: f64,
    /// Whether no error-level issue was found.
    pub passed: bool,
    /// Black spans, in time order.
    pub black_frames: Vec<Span>,
    /// Frozen spans not already covered by a black span, in time order.
    pub frozen_frames: Vec<Span>,
    /// The audio measurement; None when there is no audio stream.
    pub audio: Option<Audio>,
    /// Every finding, in the order they were detected.
    pub issues: Vec<Issue>,
    /// The contact sheet written, when one was asked for.
    pub contact_sheet: Option<String>,
}

/// Checks `file` for black frames, frozen frames, clipping and loudness,
/// writing a 12-frame 4×3 contact sheet to `contact_sheet` when given.
pub fn check(file: &str, contact_sheet: Option<&str>, target_lufs: f64) -> Result<Report, String> {
    let path = Path::new(file);
    if !path.is_file() {
        return Err(format!("Media file is missing: {file}"));
    }
    let ffmpeg = locate_ffmpeg()?;
    let output = run_analysis(&ffmpeg, path, target_lufs)?;
    let mut report = parse_analysis(file, &output, target_lufs);
    if let Some(sheet) = contact_sheet.filter(|s| !s.trim().is_empty()) {
        make_contact_sheet(&ffmpeg, path, Path::new(sheet), report.duration)?;
        report.contact_sheet = Some(sheet.to_owned());
    }
    Ok(report)
}

/// The `ffmpeg` beside the app (the desktop install ships `motion/ffmpeg.exe`),
/// `CONCAT_FFMPEG`, or the one on `PATH`.
pub(crate) fn locate_ffmpeg() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("CONCAT_FFMPEG") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Ok(path);
        }
        return Err(format!(
            "CONCAT_FFMPEG points at a missing file: {}",
            path.display()
        ));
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
                return Ok(candidate);
            }
        }
    }
    Ok(PathBuf::from("ffmpeg"))
}

pub(crate) fn command(ffmpeg: &Path) -> Command {
    let command = Command::new(ffmpeg);
    #[cfg(windows)]
    let command = {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: a headless QA call must not flash a console.
        let mut command = command;
        command.creation_flags(0x0800_0000);
        command
    };
    command
}

fn run_analysis(ffmpeg: &Path, file: &Path, target_lufs: f64) -> Result<String, String> {
    // 0.05 rather than FFmpeg's default 0.10: blackdetect counts limited-range
    // luma below 16 + pix_th * 219, so 0.10 flags saturated blue (Y≈32 after
    // export) as black. 0.05 keeps true black (Y=16) while avoiding that.
    let video = "blackdetect=d=0.1:pix_th=0.05,freezedetect=n=-60dB:d=0.5";
    let audio = format!("loudnorm=I={target_lufs}:TP=-1.5:LRA=11:print_format=json");
    let output = command(ffmpeg)
        .args(["-hide_banner", "-nostats", "-i"])
        .arg(file)
        .args(["-vf", video, "-af", &audio, "-f", "null", "-"])
        .output()
        .map_err(|error| format!("could not start ffmpeg: {error}"))?;
    let text = String::from_utf8_lossy(&output.stderr).into_owned();
    if !output.status.success() && !text.contains("Duration:") {
        let tail: Vec<&str> = text.lines().rev().take(6).collect();
        return Err(format!(
            "ffmpeg could not read {file:?}: {}",
            tail.into_iter().rev().collect::<Vec<_>>().join(" | ")
        ));
    }
    Ok(text)
}

fn parse_analysis(file: &str, text: &str, target_lufs: f64) -> Report {
    let duration = parse_duration(text).unwrap_or(0.0);
    let black = parse_black(text);
    let frozen = subtract(&parse_freeze(text, duration), &black);
    let audio = parse_loudness(text, target_lufs);
    let mut issues = Vec::new();
    for span in &black {
        issues.push(Issue {
            kind: "black".to_owned(),
            severity: "error".to_owned(),
            start: Some(span.start),
            end: Some(span.end),
            message: format!(
                "Black frames from {:.2}s to {:.2}s ({:.2}s)",
                span.start, span.end, span.duration
            ),
        });
    }
    for span in &frozen {
        issues.push(Issue {
            kind: "freeze".to_owned(),
            severity: "error".to_owned(),
            start: Some(span.start),
            end: Some(span.end),
            message: format!(
                "Frozen picture from {:.2}s to {:.2}s ({:.2}s)",
                span.start, span.end, span.duration
            ),
        });
    }
    if let Some(audio) = &audio {
        if audio.clipping {
            issues.push(Issue {
                kind: "clipping".to_owned(),
                severity: "error".to_owned(),
                start: None,
                end: None,
                message: format!(
                    "True peak {:+.2} dBTP is above 0 dBFS; the audio clips",
                    audio.true_peak_db
                ),
            });
        }
        let off = audio.integrated_lufs - target_lufs;
        if off.abs() > 2.0 {
            issues.push(Issue {
                kind: "loudness".to_owned(),
                severity: "warning".to_owned(),
                start: None,
                end: None,
                message: format!(
                    "Integrated loudness {:.2} LUFS is {:+.2} LU from the {:.1} LUFS target (tolerance ±2 LU)",
                    audio.integrated_lufs, off, target_lufs
                ),
            });
        }
    }
    let passed = issues.iter().all(|issue| issue.severity != "error");
    Report {
        file: file.to_owned(),
        duration,
        passed,
        black_frames: black,
        frozen_frames: frozen,
        audio,
        issues,
        contact_sheet: None,
    }
}

/// `Duration: 00:00:03.00, start: ...`
fn parse_duration(text: &str) -> Option<f64> {
    let line = text.lines().find(|line| line.contains("Duration:"))?;
    let value = line
        .split("Duration:")
        .nth(1)?
        .trim()
        .split(',')
        .next()?
        .trim();
    let mut parts = value.split(':');
    let hours: f64 = parts.next()?.parse().ok()?;
    let minutes: f64 = parts.next()?.parse().ok()?;
    let seconds: f64 = parts.next()?.parse().ok()?;
    let seconds = hours * 3600.0 + minutes * 60.0 + seconds;
    seconds.is_finite().then_some(seconds)
}

fn value_after(line: &str, marker: &str) -> Option<f64> {
    let rest = line.split_once(marker)?.1.trim_start();
    let token = rest.split_whitespace().next()?;
    token.parse::<f64>().ok().filter(|value| value.is_finite())
}

fn parse_black(text: &str) -> Vec<Span> {
    let mut spans = Vec::new();
    for line in text.lines().filter(|line| line.contains("black_start:")) {
        let Some(start) = value_after(line, "black_start:") else {
            continue;
        };
        let end = value_after(line, "black_end:");
        let duration = value_after(line, "black_duration:");
        let end = end.or_else(|| duration.map(|d| start + d));
        let Some(end) = end else {
            continue;
        };
        push_span(&mut spans, start, end);
    }
    spans
}

fn parse_freeze(text: &str, duration: f64) -> Vec<Span> {
    let mut spans = Vec::new();
    let mut open: Option<(f64, Option<f64>)> = None;
    for line in text.lines() {
        if line.contains("freeze_start:") {
            if let Some(start) = value_after(line, "freeze_start:") {
                if let Some((from, to)) = open.take() {
                    push_span(&mut spans, from, to.unwrap_or(duration));
                }
                open = Some((start, None));
            }
        } else if line.contains("freeze_duration:") {
            if let (Some((start, to)), Some(length)) =
                (open.as_mut(), value_after(line, "freeze_duration:"))
            {
                *to = Some(*start + length);
            }
        } else if line.contains("freeze_end:")
            && let (Some((start, _)), Some(end)) = (open.take(), value_after(line, "freeze_end:"))
        {
            push_span(&mut spans, start, end);
        }
    }
    if let Some((start, to)) = open {
        let end = to.unwrap_or(duration);
        push_span(&mut spans, start, end);
    }
    spans
}

fn push_span(spans: &mut Vec<Span>, start: f64, end: f64) {
    if !start.is_finite() || !end.is_finite() || end <= start {
        return;
    }
    if let Some(last) = spans.last_mut()
        && (start - last.end).abs() < 1e-3
    {
        last.end = last.end.max(end);
        last.duration = last.end - last.start;
        return;
    }
    spans.push(Span {
        start,
        end,
        duration: end - start,
    });
}

/// Removes the parts of `spans` covered by `holes`, so a black stretch is
/// not also reported as a frozen one.
fn subtract(spans: &[Span], holes: &[Span]) -> Vec<Span> {
    let mut out = Vec::new();
    for span in spans {
        let mut pieces = vec![(span.start, span.end)];
        for hole in holes {
            let mut next = Vec::new();
            for (start, end) in pieces {
                if hole.end <= start || hole.start >= end {
                    next.push((start, end));
                    continue;
                }
                if hole.start > start {
                    next.push((start, hole.start));
                }
                if hole.end < end {
                    next.push((hole.end, end));
                }
            }
            pieces = next;
        }
        for (start, end) in pieces {
            push_span(&mut out, start, end);
        }
    }
    out
}

/// Measures loudness of one file, or of a span inside it, with FFmpeg's
/// `loudnorm` meter. `start` and `duration` are in seconds; this is the same
/// `Audio` summary the QA report carries.
pub fn measure_loudness(
    file: &str,
    start: Option<f64>,
    duration: Option<f64>,
    target_lufs: f64,
) -> Result<Audio, String> {
    let path = Path::new(file);
    if !path.is_file() {
        return Err(format!("Media file is missing: {file}"));
    }
    let ffmpeg = locate_ffmpeg()?;
    let filter = format!("loudnorm=I={target_lufs}:TP=-1.5:LRA=11:print_format=json");
    let mut cmd = command(&ffmpeg);
    cmd.args(["-hide_banner", "-nostats"]);
    if let Some(start) = start.filter(|s| s.is_finite() && *s > 0.0) {
        cmd.args(["-ss", &format!("{start:.6}")]);
    }
    if let Some(duration) = duration.filter(|d| d.is_finite() && *d > 0.0) {
        cmd.args(["-t", &format!("{duration:.6}")]);
    }
    let output = cmd
        .arg("-i")
        .arg(path)
        .args(["-vn", "-af", &filter, "-f", "null", "-"])
        .output()
        .map_err(|error| format!("could not start ffmpeg: {error}"))?;
    let text = String::from_utf8_lossy(&output.stderr).into_owned();
    if let Some(audio) = parse_loudness(&text, target_lufs) {
        return Ok(audio);
    }
    if !output.status.success() {
        let tail: Vec<&str> = text.lines().rev().take(6).collect();
        return Err(format!(
            "ffmpeg could not measure loudness: {}",
            tail.into_iter().rev().collect::<Vec<_>>().join(" | ")
        ));
    }
    Err(format!("No audio stream was found in {file}."))
}

/// The JSON block `loudnorm=print_format=json` writes at the end of its
/// pass. A file with no sound writes none.
fn parse_loudness(text: &str, target_lufs: f64) -> Option<Audio> {
    let marker = "\"input_i\"";
    let at = text.find(marker)?;
    let open = text[..at].rfind('{')?;
    let close = text[at..].find('}')? + at;
    let block = &text[open..=close];
    let value: serde_json::Value = serde_json::from_str(block).ok()?;
    let number = |key: &str| -> Option<f64> {
        value
            .get(key)?
            .as_str()?
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite())
    };
    let integrated_lufs = number("input_i")?;
    let true_peak_db = number("input_tp")?;
    let loudness_range = number("input_lra").unwrap_or(0.0);
    Some(Audio {
        integrated_lufs,
        true_peak_db,
        loudness_range,
        target_lufs,
        clipping: true_peak_db > 0.0,
    })
}

/// Writes a 4×3 grid (12 frames) as a JPEG or PNG by its extension.
fn make_contact_sheet(
    ffmpeg: &Path,
    file: &Path,
    sheet: &Path,
    duration: f64,
) -> Result<(), String> {
    if let Some(parent) = sheet.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    }
    let fps = if duration > 0.0 {
        (12.0 / duration).clamp(0.1, 30.0)
    } else {
        2.0
    };
    let filter = format!("fps={fps:.6},scale=320:-2,tile=4x3");
    let output = command(ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
        .arg(file)
        .args([
            "-vf",
            &filter,
            "-frames:v",
            "1",
            "-q:v",
            "3",
            "-update",
            "1",
        ])
        .arg(sheet)
        .output()
        .map_err(|error| format!("could not start ffmpeg for the contact sheet: {error}"))?;
    if !output.status.success() || !sheet.is_file() {
        let tail = String::from_utf8_lossy(&output.stderr);
        let tail: Vec<&str> = tail.lines().rev().take(4).collect();
        return Err(format!(
            "could not write the contact sheet {}: {}",
            sheet.display(),
            tail.into_iter().rev().collect::<Vec<_>>().join(" | ")
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
  Duration: 00:00:04.00, start: 0.000000, bitrate: 100 kb/s
[Parsed_freezedetect_1 @ 0x1] lavfi.freezedetect.freeze_start: 0
[Parsed_blackdetect_0 @ 0x2] black_start:0 black_end:1 black_duration:1
[Parsed_freezedetect_1 @ 0x1] lavfi.freezedetect.freeze_duration: 1
[Parsed_freezedetect_1 @ 0x1] lavfi.freezedetect.freeze_end: 1
[Parsed_freezedetect_1 @ 0x1] lavfi.freezedetect.freeze_start: 2
[Parsed_loudnorm_0 @ 0x3]
{
\t\"input_i\" : \"-5.56\",
\t\"input_tp\" : \"-2.21\",
\t\"input_lra\" : \"0.00\",
\t\"input_thresh\" : \"-15.56\"
}";

    #[test]
    fn parses_black_freezes_and_loudness() {
        let report = parse_analysis("sample.mp4", SAMPLE, -14.0);
        assert_eq!(report.duration, 4.0);
        assert_eq!(report.black_frames.len(), 1);
        assert_eq!(report.black_frames[0].start, 0.0);
        assert_eq!(report.black_frames[0].end, 1.0);
        // The freeze at 0..1 overlaps the black span, so only 2..4 stays.
        assert_eq!(report.frozen_frames.len(), 1);
        assert_eq!(report.frozen_frames[0].start, 2.0);
        assert_eq!(report.frozen_frames[0].end, 4.0);
        let audio = report.audio.expect("loudness");
        assert!((audio.integrated_lufs + 5.56).abs() < 1e-9);
        assert!(!audio.clipping);
        assert!(!report.passed);
        assert!(report.issues.iter().any(|issue| issue.kind == "black"));
        assert!(report.issues.iter().any(|issue| issue.kind == "freeze"));
        assert!(
            report
                .issues
                .iter()
                .any(|issue| issue.kind == "loudness" && issue.severity == "warning")
        );
    }

    #[test]
    fn clipping_fails_the_report() {
        let text = SAMPLE.replace("\"-2.21\"", "\"0.40\"");
        let report = parse_analysis("sample.mp4", &text, -14.0);
        assert!(report.audio.expect("audio").clipping);
        let issue = report
            .issues
            .iter()
            .find(|issue| issue.kind == "clipping")
            .expect("clipping issue");
        assert_eq!(issue.severity, "error");
    }

    #[test]
    fn a_file_without_sound_has_no_audio_or_loudness_issue() {
        let text = "  Duration: 00:00:02.00, start: 0.0\nframe= 50\n";
        let report = parse_analysis("silent.mp4", text, -14.0);
        assert!(report.audio.is_none());
        assert!(report.issues.is_empty());
        assert!(report.passed);
    }
}
