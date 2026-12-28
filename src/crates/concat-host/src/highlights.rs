// SPDX-License-Identifier: AGPL-3.0-or-later

//! Highlight slices: read the words already heard in a long spoken clip and
//! propose a handful of short, self-contained windows ready to become their
//! own timelines.
//!
//! The scoring is deliberately local and explainable: a sentence is worth
//! more when it carries keyword-marked words, hook phrases that tend to open
//! a short video, and enough words to be substantial, and less when it is
//! mostly hesitation. Windows are built from whole sentences, held near the
//! requested length, and picked without overlap. No model download and no
//! network are involved, so the result is deterministic and works offline.

use std::collections::HashMap;

use concat_doc::model::ItemId;

use crate::roughcut::{Report, Word};

/// Target length and number of slices to propose.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Options {
    /// Preferred length of each highlight, in source seconds.
    pub target: f64,
    /// How many non-overlapping highlights to return at most.
    pub count: usize,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            target: 30.0,
            count: 3,
        }
    }
}

impl Options {
    /// Clamp anything outside reason: 8–180 seconds, 1–8 slices.
    pub fn tidy(self) -> Options {
        Options {
            target: self.target.clamp(8.0, 180.0),
            count: self.count.clamp(1, 8),
        }
    }

    /// Shortest and longest window accepted around the target.
    fn bounds(self) -> (f64, f64) {
        let target = self.target;
        (target * 0.50, target * 1.45)
    }
}

/// One word as the sentence builder reads it: the caption it belongs to
/// groups it with its neighbours, and the times are source seconds.
#[derive(Clone, Debug, PartialEq)]
pub struct SentenceWord {
    /// Which caption the word came from: contiguous words of one caption
    /// make one sentence.
    pub caption: u64,
    /// The word's text, punctuation already stripped.
    pub text: String,
    /// Where the word starts in the clip's source.
    pub start: f64,
    /// Where it ends in the clip's source.
    pub end: f64,
    /// Whether the caption marked it as a keyword.
    pub keyword: bool,
    /// Whether it is a hesitation filler.
    pub filler: bool,
}

/// One sentence of the transcript, timed in source seconds.
#[derive(Clone, Debug, PartialEq)]
pub struct Sentence {
    /// Where the sentence starts in the source.
    pub start: f64,
    /// Where it ends in the source.
    pub end: f64,
    /// The sentence's words joined back together.
    pub text: String,
    /// How many words it has.
    pub words: usize,
    /// How many were marked as keywords.
    pub keywords: usize,
    /// How many were hesitation fillers.
    pub fillers: usize,
    /// Loudness heat of the sentence, 0..1, from the clip's waveform.
    pub audio_heat: f64,
    /// Picture-change heat of the sentence, 0..1, from scene cuts.
    pub cut_heat: f64,
    /// The sentence's own score, before any window bonuses.
    pub score: f64,
}

/// One proposed highlight, timed in source seconds.
#[derive(Clone, Debug, PartialEq)]
pub struct Slice {
    /// One-based order after the slices are sorted by start.
    pub index: usize,
    /// Where the slice starts in the source.
    pub from: f64,
    /// Where it ends in the source.
    pub to: f64,
    /// Its selection score; higher was chosen first.
    pub score: f64,
    /// A short title made from its opening words.
    pub title: String,
    /// The whole sentences inside it, in order: what the subtitles say.
    pub sentences: Vec<Sentence>,
}

impl Slice {
    /// Length in source seconds.
    pub fn duration(&self) -> f64 {
        (self.to - self.from).max(0.0)
    }

