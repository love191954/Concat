// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! Speech rough-cut analysis for spoken clips.
//!
//! Reuses the captions already heard in a clip (and their word-level times)
//! to offer two kinds of suggestions: hesitation fillers to take out, and
//! long pauses between words. Pauses are checked against the clip's cached
//! waveform when it is available, and every cut leaves a breath margin at
//! both sides so speech attacks and tails are not clipped. Nothing here
//! edits the document: the caller confirms a selection and runs the
//! document's own `RoughCut` command.

use concat_doc::model::{Content, ItemId, MediaKind, Model, Take, TimeMap};
use concat_doc::{TICKS_PER_SECOND, Tick};

use crate::media;

/// Default shortest gap that is offered as a pause, in timeline seconds.
pub const DEFAULT_MIN_PAUSE: f64 = 0.65;
/// Default breath kept at both sides of a cut, in timeline seconds.
pub const DEFAULT_BREATH_PAD: f64 = 0.12;
/// Default shortest pause cut, in timeline seconds.
pub const DEFAULT_MIN_CUT: f64 = 0.20;
/// Largest waveform amplitude (0 to 1) still counted as quiet.
const QUIET_LEVEL: f32 = 0.03;
/// The shortest piece a document edit may leave, one frame at 60 fps.
const MIN_SPAN: f64 = 1.0 / 60.0;

/// Options for [`analyze`]. All durations are timeline seconds, so the same
/// breath margin sounds the same at any constant speed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Options {
    /// Shortest gap between two words that may be offered as a pause.
    pub min_pause: f64,
    /// Silence kept at each side of a cut next to speech.
    pub breath_pad: f64,
    /// Shortest pause cut that is worth offering.
    pub min_cut: f64,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            min_pause: DEFAULT_MIN_PAUSE,
            breath_pad: DEFAULT_BREATH_PAD,
            min_cut: DEFAULT_MIN_CUT,
        }
    }
}

impl Options {
    /// The options with anything outside reason brought back into range.
    pub fn tidy(self) -> Options {
        Options {
            min_pause: if self.min_pause.is_finite() {
                self.min_pause.clamp(0.1, 30.0)
            } else {
                DEFAULT_MIN_PAUSE
            },
            breath_pad: if self.breath_pad.is_finite() {
                self.breath_pad.clamp(0.0, 2.0)
            } else {
                DEFAULT_BREATH_PAD
            },
            min_cut: if self.min_cut.is_finite() {
                self.min_cut.clamp(0.05, 30.0)
            } else {
                DEFAULT_MIN_CUT
            },
        }
    }
}

/// What a suggestion takes out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A hesitation word or murmur.
    Filler,
    /// A long pause between words.
    Pause,
}

impl Kind {
    /// The word the API and the panel use.
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Filler => "filler",
            Kind::Pause => "pause",
        }
    }
}

/// One word heard in the clip, timed both on the timeline and in the
/// clip's own source.
#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    /// Position among the clip's words, earliest first.
    pub index: usize,
    /// The caption it belongs to.
    pub caption: ItemId,
    /// The word with its punctuation stripped.
    pub text: String,
    /// Where it starts on the timeline, in seconds.
    pub start: f64,
    /// Where it ends on the timeline, in seconds.
    pub end: f64,
    /// Where it starts in the clip's source, in seconds.
    pub source_start: f64,
    /// Where it ends in the clip's source, in seconds.
    pub source_end: f64,
    /// Whether the caption marks it as a keyword.
    pub keyword: bool,
    /// Whether the word is a hesitation filler.
    pub filler: bool,
}

