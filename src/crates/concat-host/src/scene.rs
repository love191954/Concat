// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! Scene detection: reads a clip's picture with ffmpeg's scene score and
//! lists the moments where one shot ends and the next begins. Read only;
//! the caller previews the cut points and splits the clip with the
//! document's own split command.

use concat_doc::model::{Content, ItemId, MediaKind, Model, Take, TimeMap};
use concat_doc::{TICKS_PER_SECOND, Tick};

/// Default scene-change score (0..1): ffmpeg scene scores above this count
/// as a new shot.
pub const DEFAULT_THRESHOLD: f32 = 0.30;
/// Default shortest shot, in seconds: cuts closer together than this to
/// the clip's head or the previous cut are skipped.
pub const DEFAULT_MIN_SCENE: f64 = 0.50;

/// Options for [`analyze`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Options {
    /// Scene-change score (0..1) above which a frame starts a new shot.
    pub threshold: f32,
    /// Shortest shot kept, in timeline seconds.
    pub min_scene: f64,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            threshold: DEFAULT_THRESHOLD,
            min_scene: DEFAULT_MIN_SCENE,
        }
    }
}

impl Options {
    /// Keeps the options in range: threshold 0.05..0.95, min_scene 0..60.
    pub fn tidy(self) -> Options {
        Options {
            threshold: if self.threshold.is_finite() {
                self.threshold.clamp(0.05, 0.95)
            } else {
                DEFAULT_THRESHOLD
            },
            min_scene: if self.min_scene.is_finite() {
                self.min_scene.clamp(0.0, 60.0)
            } else {
                DEFAULT_MIN_SCENE
            },
        }
    }
}

/// One cut point where a new shot begins.
#[derive(Clone, Debug, PartialEq)]
pub struct Cut {
    /// Where the new shot begins in the clip's file, in seconds.
    pub source: f64,
    /// Where the new shot begins on the timeline, in seconds.
    pub time: f64,
    /// ffmpeg's scene-change score for that frame (0..1).
    pub score: f32,
}

/// What [`analyze`] found for a clip.
#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    /// The clip analyzed.
    pub clip: ItemId,
    /// Where it starts on the timeline, in seconds.
    pub clip_start: f64,
    /// Where it ends on the timeline, in seconds.
    pub clip_end: f64,
    /// The scene score threshold used.
    pub threshold: f32,
    /// Cut points in timeline order; splitting there ends each shot.
    pub cuts: Vec<Cut>,
    /// Plain-language note for a panel, if any.
    pub note: Option<String>,
}

fn tick_seconds(t: Tick) -> f64 {
    t.get() as f64 / TICKS_PER_SECOND as f64
}

/// The earliest picture clip on the showing timeline at one constant
/// forward speed.
fn find_clip(document: &Model) -> Result<ItemId, String> {
    let showing = document
        .view
        .showing
        .ok_or_else(|| "There is no timeline showing.".to_owned())?;
    let mut best: Option<(i64, ItemId)> = None;
    for (lane, _) in document.lanes.index().of(showing) {
        for (id, start, _) in document.items.index().on_lane(lane) {
            let Some(item) = document.items.get(id) else {
                continue;
            };
            let Content::Media(cut) = &item.content else {
                continue;
            };
            let TimeMap::Linear { speed, .. } = &cut.time else {
                continue;
            };
            if speed.num() <= 0 || speed.den() == 0 || cut.take == Take::Sound {
                continue;
            }
            let Some(file) = document.media.get(cut.media) else {
                continue;
            };
            if !matches!(file.kind, MediaKind::Video) || file.path.trim().is_empty() {
                continue;
            }
            let key = (start.get(), id);
            if best.is_none_or(|(at, _)| key < (at, id)) {
                best = Some(key);
            }
        }
    }
    best.map(|(_, id)| id)
        .ok_or_else(|| "No video clip on the timeline to detect scenes in.".to_owned())
}

/// Reads the clip's picture and returns the scene changes inside it.
pub fn analyze(document: &Model, clip: Option<ItemId>, options: Options) -> Result<Report, String> {
    let options = options.tidy();
    let id = match clip {
        Some(id) => id,
        None => find_clip(document)?,
    };
    let item = document
        .items
        .get(id)
        .ok_or_else(|| format!("no clip {id} on the timeline"))?;
    let Content::Media(cut) = &item.content else {
        return Err("The selected item is not a clip.".to_owned());
    };
    let TimeMap::Linear { src_in, speed } = &cut.time else {
        return Err("Scene detection needs a clip at one constant speed.".to_owned());
    };
    let speed_f = f64::from(speed.num()) / f64::from(speed.den());
    if speed_f <= 0.0 {
        return Err("Scene detection needs forward playback.".to_owned());
    }
    let media_file = document
        .media
        .get(cut.media)
        .ok_or_else(|| "The clip's file is missing from the bin.".to_owned())?;
    if !matches!(media_file.kind, MediaKind::Video) {
        return Err("The selected clip is not a video.".to_owned());
    }
    if media_file.path.trim().is_empty() {
        return Err("The clip's file is missing from the bin.".to_owned());
    }

    let clip_start = tick_seconds(item.start);
    let clip_end = tick_seconds(item.start + item.len);
    let clip_src_start =
        (src_in.get() as f64 + item.offset.get() as f64 * speed_f) / TICKS_PER_SECOND as f64;
    let clip_src_end = (src_in.get() as f64
        + (item.offset.get() + item.len.get()) as f64 * speed_f)
        / TICKS_PER_SECOND as f64;

    let scores = run_scores(&media_file.path, options.threshold)?;
    let cuts = pick_cuts(
        &scores,
        options,
        clip_start,
        clip_end,
        clip_src_start,
        clip_src_end,
        |source| {
            let content = (source * TICKS_PER_SECOND as f64 - src_in.get() as f64) / speed_f;
            clip_start + (content - item.offset.get() as f64) / TICKS_PER_SECOND as f64
        },
    );
    let note = if cuts.is_empty() {
        Some("No scene changes matched; lower the threshold or make the clip longer.".to_owned())
    } else {
        None
    };
    Ok(Report {
        clip: id,
        clip_start,
        clip_end,
        threshold: options.threshold,
        cuts,
        note,
    })
}