    /// Plain transcript of the slice, sentence by sentence.
    pub fn transcript(&self) -> String {
        self.sentences
            .iter()
            .map(|sentence| sentence.text.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    }
}

const HOOKS: &[&str] = &[
    "为什么",
    "怎么",
    "如何",
    "其实",
    "千万",
    "一定",
    "关键",
    "最重要",
    "真相",
    "秘密",
    "秘诀",
    "方法",
    "技巧",
    "注意",
    "结果",
    "但是",
    "可是",
    "不过",
    "反而",
    "居然",
    "竟然",
    "终于",
    "免费",
    "爆款",
    "赚钱",
    "涨粉",
    "新手",
    "零基础",
    "不要",
    "第一",
    "第二",
    "最后",
    "总结",
    "核心",
    "重点",
    "建议",
    "避坑",
    "实测",
    "推荐",
    "干货",
    "教程",
    "指南",
    "清单",
    "ai",
    "how",
    "why",
    "best",
    "secret",
    "tips",
    "mistake",
    "free",
    "new",
];

fn hook_count(text: &str) -> usize {
    let lower = text.to_lowercase();
    HOOKS.iter().filter(|hook| lower.contains(*hook)).count()
}

/// Reaction words that often sit on the payoff of a spoken clip: laughter,
/// applause, surprise and praise. They get a small score lift so a warm or
/// funny beat is not lost behind plain narration.
const REACTIONS: &[&str] = &[
    "哈哈",
    "笑死",
    "好笑",
    "太好笑",
    "掌声",
    "鼓掌",
    "欢呼",
    "太棒",
    "绝了",
    "厉害",
    "牛逼",
    "666",
    "卧槽",
    "天哪",
    "我的天",
    "哇塞",
    "炸了",
    "离谱",
    "爱了",
    "感动",
    "惊呆",
    "震惊",
    "真的假的",
    "不会吧",
    "lol",
    "haha",
    "wow",
    "amazing",
];

fn reaction_count(text: &str) -> usize {
    let lower = text.to_lowercase();
    REACTIONS
        .iter()
        .filter(|word| lower.contains(*word))
        .count()
}

/// Convert raw per-sentence peak loudness into 0..1 heat relative to the
/// clip's median sentence. Quiet narration maps to zero, roughly 1.75× the
/// median reaches full heat. A silent clip or missing waveform stays at zero.
pub fn audio_heat(raw: &[f64]) -> Vec<f64> {
    let mut positives: Vec<f64> = raw
        .iter()
        .copied()
        .filter(|value| value.is_finite() && *value > 1e-5)
        .collect();
    if positives.is_empty() {
        return vec![0.0; raw.len()];
    }
    positives.sort_by(|a, b| a.total_cmp(b));
    let median = positives[positives.len() / 2];
    raw.iter()
        .map(|value| {
            if !value.is_finite() || *value <= 0.0 {
                0.0
            } else {
                ((*value / median - 0.75) / 1.0).clamp(0.0, 1.0)
            }
        })
        .collect()
}

/// Convert scene cut points `(source_second, score)` into 0..1 heat per
/// sentence. One strong cut or a couple of average cuts inside a sentence
/// reaches full heat, so fast-cut passages rise above static talking heads.
pub fn cut_heat(sentences: &[Sentence], cuts: &[(f64, f64)]) -> Vec<f64> {
    sentences
        .iter()
        .map(|sentence| {
            let weight: f64 = cuts
                .iter()
                .filter(|(time, _)| *time >= sentence.start && *time <= sentence.end)
                .map(|(_, score)| score.clamp(0.0, 1.0))
                .sum();
            (1.0 - (-1.4 * weight).exp()).clamp(0.0, 1.0)
        })
        .collect()
}

/// Fold loudness and picture-change heat into sentence scores. Missing
/// entries (or a shorter heat vector) count as zero.
pub fn apply_heat(sentences: &mut [Sentence], audio: &[f64], cuts: &[f64]) {
    for (index, sentence) in sentences.iter_mut().enumerate() {
        sentence.audio_heat = audio.get(index).copied().unwrap_or(0.0).clamp(0.0, 1.0);
        sentence.cut_heat = cuts.get(index).copied().unwrap_or(0.0).clamp(0.0, 1.0);
        sentence.score += sentence.audio_heat * 1.2 + sentence.cut_heat * 0.8;
    }
}

/// Join consecutive word text: a space only where two ASCII word characters
/// meet, so Chinese stays unspaced and English keeps its spaces.
fn join_words(parts: &[&str]) -> String {
    let mut out = String::new();
    for part in parts {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let needs_space = out
            .chars()
            .last()
            .zip(part.chars().next())
            .is_some_and(|(a, b)| a.is_ascii_alphanumeric() && b.is_ascii_alphanumeric());
        if needs_space {
            out.push(' ');
        }
        out.push_str(part);
    }
    out
}

/// A sentence's score from its text and word counts.
pub fn score_sentence(text: &str, words: usize, keywords: usize, fillers: usize) -> f64 {
    let length = words.min(24) as f64 * 0.06;
    let keyword = keywords as f64 * 1.6;
    let hook = hook_count(text) as f64 * 1.3;
    let reaction = reaction_count(text) as f64 * 0.7;
    let exclaim = if text.contains('?') || text.contains('？') {
        0.5
    } else {
        0.0
    };
    let number = if text.chars().any(|c| c.is_ascii_digit()) {
        0.3
    } else {
        0.0
    };
    let filler = fillers as f64 * 0.8;
    length + keyword + hook + reaction + exclaim + number - filler
}

/// Group contiguous words of one caption into sentences, in time order.
pub fn sentences_from_words(words: &[SentenceWord]) -> Vec<Sentence> {
    let mut ordered: Vec<&SentenceWord> = words
        .iter()
        .filter(|word| word.end > word.start && !word.text.trim().is_empty())
        .collect();
    ordered.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.caption.cmp(&b.caption)));
    let mut out: Vec<Sentence> = Vec::new();
    let mut group: Vec<&SentenceWord> = Vec::new();
    let flush = |group: &mut Vec<&SentenceWord>, out: &mut Vec<Sentence>| {
        if group.is_empty() {
            return;
        }
        let start = group
            .iter()
            .map(|word| word.start)
            .fold(f64::INFINITY, f64::min);
        let end = group
            .iter()
            .map(|word| word.end)
            .fold(f64::NEG_INFINITY, f64::max);
        let parts: Vec<&str> = group.iter().map(|word| word.text.as_str()).collect();
        let text = join_words(&parts);
        let keywords = group.iter().filter(|word| word.keyword).count();
        let fillers = group.iter().filter(|word| word.filler).count();
        let words = group.len();
        if !text.is_empty() && end > start {
            out.push(Sentence {
                start,
                end,
                score: score_sentence(&text, words, keywords, fillers),
                text,
                words,
                keywords,
                fillers,
                audio_heat: 0.0,
                cut_heat: 0.0,
            });
        }
        group.clear();
    };
    for word in ordered {
        if let Some(last) = group.last()
            && last.caption != word.caption
        {
            flush(&mut group, &mut out);
        }
        group.push(word);
    }
    flush(&mut group, &mut out);
    out.sort_by(|a, b| a.start.total_cmp(&b.start));
    out
}