/// One cut the analysis suggests: source seconds for the document command,
/// timeline seconds for showing and ordering.
#[derive(Clone, Debug, PartialEq)]
pub struct Suggestion {
    /// Stable id within the report (`filler-0`, `pause-1`, ...).
    pub id: String,
    /// Filler word or pause.
    pub kind: Kind,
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
    /// Whether the clip (or its detached sound) plays sound.
    pub has_sound: bool,
    /// Whether the clip's waveform was read for pause checks.
    pub waveform: bool,
    /// Every visible word heard in the clip, in timeline order.
    pub words: Vec<Word>,
    /// Suggested cuts: fillers first, then pauses, each in timeline order.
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

fn strip_punct(text: &str) -> String {
    text.trim()
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase()
}

fn is_filler(text: &str) -> bool {
    let word = strip_punct(text);
    if word.is_empty() {
        return false;
    }
    const ENGLISH: &[&str] = &[
        "um", "umm", "ummm", "uh", "uhh", "uhhh", "er", "erm", "hmm", "hmmm", "mm", "mmm", "ah",
        "ahh", "eh",
    ];
    if ENGLISH.contains(&word.as_str()) {
        return true;
    }
    let zh_filler = |c: char| {
        matches!(
            c,
            '嗯' | '呃' | '额' | '唔' | '诶' | '唉' | '噢' | '哦' | '啊' | '喔'
        )
    };
    let chars: Vec<char> = word.chars().collect();
    !chars.is_empty() && chars.len() <= 3 && chars.iter().all(|c| zh_filler(*c))
}

/// Finds the longest run of quiet buckets inside `[from, to]` of a
/// waveform, in seconds. `None` when the waveform is empty, the span is
/// not valid, or no bucket in it is quiet.
fn quiet_span(
    peaks: &concat_media::peaks::Peaks,
    from: f32,
    to: f32,
    threshold: f32,
) -> Option<(f32, f32)> {
    let count = peaks.min.len().min(peaks.max.len());
    let bps = peaks.buckets_per_second;
    if count == 0 || bps <= 0.0 || to <= from {
        return None;
    }
    let first = ((from * bps).ceil().max(0.0) as usize).min(count);
    let last = ((to * bps).floor().max(0.0) as usize).min(count);
    if first >= last {
        return None;
    }
    let (mut best, mut best_len) = (None, 0usize);
    let mut run_start: Option<usize> = None;
    for i in first..=last {
        let quiet = i < last && (-peaks.min[i]).max(peaks.max[i]) <= threshold;
        if quiet {
            run_start.get_or_insert(i);
        } else if let Some(start) = run_start.take() {
            let len = i - start;
            if len > best_len {
                best_len = len;
                best = Some((start, i));
            }
        }
    }
    let (start, end) = best?;
    let start_s = (start as f32 / bps).max(from);
    let end_s = (end as f32 / bps).min(to);
    (end_s > start_s).then_some((start_s, end_s))
}

fn find_clip(document: &Model) -> Result<ItemId, String> {
    let showing = document
        .view
        .showing
        .ok_or_else(|| "There is no timeline showing.".to_owned())?;
    let mut best: Option<(bool, i64, ItemId)> = None;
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
            if speed.num() <= 0 || speed.den() == 0 || document.media.get(cut.media).is_none() {
                continue;
            }
            if cut.take == Take::Sound {
                // Prefer the picture clip; captions are heard in it.
                continue;
            }
            let has_captions = document.items.index().heard_in(id).next().is_some();
            let key = (has_captions, start.get(), id);
            if best.is_none_or(|(best_caps, best_start, _)| {
                (key.0 && !best_caps) || (key.0 == best_caps && (key.1, key.2) < (best_start, id))
            }) {
                best = Some(key);
            }
        }
    }
    best.map(|(_, _, id)| id)
        .ok_or_else(|| "There is no clip with a constant speed to analyze.".to_owned())
}

