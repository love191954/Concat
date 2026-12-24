// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! Loudness-based automatic rough cuts.
//!
//! The idea comes from the open-source `auto-editor` (Unlicense): a first
//! pass that removes dead air by looking at how loud a clip is, rather
//! than at what was said. Concat already caches a waveform for every
//! sound file, so the analysis is arithmetic over those buckets: every
//! stretch quieter than a threshold, with a margin kept at both sides of
//! the cut, becomes a suggestion in source seconds. Nothing here edits
//! the document: the caller previews the suggestions and applies the ones
//! it wants through the document's own `RoughCut` command, which keeps
//! picture, detached sound and captions in step.

use concat_doc::model::{Content, ItemId, MediaKind, Model, Take, TimeMap};
use concat_doc::{TICKS_PER_SECOND, Tick};

use crate::media;

/// Default loudness threshold in dBFS: a stretch whose waveform peak stays
/// below this counts as silence (-35 dB is about 0.0178 linear).
pub const DEFAULT_THRESHOLD_DB: f64 = -35.0;
/// Default shortest silence worth cutting, in timeline seconds.
pub const DEFAULT_MIN_SILENCE: f64 = 0.40;
/// Default breath margin kept at both sides of every cut, in timeline seconds.
pub const DEFAULT_PAD: f64 = 0.12;
/// Default shortest cut worth making, in timeline seconds.
pub const DEFAULT_MIN_CUT: f64 = 0.20;
/// Bursts shorter than this count as a click or noise rather than speech.
const MIN_SPEECH: f64 = 0.05;
/// The shortest piece a document edit may leave, one frame at 60 fps.
const MIN_SPAN: f64 = 1.0 / 60.0;

/// Options for [`analyze`]. Durations are timeline seconds, so the same
/// margin sounds the same at any constant speed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Options {
    /// Waveform peaks below this many dBFS count as silence.
    pub threshold_db: f64,
    /// Shortest silence offered as a cut.
    pub min_silence: f64,
    /// Audio kept at each side of a cut next to speech.
    pub pad: f64,
    /// Shortest cut worth offering.
    pub min_cut: f64,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            threshold_db: DEFAULT_THRESHOLD_DB,
            min_silence: DEFAULT_MIN_SILENCE,
            pad: DEFAULT_PAD,
            min_cut: DEFAULT_MIN_CUT,
        }
    }
}

impl Options {
    /// The options with anything outside reason brought back into range.
    pub fn tidy(self) -> Options {
        Options {
            threshold_db: if self.threshold_db.is_finite() {
                self.threshold_db.clamp(-60.0, -5.0)
            } else {
                DEFAULT_THRESHOLD_DB
            },
            min_silence: if self.min_silence.is_finite() {
                self.min_silence.clamp(0.05, 30.0)
            } else {
                DEFAULT_MIN_SILENCE
            },
            pad: if self.pad.is_finite() {
                self.pad.clamp(0.0, 2.0)
            } else {
                DEFAULT_PAD
            },
            min_cut: if self.min_cut.is_finite() {
                self.min_cut.clamp(0.05, 30.0)
            } else {
                DEFAULT_MIN_CUT
            },
        }
    }

    /// The threshold as a linear waveform amplitude, as `peaks` stores it.
    pub fn threshold_amplitude(self) -> f32 {
        10f64.powf(self.threshold_db / 20.0) as f32
    }
}

/// One cut the analysis suggests: source seconds for the document command,
/// timeline seconds for showing and ordering.
#[derive(Clone, Debug, PartialEq)]
pub struct Suggestion {
    /// Stable id within the report (`silence-0`, `silence-1`, ...).
    pub id: String,
    /// What the panel shows next to the suggestion.
    pub text: String,
    /// Where the cut starts on the timeline, in seconds.
    pub start: f64,
    /// Where the cut ends on the timeline, in seconds.
    pub end: f64,
    /// Where the cut starts in the clip's source, in seconds.
    pub cut_start: f64,
    /// Where the cut ends in the clip's source, in seconds.
    pub cut_end: f64,
    /// How much timeline time the cut saves, in seconds.
    pub duration: f64,
}

/// What [`analyze`] found for one clip.
#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    /// The clip analyzed.
    pub clip: ItemId,
    /// Where the clip starts on the timeline, in seconds.
    pub clip_start: f64,
    /// Where the clip ends on the timeline, in seconds.
    pub clip_end: f64,
    /// The clip's constant playback speed.
    pub speed: f64,
    /// The loudness threshold used, in dBFS.
    pub threshold_db: f64,
    /// Suggested cuts, in timeline order.
    pub suggestions: Vec<Suggestion>,
    /// Total timeline seconds saved if every suggestion is applied.
    pub savings: f64,
    /// Plain-language notes for the panel, if any.
    pub note: Option<String>,
}

impl Report {
    /// Source-time spans of the suggestions named by `ids`, or all when
    /// `ids` is `None`.
    pub fn spans_for(&self, ids: Option<&[String]>) -> Vec<(f64, f64)> {
        self.suggestions
            .iter()
            .filter(|s| match ids {
                None => true,
                Some(ids) => ids.iter().any(|id| id == &s.id),
            })
            .map(|s| (s.cut_start, s.cut_end))
            .collect()
    }
}