/// Runs ffmpeg over `file` and reads back every frame ffmpeg's scene score
/// puts above `threshold`, with the score it gave that frame.
fn run_scores(file: &str, threshold: f32) -> Result<Vec<(f64, f32)>, String> {
    let ffmpeg = crate::qa::locate_ffmpeg()?;
    let filter = format!("select='gt(scene,{threshold:.4})',metadata=print");
    let output = crate::qa::command(&ffmpeg)
        .args(["-hide_banner", "-nostats", "-i"])
        .arg(file)
        .args(["-an", "-vf", &filter, "-f", "null", "-"])
        .output()
        .map_err(|error| format!("could not start ffmpeg: {error}"))?;
    let text = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() && !text.contains("Duration:") {
        let tail: Vec<&str> = text.lines().rev().take(6).collect();
        return Err(format!(
            "ffmpeg could not read {file:?}: {}",
            tail.into_iter().rev().collect::<Vec<_>>().join(" | ")
        ));
    }
    Ok(parse_scores(&text))
}

/// Pairs each printed frame's `pts_time:` with its `lavfi.scene_score=`.
fn parse_scores(text: &str) -> Vec<(f64, f32)> {
    let mut out = Vec::new();
    let mut frame_time: Option<f64> = None;
    for line in text.lines() {
        if let Some(at) = line.find("pts_time:") {
            let rest = &line[at + "pts_time:".len()..];
            frame_time = rest
                .split_whitespace()
                .next()
                .and_then(|token| token.parse::<f64>().ok());
        } else if let Some(at) = line.find("lavfi.scene_score=") {
            let rest = &line[at + "lavfi.scene_score=".len()..];
            if let (Some(time), Some(score)) = (
                frame_time,
                rest.split_whitespace()
                    .next()
                    .and_then(|t| t.parse::<f32>().ok()),
            ) {
                out.push((time, score));
            }
        }
    }
    out
}

/// Keeps the scored frames inside the clip's source range, converted to
/// timeline seconds, and spaced at least `min_scene` apart.
fn pick_cuts(
    scores: &[(f64, f32)],
    options: Options,
    clip_start: f64,
    clip_end: f64,
    src_start: f64,
    src_end: f64,
    to_timeline: impl Fn(f64) -> f64,
) -> Vec<Cut> {
    let edge = (1.0 / 60.0f64).max(0.02);
    let mut cuts: Vec<Cut> = Vec::new();
    let mut last_source = f64::NEG_INFINITY;
    for &(source, score) in scores {
        if score < options.threshold {
            continue;
        }
        if source <= src_start + edge || source >= src_end - edge {
            continue;
        }
        let time = to_timeline(source);
        if time <= clip_start + edge || time >= clip_end - edge {
            continue;
        }
        if cuts
            .last()
            .is_some_and(|last| time - last.time < options.min_scene || source - last_source < 0.0)
        {
            continue;
        }
        last_source = source;
        cuts.push(Cut {
            source,
            time,
            score,
        });
    }
    cuts.sort_by(|a, b| a.time.total_cmp(&b.time));
    cuts
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "[Parsed_metadata_1 @ 000001] frame:0    pts:0       pts_time:0\n\
[Parsed_metadata_1 @ 000001] lavfi.scene_score=0.000000\n\
[Parsed_metadata_1 @ 000001] frame:30   pts:38400   pts_time:1.25\n\
[Parsed_metadata_1 @ 000001] lavfi.scene_score=0.612345\n\
[Parsed_metadata_1 @ 000001] frame:60   pts:76800   pts_time:2.5\n\
[Parsed_metadata_1 @ 000001] lavfi.scene_score=0.4\n";

    #[test]
    fn parses_frame_times_and_scores() {
        let scores = parse_scores(SAMPLE);
        assert_eq!(scores.len(), 3);
        assert!((scores[1].0 - 1.25).abs() < 1e-9);
        assert!((scores[1].1 - 0.612345).abs() < 1e-6);
    }

    #[test]
    fn keeps_cuts_inside_the_clip_and_apart_by_min_scene() {
        let options = Options {
            threshold: 0.3,
            min_scene: 0.5,
        };
        let scores = vec![
            (0.1, 0.9), // before the clip's source range
            (1.25, 0.61),
            (1.40, 0.9), // too close to the previous cut
            (2.5, 0.4),
            (9.9, 0.9), // past the clip's source range
        ];
        // 2x speed, clip starts at timeline 10 s with 1 s of source offset.
        let cuts = pick_cuts(&scores, options, 10.0, 20.0, 0.5, 9.0, |source| {
            10.0 + (source - 1.0) / 2.0
        });
        assert_eq!(cuts.len(), 2, "{cuts:?}");
        assert!((cuts[0].time - 10.125).abs() < 1e-9);
        assert!((cuts[1].time - 10.75).abs() < 1e-9);
    }

    #[test]
    fn tidy_keeps_options_in_range() {
        let options = Options {
            threshold: f32::NAN,
            min_scene: -3.0,
        }
        .tidy();
        assert_eq!(options.threshold, DEFAULT_THRESHOLD);
        assert_eq!(options.min_scene, 0.0);
    }
}