/// Analyzes a clip for fillers and pauses. With `clip` left out, picks a
/// clip on the showing timeline that has captions heard in it (the
/// earliest such clip), or the earliest media clip with a constant speed.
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
        return Err("Speech rough cut needs a clip at one constant speed.".to_owned());
    };
    let speed_f = f64::from(speed.num()) / f64::from(speed.den());
    if speed_f <= 0.0 {
        return Err("Speech rough cut needs forward playback.".to_owned());
    }
    let media_file = document
        .media
        .get(cut.media)
        .ok_or_else(|| "The clip's file is missing from the bin.".to_owned())?;
    let clip_start = tick_seconds(item.start);
    let clip_end = tick_seconds(item.start + item.len);
    let clip_src_start =
        (src_in.get() as f64 + item.offset.get() as f64 * speed_f) / TICKS_PER_SECOND as f64;
    let clip_src_end = (src_in.get() as f64
        + (item.offset.get() + item.len.get()) as f64 * speed_f)
        / TICKS_PER_SECOND as f64;

    let sound_take = cut.take == Take::Sound;
    let detached = document.items.index().tied_to(id).any(|tied| {
        document
            .items
            .get(tied)
            .is_some_and(|it| matches!(&it.content, Content::Media(c) if c.take == Take::Sound))
    });
    let audible = media_file.has_sound || matches!(media_file.kind, MediaKind::Audio);
    let has_sound = audible && (sound_take || detached || !item.sound.muted);

    // Gather the visible words of the captions heard in this clip, with
    // their timeline and source times.
    type CaptionWord = (ItemId, String, f64, f64, f64, f64, bool, bool);
    let mut raw: Vec<CaptionWord> = Vec::new();
    let mut captions: Vec<ItemId> = document.items.index().heard_in(id).collect();
    captions.sort_by_key(|caption_id| {
        let start = document
            .items
            .get(*caption_id)
            .map_or(0, |it| it.start.get());
        (start, *caption_id)
    });
    let clip_start_tick = item.start.get();
    let clip_end_tick = (item.start + item.len).get();
    for caption_id in captions {
        let Some(caption) = document.items.get(caption_id) else {
            continue;
        };
        if caption.heard.map(|h| h.clip) != Some(id) {
            continue;
        }
        let Content::Title(title) = &caption.content else {
            continue;
        };
        let zero = caption.start.get() - caption.offset.get();
        if title.words.is_empty() {
            let text = title.content.trim();
            if text.is_empty() {
                continue;
            }
            let from = caption.start.get().max(clip_start_tick);
            let to = (caption.start + caption.len).get().min(clip_end_tick);
            if to <= from || from < clip_start_tick || to > clip_end_tick {
                continue;
            }
            let tl_start = from as f64 / TICKS_PER_SECOND as f64;
            let tl_end = to as f64 / TICKS_PER_SECOND as f64;
            let src_start = (src_in.get() as f64
                + (item.offset.get() as f64 + (from - clip_start_tick) as f64) * speed_f)
                / TICKS_PER_SECOND as f64;
            let src_end = (src_in.get() as f64
                + (item.offset.get() as f64 + (to - clip_start_tick) as f64) * speed_f)
                / TICKS_PER_SECOND as f64;
            let filler = is_filler(text);
            let (clean, keyword) = (strip_punct(text), false);
            if clean.is_empty() {
                continue;
            }
            raw.push((
                caption_id,
                text.to_owned(),
                tl_start,
                tl_end,
                src_start,
                src_end,
                keyword,
                filler,
            ));
            let _ = &clean;
            continue;
        }
        let chars: Vec<char> = title.content.chars().collect();
        for word in &title.words {
            let from = word.from as usize;
            let to = word.to as usize;
            if from >= to || to > chars.len() {
                continue;
            }
            let text: String = chars[from..to].iter().collect();
            let clean = strip_punct(&text);
            if clean.is_empty() {
                continue;
            }
            let start_tick = (zero as f64 + word.start * TICKS_PER_SECOND as f64).round() as i64;
            let end_tick = (zero as f64 + word.end * TICKS_PER_SECOND as f64).round() as i64;
            let from_tick = start_tick.max(clip_start_tick);
            let to_tick = end_tick.min(clip_end_tick);
            if to_tick <= from_tick {
                continue;
            }
            let tl_start = from_tick as f64 / TICKS_PER_SECOND as f64;
            let tl_end = to_tick as f64 / TICKS_PER_SECOND as f64;
            let src_start = (src_in.get() as f64
                + (item.offset.get() as f64 + (from_tick - clip_start_tick) as f64) * speed_f)
                / TICKS_PER_SECOND as f64;
            let src_end = (src_in.get() as f64
                + (item.offset.get() as f64 + (to_tick - clip_start_tick) as f64) * speed_f)
                / TICKS_PER_SECOND as f64;
            raw.push((
                caption_id,
                clean.clone(),
                tl_start,
                tl_end,
                src_start,
                src_end,
                word.keyword,
                is_filler(&text),
            ));
        }
    }
    raw.sort_by(|a, b| {
        a.2.total_cmp(&b.2)
            .then_with(|| a.4.total_cmp(&b.4))
            .then_with(|| a.0.cmp(&b.0))
    });
    let words: Vec<Word> = raw
        .into_iter()
        .enumerate()
        .map(
            |(index, (caption, text, start, end, source_start, source_end, keyword, filler))| {
                Word {
                    index,
                    caption,
                    text,
                    start,
                    end,
                    source_start,
                    source_end,
                    keyword,
                    filler,
                }
            },
        )
        .collect();

    let peaks = if has_sound {
        if media_file.path.trim().is_empty() {
            None
        } else {
            media::peaks(&media_file.path, cut.stream, project).ok()
        }
    } else {
        None
    };
    let waveform = peaks.is_some();
    let mut note: Option<String> = None;
    if words.is_empty() {
        note = Some(
            "No captions heard in this clip yet. Transcribe the clip and place captions first."
                .to_owned(),
        );
    } else if has_sound && !waveform {
        note = Some(
            "The waveform could not be read; pauses use word gaps with the breath margin only."
                .to_owned(),
        );
    }

    let pad_src = options.breath_pad * speed_f;
    let edge_src = 0.02 * speed_f;
    let margin_src = MIN_SPAN * speed_f;
    let source_to_timeline = |source: f64| -> f64 {
        let content = (source * TICKS_PER_SECOND as f64 - src_in.get() as f64) / speed_f;
        clip_start + (content - item.offset.get() as f64) / TICKS_PER_SECOND as f64
    };

    let mut suggestions: Vec<Suggestion> = Vec::new();
    let mut filler_no = 0usize;
    for (i, word) in words.iter().enumerate() {
        if !word.filler {
            continue;
        }
        if word.source_start <= clip_src_start + margin_src
            || word.source_end >= clip_src_end - margin_src
        {
            continue;
        }
        let prev_end = if i > 0 {
            words[i - 1].source_end
        } else {
            clip_src_start
        };
        let next_start = if i + 1 < words.len() {
            words[i + 1].source_start
        } else {
            clip_src_end
        };
        let cut_start = (word.source_start - edge_src)
            .max(prev_end + pad_src)
            .min(word.source_start)
            .max(clip_src_start + margin_src);
        let cut_end = (word.source_end + edge_src)
            .min(next_start - pad_src)
            .max(word.source_end)
            .min(clip_src_end - margin_src);
        let duration = (cut_end - cut_start) / speed_f;
        if cut_end <= cut_start || duration < MIN_SPAN {
            continue;
        }
        suggestions.push(Suggestion {
            id: format!("filler-{filler_no}"),
            kind: Kind::Filler,
            text: word.text.clone(),
            start: source_to_timeline(cut_start),
            end: source_to_timeline(cut_end),
            cut_start,
            cut_end,
            duration,
        });
        filler_no += 1;
    }

    let mut pause_no = 0usize;
    for pair in words.windows(2) {
        let (before, after) = (&pair[0], &pair[1]);
        let gap = (after.source_start - before.source_end) / speed_f;
        if gap < options.min_pause {
            continue;
        }
        let a = (before.source_end + pad_src).max(clip_src_start + margin_src);
        let b = (after.source_start - pad_src).min(clip_src_end - margin_src);
        if b <= a || (b - a) / speed_f < options.min_cut {
            continue;
        }
        let (cut_start, cut_end) = match &peaks {
            Some(p) => match quiet_span(p, a as f32, b as f32, QUIET_LEVEL) {
                Some((from, to)) => (f64::from(from), f64::from(to)),
                None => continue,
            },
            None => (a, b),
        };
        let duration = (cut_end - cut_start) / speed_f;
        if duration < options.min_cut {
            continue;
        }
        suggestions.push(Suggestion {
            id: format!("pause-{pause_no}"),
            kind: Kind::Pause,
            text: format!("停顿 {:.1} 秒", duration),
            start: source_to_timeline(cut_start),
            end: source_to_timeline(cut_end),
            cut_start,
            cut_end,
            duration,
        });
        pause_no += 1;
    }
    suggestions.sort_by(|a, b| {
        a.start
            .total_cmp(&b.start)
            .then_with(|| a.end.total_cmp(&b.end))
            .then_with(|| a.id.cmp(&b.id))
    });

    // Total time saved is over merged spans, so touching fillers count once.
    let mut spans: Vec<(f64, f64)> = suggestions
        .iter()
        .map(|s| (s.cut_start, s.cut_end))
        .collect();
    spans.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
    let mut merged: Vec<(f64, f64)> = Vec::new();
    for (a, b) in spans {
        if let Some(last) = merged.last_mut()
            && a <= last.1 + 1e-6
        {
            if b > last.1 {
                last.1 = b;
            }
            continue;
        }
        merged.push((a, b));
    }
    let savings: f64 = merged.iter().map(|(a, b)| (b - a) / speed_f).sum();

    Ok(Report {
        clip: id,
        clip_start,
        clip_end,
        speed: speed_f,
        has_sound,
        waveform,
        words,
        suggestions,
        savings,
        note,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use concat_doc::commands::{Command, Cue, run};
    use concat_doc::model::{CaptionLook, ItemId, Media, MediaId, MediaKind, Size, TimedWord};
    use concat_doc::{Document, Origin, TickLen};
    use concat_media::peaks::Peaks;

    fn secs(s: f64) -> Tick {
        Tick::new((s * TICKS_PER_SECOND as f64).round() as i64)
    }
    fn len(s: f64) -> TickLen {
        TickLen::new((s * TICKS_PER_SECOND as f64).round() as i64).unwrap()
    }

    fn doc_with_captions(words: &[(&str, f64, f64)]) -> (Document<Model>, ItemId) {
        let mut doc = Document::new();
        let applied = run(&doc, &Command::AddTimeline, Origin(0)).unwrap();
        doc = applied.commit.unwrap().document().clone();
        let add = run(
            &doc,
            &Command::AddMedia {
                media: Media {
                    path: "talk.wav".into(),
                    name: "talk.wav".into(),
                    kind: MediaKind::Audio,
                    length: Some(len(12.0)),
                    size: Size::new(0, 0),
                    has_sound: true,
                    ..Media::default()
                },
            },
            Origin(0),
        )
        .unwrap();
        doc = add.commit.unwrap().document().clone();
        let media_id: MediaId = add.applied.created.unwrap().typed().unwrap();
        let _ = media_id;
        let out = run(
            &doc,
            &Command::AddClipAtFirstFree {
                media: media_id,
                start: secs(0.0),
            },
            Origin(0),
        )
        .unwrap();
        let clip: ItemId = out.applied.created.unwrap().typed().unwrap();
        doc = out.commit.unwrap().document().clone();
        if words.is_empty() {
            return (doc, clip);
        }
        let mut times = Vec::new();
        let mut count = 0u32;
        let mut text = String::new();
        let mut cue_end = 0.0f64;
        for (word, start, end) in words {
            if !text.is_empty() {
                text.push(' ');
                count += 1;
            }
            let from = count;
            text.push_str(word);
            count += word.chars().count() as u32;
            times.push(TimedWord {
                start: *start,
                end: *end,
                from,
                to: count,
                keyword: false,
            });
            cue_end = cue_end.max(*end);
        }
        let cue = Cue {
            start: secs(0.0),
            len: len(cue_end.max(0.5)),
            words: text,
            times,
            heard: Some(clip),
        };
        let placed = run(
            &doc,
            &Command::PlaceCaptions {
                cues: vec![cue],
                look: CaptionLook::default(),
                lane: None,
            },
            Origin(0),
        )
        .unwrap();
        doc = placed.commit.unwrap().document().clone();
        (doc, clip)
    }

    #[test]
    fn fillers_and_pauses_are_suggested_with_breath_margins() {
        // words at 0-0.4, 1.0-1.4 ("um"), 3.0-3.4: gap before um is 0.6,
        // gap after is 1.6 -> one pause after the filler.
        let (doc, clip) =
            doc_with_captions(&[("hello", 0.0, 0.4), ("um", 1.0, 1.4), ("world", 3.0, 3.4)]);
        let report = analyze(&doc, None, Some(clip), Options::default()).unwrap();
        assert_eq!(report.words.len(), 3);
        assert!(report.words[1].filler);
        assert!(!report.words[0].filler);
        let fillers: Vec<_> = report
            .suggestions
            .iter()
            .filter(|s| s.kind == Kind::Filler)
            .collect();
        assert_eq!(fillers.len(), 1);
        assert!((fillers[0].cut_start - 0.98).abs() < 1e-6);
        assert!((fillers[0].cut_end - 1.42).abs() < 1e-6);
        let pauses: Vec<_> = report
            .suggestions
            .iter()
            .filter(|s| s.kind == Kind::Pause)
            .collect();
        assert_eq!(pauses.len(), 1);
        // from 1.4 (+0.12 pad = 1.52) to 3.0 (-0.12 = 2.88)
        assert!((pauses[0].cut_start - 1.52).abs() < 1e-6);
        assert!((pauses[0].cut_end - 2.88).abs() < 1e-6);
        assert!(report.savings > 1.5);
    }

    #[test]
    fn quiet_span_finds_the_longest_quiet_run() {
        let mut peaks = Peaks {
            min: vec![0.0; 2000],
            max: vec![0.0; 2000],
            buckets_per_second: 1000.0,
        };
        for i in 1400..1600 {
            peaks.max[i] = 0.5;
        }
        // 1.0..2.0 has quiet 1.0..1.4 and 1.6..2.0 (both 0.4s) with loud 1.4..1.6.
        let (a, b) = quiet_span(&peaks, 1.0, 2.0, 0.03).unwrap();
        assert!((a - 1.0).abs() < 0.002);
        assert!((b - 1.4).abs() < 0.002);
    }

    #[test]
    fn no_captions_gives_a_note_and_no_suggestions() {
        let (doc, clip) = doc_with_captions(&[]);
        let report = analyze(&doc, None, Some(clip), Options::default()).unwrap();
        assert!(report.words.is_empty());
        assert!(report.suggestions.is_empty());
        assert!(report.note.is_some());
    }
}