fn tick_seconds(t: Tick) -> f64 {
    t.get() as f64 / TICKS_PER_SECOND as f64
}

/// The earliest picture or sound clip on the showing timeline that plays
/// sound, at one constant forward speed.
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
            if speed.num() <= 0 || speed.den() == 0 {
                continue;
            }
            if cut.take == Take::Sound {
                continue;
            }
            let Some(file) = document.media.get(cut.media) else {
                continue;
            };
            let audible = file.has_sound || matches!(file.kind, MediaKind::Audio);
            if !audible || item.sound.muted {
                continue;
            }
            let key = (start.get(), id);
            if best.is_none_or(|(best_start, best_id)| key < (best_start, best_id)) {
                best = Some(key);
            }
        }
    }
    best.map(|(_, id)| id)
        .ok_or_else(|| "There is no clip that plays sound at a constant speed.".to_owned())
}

/// Turns the active runs of a boolean track (one entry per waveform bucket)
/// into second spans, dropping blips shorter than [`MIN_SPEECH`].
fn active_runs(
    active: &[bool],
    buckets_per_second: f64,
    first: usize,
    total: usize,
) -> Vec<(f64, f64)> {
    let min_run = ((MIN_SPEECH * buckets_per_second).round() as usize).max(1);
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut start: Option<usize> = None;
    for (i, &on) in active.iter().enumerate() {
        if on {
            start.get_or_insert(i);
        } else if let Some(from) = start.take() {
            runs.push((from, i));
        }
    }
    if let Some(from) = start {
        runs.push((from, active.len()));
    }
    runs.into_iter()
        .filter(|(a, b)| b - a >= min_run)
        .map(|(a, b)| {
            (
                (first + a) as f64 / buckets_per_second,
                ((first + b).min(total)) as f64 / buckets_per_second,
            )
        })
        .collect()
}

/// Finds the stretches of a clip louder than `threshold` (linear
/// amplitude), as source-time `(start, end)` runs. Pure so it can be
/// tested without a file; [`analyze`] is the file-backed entry point.
pub fn speech_runs(
    peaks: &concat_media::peaks::Peaks,
    source_start: f64,
    source_end: f64,
    threshold: f32,
) -> Vec<(f64, f64)> {
    let count = peaks.min.len().min(peaks.max.len());
    let bps = f64::from(peaks.buckets_per_second);
    if count == 0 || bps <= 0.0 || source_end <= source_start {
        return Vec::new();
    }
    let first = ((source_start * bps).ceil().max(0.0) as usize).min(count);
    let last = ((source_end * bps).floor().max(0.0) as usize).min(count);
    if last <= first {
        return Vec::new();
    }
    let active: Vec<bool> = (first..last)
        .map(|i| (-peaks.min[i]).max(peaks.max[i]) > threshold)
        .collect();
    active_runs(&active, bps, first, count)
}