/// Sentences from an analysed clip's heard words. Each caption is one
/// sentence; the times are the source seconds the words already carry.
pub fn sentences_from_report(report: &Report) -> Vec<Sentence> {
    let mut ids: HashMap<ItemId, u64> = HashMap::new();
    let mut next = 0u64;
    let words: Vec<SentenceWord> = report
        .words
        .iter()
        .map(|word: &Word| {
            let caption = *ids.entry(word.caption).or_insert_with(|| {
                let id = next;
                next += 1;
                id
            });
            SentenceWord {
                caption,
                text: word.text.clone(),
                start: word.source_start,
                end: word.source_end,
                keyword: word.keyword,
                filler: word.filler,
            }
        })
        .collect();
    sentences_from_words(&words)
}

fn slice_title(sentence: &Sentence) -> String {
    let mut title: String = sentence.text.chars().take(16).collect();
    if sentence.text.chars().count() > 16 {
        title.push('…');
    }
    title
}

/// Pick at most `options.count` non-overlapping highlights from `sentences`.
///
/// Each window starts at a sentence boundary, extends until its duration is
/// near the target (within 50 %–145 %), and is scored by its sentences plus
/// a bonus when its opening sentence has hooks or keywords. The best windows
/// are taken first, keeping a quarter-second gap between them, then put back
/// in source order. A transcript shorter than one target window becomes one
/// slice of the whole thing.
pub fn slices(sentences: &[Sentence], options: Options) -> Result<Vec<Slice>, String> {
    let options = options.tidy();
    if sentences.is_empty() {
        return Err("没有可用的转写句子，请先转写并生成字幕后重试。".to_owned());
    }
    let (min, max) = options.bounds();
    let span = sentences.last().map(|last| last.end).unwrap_or(0.0)
        - sentences.first().map(|first| first.start).unwrap_or(0.0);
    if span <= max && sentences.len() == 1 {
        let from = sentences[0].start.max(0.0);
        let to = sentences[0].end;
        return Ok(vec![Slice {
            index: 1,
            from,
            to,
            score: sentences[0].score,
            title: slice_title(&sentences[0]),
            sentences: sentences.to_vec(),
        }]);
    }

    let n = sentences.len();
    // Every valid window ending at `end` (exclusive), with its score.
    let mut ending: Vec<Vec<(usize, f64)>> = vec![vec![]; n + 1];
    for first in 0..n {
        let start = sentences[first].start;
        let mut total = 0.0;
        for end in first..n {
            let duration = sentences[end].end - start;
            if duration > max && end > first {
                break;
            }
            total += sentences[end].score;
            if duration >= min && duration <= max {
                let opening = &sentences[first];
                let opening_bonus =
                    hook_count(&opening.text) as f64 * 0.6 + opening.keywords as f64 * 0.4;
                let fillers: usize = sentences[first..=end].iter().map(|s| s.fillers).sum();
                let words: usize = sentences[first..=end].iter().map(|s| s.words).sum();
                let closeness =
                    1.0 - ((duration - options.target).abs() / options.target).min(1.0) * 0.7;
                let density = (words as f64 / duration.max(1.0)).min(8.0) * 0.05;
                let score = total + opening_bonus + closeness + density - fillers as f64 * 0.35;
                ending[end + 1].push((first, score));
            }
            if duration >= options.target * 1.2 {
                break;
            }
        }
    }
    let feasible = ending.iter().any(|windows| !windows.is_empty());
    if !feasible {
        let from = sentences[0].start.max(0.0);
        let to = sentences[n - 1].end;
        return Ok(vec![Slice {
            index: 1,
            from,
            to,
            score: sentences.iter().map(|s| s.score).sum(),
            title: slice_title(&sentences[0]),
            sentences: sentences.to_vec(),
        }]);
    }

    // Dynamic programming over sentence prefixes: `best[k][i]` is the best
    // total score of `k` non-overlapping windows among the first `i`
    // sentences, and `take[k][i]` records the window that ended at `i`.
    let count = options.count.min(n);
    let mut best = vec![vec![f64::NEG_INFINITY; n + 1]; count + 1];
    let mut take: Vec<Vec<Option<(usize, f64)>>> = vec![vec![None; n + 1]; count + 1];
    best[0].fill(0.0);
    for k in 1..=count {
        for i in 1..=n {
            best[k][i] = best[k][i - 1];
            for &(first, score) in &ending[i] {
                if best[k - 1][first].is_finite() {
                    let total = best[k - 1][first] + score;
                    if total > best[k][i] {
                        best[k][i] = total;
                        take[k][i] = Some((first, score));
                    }
                }
            }
        }
    }
    let Some(chosen_k) = (1..=count).rev().find(|&k| best[k][n].is_finite()) else {
        let from = sentences[0].start.max(0.0);
        let to = sentences[n - 1].end;
        return Ok(vec![Slice {
            index: 1,
            from,
            to,
            score: sentences.iter().map(|s| s.score).sum(),
            title: slice_title(&sentences[0]),
            sentences: sentences.to_vec(),
        }]);
    };
    let mut chosen: Vec<(usize, usize, f64)> = Vec::new();
    let mut k = chosen_k;
    let mut i = n;
    while k > 0 {
        if let Some((first, score)) = take[k][i] {
            chosen.push((first, i, score));
            i = first;
            k -= 1;
        } else if i > 0 {
            i -= 1;
        } else {
            break;
        }
    }
    chosen.sort_by(|a, b| sentences[a.0].start.total_cmp(&sentences[b.0].start));
    Ok(chosen
        .into_iter()
        .enumerate()
        .map(|(index, (first, end, score))| {
            let picked = &sentences[first..end];
            Slice {
                index: index + 1,
                from: picked[0].start.max(0.0),
                to: picked[picked.len() - 1].end,
                score,
                title: slice_title(&picked[0]),
                sentences: picked.to_vec(),
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(caption: u64, text: &str, start: f64, end: f64, keyword: bool) -> SentenceWord {
        SentenceWord {
            caption,
            text: text.to_owned(),
            start,
            end,
            keyword,
            filler: false,
        }
    }

    #[test]
    fn contiguous_words_of_one_caption_make_one_sentence() {
        let words = vec![
            word(0, "为什么", 0.0, 0.5, false),
            word(0, "这个方法", 0.5, 1.2, true),
            word(1, "一定", 1.5, 1.8, false),
            word(1, "要试", 1.8, 2.2, false),
        ];
        let sentences = sentences_from_words(&words);
        assert_eq!(sentences.len(), 2);
        assert_eq!(sentences[0].text, "为什么这个方法");
        assert_eq!(sentences[0].words, 2);
        assert_eq!(sentences[0].keywords, 1);
        assert_eq!(sentences[1].text, "一定要试");
        assert!(sentences[0].score > 0.0);
    }

    #[test]
    fn three_distinct_highlights_are_picked_in_source_order() {
        // Six 10-second sentences: every window of 15–43.5 s holds two or
        // three of them but no two chosen windows may overlap.
        let mut sentences = Vec::new();
        for i in 0..6 {
            let text = if i == 3 {
                "其实这个秘密最重要的是千万要记住".to_owned()
            } else {
                format!("普通叙述第{i}段")
            };
            let keywords = usize::from(i == 3) * 2;
            sentences.push(Sentence {
                start: i as f64 * 10.0,
                end: i as f64 * 10.0 + 9.0,
                words: 8,
                keywords,
                fillers: 0,
                audio_heat: 0.0,
                cut_heat: 0.0,
                score: score_sentence(&text, 8, keywords, 0),
                text,
            });
        }
        let picked = slices(
            &sentences,
            Options {
                target: 20.0,
                count: 3,
            },
        )
        .expect("slices");
        assert_eq!(picked.len(), 3);
        assert!(picked.windows(2).all(|pair| pair[0].to <= pair[1].from));
        assert!(picked.iter().any(|slice| {
            slice
                .sentences
                .iter()
                .any(|sentence| sentence.keywords == 2)
        }));
        assert!(picked.iter().all(|slice| slice.duration() >= 10.0));
        assert!(picked.iter().all(|slice| slice.duration() <= 30.0));
        for (i, slice) in picked.iter().enumerate() {
            assert_eq!(slice.index, i + 1);
        }
    }

    #[test]
    fn a_short_transcript_becomes_one_slice() {
        let sentences = vec![Sentence {
            start: 1.0,
            end: 4.0,
            text: "短句".to_owned(),
            words: 2,
            keywords: 0,
            fillers: 0,
            audio_heat: 0.0,
            cut_heat: 0.0,
            score: 0.2,
        }];
        let picked = slices(&sentences, Options::default()).expect("slices");
        assert_eq!(picked.len(), 1);
        assert_eq!((picked[0].from, picked[0].to), (1.0, 4.0));
    }

    #[test]
    fn reaction_words_and_activity_lift_the_score() {
        let plain = score_sentence("普通的一段叙述", 8, 0, 0);
        let funny = score_sentence("哈哈哈太好笑了", 8, 0, 0);
        assert!(funny > plain, "reaction words should score higher");
        let heat = audio_heat(&[0.2, 0.8, 0.2, 0.4]);
        assert_eq!(heat.len(), 4);
        assert!(heat[1] > heat[2]);
        assert!(audio_heat(&[0.0, 0.0]).iter().all(|value| *value == 0.0));
    }

    #[test]
    fn scene_cuts_and_audio_heat_raise_sentence_scores() {
        let mut sentences = vec![
            Sentence {
                start: 0.0,
                end: 4.0,
                text: "平淡铺垫".to_owned(),
                words: 4,
                keywords: 0,
                fillers: 0,
                audio_heat: 0.0,
                cut_heat: 0.0,
                score: 0.2,
            },
            Sentence {
                start: 4.0,
                end: 8.0,
                text: "高潮段落".to_owned(),
                words: 4,
                keywords: 0,
                fillers: 0,
                audio_heat: 0.0,
                cut_heat: 0.0,
                score: 0.2,
            },
        ];
        let audio = audio_heat(&[0.2, 0.9]);
        let cuts = cut_heat(&sentences, &[(5.0, 0.9), (6.5, 0.7)]);
        apply_heat(&mut sentences, &audio, &cuts);
        assert!(sentences[1].audio_heat > sentences[0].audio_heat);
        assert_eq!(sentences[0].cut_heat, 0.0);
        assert!(sentences[1].cut_heat > 0.5);
        assert!(sentences[1].score > sentences[0].score + 0.5);
    }

    #[test]
    fn empty_transcript_is_an_error() {
        assert!(slices(&[], Options::default()).is_err());
    }
}