/// Analyzes a clip for silences by loudness. With `clip` left out, picks
/// the earliest clip on the showing timeline that plays sound at one
/// constant speed.
pub fn analyze(
    document: &Model,
    project: Option<&str>,
    clip: Option<ItemId>,
    options: Options,
) -> Result<Report, String> {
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
        return Err("Automatic rough cut needs a clip at one constant speed.".to_owned());
    };
    let speed_f = f64::from(speed.num()) / f64::from(speed.den());
    if speed_f <= 0.0 {
        return Err("Automatic rough cut needs forward playback.".to_owned());
    }
    let media_file = document
        .media
        .get(cut.media)
        .ok_or_else(|| "The clip's file is missing from the bin.".to_owned())?;
    let audible = media_file.has_sound || matches!(media_file.kind, MediaKind::Audio);
    if !audible || item.sound.muted || cut.take == Take::Sound {
        return Err("The selected clip does not play sound.".to_owned());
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

    let peaks = media::peaks(&media_file.path, cut.stream, project)
        .map_err(|error| format!("The waveform could not be read: {error}"))?;
    let runs = speech_runs(
        &peaks,
        clip_src_start,
        clip_src_end,
        options.threshold_amplitude(),
    );
    if runs.is_empty() {
        return Err(format!(
            "No sound above {:.0} dB was found in this clip; lower the threshold and try again.",
            options.threshold_db
        ));
    }

    let source_to_timeline = |source: f64| -> f64 {
        let content = (source * TICKS_PER_SECOND as f64 - src_in.get() as f64) / speed_f;
        clip_start + (content - item.offset.get() as f64) / TICKS_PER_SECOND as f64
    };

    let edge_src = MIN_SPAN * speed_f;
    let pad_src = options.pad * speed_f;
    let mut spans: Vec<(f64, f64)> = Vec::new();

    // Leading silence, inside the clip with one frame left at the head.
    let lead_end = runs[0].0 - pad_src;
    let lead_start = clip_src_start + edge_src;
    if (runs[0].0 - clip_src_start) / speed_f >= options.min_silence
        && (lead_end - lead_start) / speed_f >= options.min_cut
    {
        spans.push((lead_start, lead_end));
    }
    // Interior gaps between two loud runs, with the margin kept each side.
    for pair in runs.windows(2) {
        let gap = pair[1].0 - pair[0].1;
        if gap / speed_f < options.min_silence {
            continue;
        }
        let cut_start = pair[0].1 + pad_src;
        let cut_end = pair[1].0 - pad_src;
        if (cut_end - cut_start) / speed_f >= options.min_cut {
            spans.push((cut_start, cut_end));
        }
    }
    // Trailing silence, inside the clip with one frame left at the tail.
    let tail_start = runs.last().map_or(clip_src_end, |run| run.1) + pad_src;
    let tail_end = clip_src_end - edge_src;
    if (clip_src_end - runs.last().map_or(clip_src_end, |run| run.1)) / speed_f
        >= options.min_silence
        && (tail_end - tail_start) / speed_f >= options.min_cut
    {
        spans.push((tail_start, tail_end));
    }

    let mut suggestions: Vec<Suggestion> = Vec::new();
    for (i, (cut_start, cut_end)) in spans.into_iter().enumerate() {
        let duration = (cut_end - cut_start) / speed_f;
        suggestions.push(Suggestion {
            id: format!("silence-{i}"),
            text: format!("静音 {duration:.1} 秒"),
            start: source_to_timeline(cut_start),
            end: source_to_timeline(cut_end),
            cut_start,
            cut_end,
            duration,
        });
    }
    suggestions.sort_by(|a, b| {
        a.start
            .total_cmp(&b.start)
            .then_with(|| a.end.total_cmp(&b.end))
    });
    let savings: f64 = suggestions.iter().map(|s| s.duration).sum();
    let kept = (clip_end - clip_start) - savings;
    if kept <= 0.05 {
        return Err("There would be nothing left after cutting; lower the threshold or raise the minimum silence.".to_owned());
    }
    let note = if suggestions.is_empty() {
        Some(
            "No silence matched the settings; lower the threshold or shorten the minimum silence."
                .to_owned(),
        )
    } else {
        None
    };

    Ok(Report {
        clip: id,
        clip_start,
        clip_end,
        speed: speed_f,
        threshold_db: options.threshold_db,
        suggestions,
        savings,
        note,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use concat_media::peaks::Peaks;

    /// Ten seconds of 1 kHz buckets: quiet except two loud stretches.
    fn peaks_with_loud(loud: &[(f64, f64)]) -> Peaks {
        let bps = 1000.0;
        let count = 10_000;
        let mut min = vec![-0.001f32; count];
        let mut max = vec![0.001f32; count];
        for &(from, to) in loud {
            let a = (from * bps) as usize;
            let b = (to * bps) as usize;
            for i in a..b.min(count) {
                min[i] = -0.5;
                max[i] = 0.5;
            }
        }
        Peaks {
            min,
            max,
            buckets_per_second: bps as f32,
        }
    }

    #[test]
    fn finds_leading_interior_and_trailing_silence() {
        let peaks = peaks_with_loud(&[(1.0, 2.0), (3.0, 4.0)]);
        let options = Options::default();
        let runs = speech_runs(&peaks, 0.0, 10.0, options.threshold_amplitude());
        assert_eq!(runs.len(), 2);
        assert!((runs[0].0 - 1.0).abs() < 1e-3 && (runs[0].1 - 2.0).abs() < 1e-3);
        assert!((runs[1].0 - 3.0).abs() < 1e-3 && (runs[1].1 - 4.0).abs() < 1e-3);
    }

    #[test]
    fn threshold_below_noise_keeps_everything() {
        let peaks = peaks_with_loud(&[]);
        // The noise floor is 0.001 (-60 dB); a -59 dB threshold sits above it.
        let options = Options {
            threshold_db: -59.0,
            ..Options::default()
        };
        let runs = speech_runs(&peaks, 0.0, 10.0, options.tidy().threshold_amplitude());
        assert!(runs.is_empty());
    }

    #[test]
    fn blips_shorter_than_min_speech_are_ignored() {
        let peaks = peaks_with_loud(&[(1.0, 2.0), (2.02, 2.03), (3.0, 4.0)]);
        let runs = speech_runs(&peaks, 0.0, 10.0, Options::default().threshold_amplitude());
        assert_eq!(runs.len(), 2, "the 10 ms click must not count as speech");
    }

    #[test]
    fn tidy_keeps_options_in_range() {
        let options = Options {
            threshold_db: f64::NAN,
            min_silence: -1.0,
            pad: 99.0,
            min_cut: f64::INFINITY,
        }
        .tidy();
        assert_eq!(options.threshold_db, DEFAULT_THRESHOLD_DB);
        assert_eq!(options.min_silence, 0.05);
        assert_eq!(options.pad, 2.0);
        assert_eq!(options.min_cut, DEFAULT_MIN_CUT);
    }
}
