// SPDX-License-Identifier: AGPL-3.0-or-later
use super::{Line, Segment, caption};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Kind {
    Speech,
    Filler,
    Pause,
}

fn push(out: &mut Vec<Line>, start: f64, end: f64, text: String, kind: Kind) {
    if end - start < 0.02 || text.is_empty() {
        return;
    }
    out.push(Line {
        start,
        end,
        text,
        kind,
        deleted: false,
        manual: None,
        group: usize::MAX,
    });
}

// Keep a short lead and tail, so automatic cuts don't land on the consonants.
fn pause(out: &mut Vec<Line>, a: f64, b: f64) {
    if b - a >= 0.40 {
        push(
            out,
            a + 0.09,
            b - 0.09,
            format!("停顿 {:.2} 秒", b - a),
            Kind::Pause,
        );
    }
}

fn filler(text: &str) -> bool {
    matches!(
        text,
        "嗯" | "呃" | "唔" | "额嗯" | "嗯嗯" | "呃呃" | "就是说" | "怎么说呢" | "然后呢"
    )
}

pub(super) fn lines(segments: Vec<Segment>, window: f64) -> Vec<Line> {
    let mut out = vec![];
    let mut last = 0f64;
    for (group, s) in segments.into_iter().enumerate() {
        let start = s.start.max(last);
        let end = s.end.min(window);
        let text = caption(&s.text);
        if !s.start.is_finite() || !s.end.is_finite() || end - start < 0.02 || text.is_empty() {
            continue;
        }
        if !out.is_empty() {
            pause(&mut out, last, start);
        }
        let first = out.len();
        last = end;
        let words: Vec<_> = s
            .words
            .iter()
            .map(|w| (caption(&w.text), w.start, w.end))
            .filter(|w| !w.0.is_empty())
            .collect();
        // Unaligned or corrected words cannot safely drive a partial deletion.
        if words.is_empty()
            || words.iter().map(|w| w.0.as_str()).collect::<String>() != text
            || words.iter().any(|w| {
                !w.1.is_finite()
                    || !w.2.is_finite()
                    || w.2 - w.1 < 0.02
                    || w.1 < start - 0.001
                    || w.2 > end + 0.001
            })
            || words.windows(2).any(|w| w[0].2 > w[1].1 + 0.001)
        {
            let kind = if filler(&text) {
                Kind::Filler
            } else {
                Kind::Speech
            };
            push(&mut out, start, end, text, kind);
            if let Some(line) = out.get_mut(first) {
                line.group = group;
            }
            continue;
        }
        let mut i = 0;
        let mut block = start;
        let mut spoken = String::new();
        while i < words.len() {
            let (word, a, b) = &words[i];
            if i > 0 && *a - words[i - 1].2 >= 0.40 {
                push(
                    &mut out,
                    block,
                    words[i - 1].2,
                    std::mem::take(&mut spoken),
                    Kind::Speech,
                );
                pause(&mut out, words[i - 1].2, *a);
                block = *a;
            }
            let mut n = 0;
            let mut candidate = String::new();
            for j in i..(i + 5).min(words.len()) {
                if j > i && words[j].1 - words[j - 1].2 >= 0.40 {
                    break;
                }
                candidate.push_str(&words[j].0);
                if filler(&candidate)
                    || (matches!(
                        candidate.as_str(),
                        "那个" | "这个" | "然后" | "就是" | "所以" | "我" | "我们" | "其实"
                    ) && words.get(j + 1).is_some_and(|w| w.1 - words[j].2 < 0.30)
                        && words[j + 1..]
                            .iter()
                            .take(3)
                            .map(|w| w.0.as_str())
                            .collect::<String>()
                            .starts_with(&candidate))
                {
                    n = j - i + 1;
                }
            }
            if n > 0 {
                push(
                    &mut out,
                    block,
                    words[i].1,
                    std::mem::take(&mut spoken),
                    Kind::Speech,
                );
                block = words[i + n - 1].2;
                push(
                    &mut out,
                    *a,
                    block,
                    words[i..i + n].iter().map(|w| w.0.as_str()).collect(),
                    Kind::Filler,
                );
                i += n;
            } else {
                spoken.push_str(word);
                i += 1;
                if i == words.len() {
                    push(
                        &mut out,
                        block,
                        end.max(*b),
                        std::mem::take(&mut spoken),
                        Kind::Speech,
                    );
                }
            }
        }
        for r in &mut out[first..] {
            r.group = group;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use concat_speech::transcribe::Segment;
    use concat_speech::words::Word;

    fn word(text: &str, start: f64, end: f64) -> Word {
        Word {
            text: text.into(),
            start,
            end,
            confidence: 1.,
            keyword: false,
        }
    }

    /// A segment with no word timings: the whole thing is one line.
    fn segment(start: f64, end: f64, text: &str) -> Segment {
        Segment {
            start,
            end,
            text: text.into(),
            words: vec![],
        }
    }

    fn kinds(rows: &[Line]) -> Vec<Kind> {
        rows.iter().map(|row| row.kind).collect()
    }

    fn texts(rows: &[Line]) -> Vec<&str> {
        rows.iter().map(|row| row.text.as_str()).collect()
    }

    #[test]
    fn a_sentence_without_word_timings_is_one_line() {
        let rows = lines(vec![segment(0.5, 2.0, "第一句。")], 10.);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].text, "第一句",
            "punctuation is not part of the caption"
        );
        assert_eq!(rows[0].kind, Kind::Speech);
        assert_eq!((rows[0].start, rows[0].end), (0.5, 2.0));
        assert_eq!(rows[0].group, 0);
        assert!(!rows[0].deleted);
    }

    #[test]
    fn nothing_said_is_no_line_at_all() {
        // Punctuation only, too short to be a word, outside the window, and
        // a time that is not a number: none of them may make a line.
        assert!(lines(vec![segment(0.0, 1.0, "，。……")], 10.).is_empty());
        assert!(lines(vec![segment(1.0, 1.01, "嗯")], 10.).is_empty());
        assert!(lines(vec![segment(12.0, 13.0, "太晚了")], 10.).is_empty());
        assert!(lines(vec![segment(f64::NAN, 1.0, "不是数")], 10.).is_empty());
        assert!(lines(vec![segment(0.0, f64::INFINITY, "不是数")], 10.).is_empty());
    }

    #[test]
    fn a_line_is_kept_inside_the_clip_window() {
        // The clip is 4 seconds long; the transcript ran past its end.
        let rows = lines(vec![segment(3.0, 6.0, "被截断")], 4.);
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].start, rows[0].end), (3.0, 4.0));
    }

    #[test]
    fn a_gap_between_sentences_becomes_a_pause() {
        let rows = lines(
            vec![segment(0.0, 1.0, "第一句"), segment(2.0, 3.0, "第二句")],
            10.,
        );
        assert_eq!(kinds(&rows), [Kind::Speech, Kind::Pause, Kind::Speech]);
        assert_eq!(texts(&rows), ["第一句", "停顿 1.00 秒", "第二句"]);
        // The pause keeps a short lead and tail, so a cut never lands on a
        // consonant at either side.
        assert!((rows[1].start - 1.09).abs() < 1e-9);
        assert!((rows[1].end - 1.91).abs() < 1e-9);
        // A gap too short to be a pause is nothing.
        let close = lines(
            vec![segment(0.0, 1.0, "第一句"), segment(1.2, 2.0, "第二句")],
            10.,
        );
        assert_eq!(kinds(&close), [Kind::Speech, Kind::Speech]);
    }

    #[test]
    fn a_sentence_that_is_only_a_filler_is_marked_as_one() {
        let rows = lines(vec![segment(0.0, 0.6, "嗯")], 10.);
        assert_eq!(kinds(&rows), [Kind::Filler]);
        let speech = lines(vec![segment(0.0, 0.6, "我们")], 10.);
        assert_eq!(
            kinds(&speech),
            [Kind::Speech],
            "「我们」 is a word, not a filler"
        );
    }

    #[test]
    fn word_timings_that_do_not_match_the_text_are_not_trusted() {
        // The words say something else than the sentence does, so a partial
        // deletion cannot be placed: the whole sentence stays one line.
        let rows = lines(
            vec![Segment {
                start: 0.0,
                end: 2.0,
                text: "我来了".into(),
                words: vec![word("我", 0.0, 0.5), word("去", 0.5, 1.0)],
            }],
            10.,
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].text, "我来了");
        assert_eq!(rows[0].kind, Kind::Speech);

        // So are words that fall outside the sentence's own range.
        let outside = lines(
            vec![Segment {
                start: 1.0,
                end: 2.0,
                text: "我来了".into(),
                words: vec![
                    word("我", 0.0, 0.5),
                    word("来", 0.5, 1.0),
                    word("了", 1.0, 1.5),
                ],
            }],
            10.,
        );
        assert_eq!(outside.len(), 1);
        assert_eq!(outside[0].text, "我来了");
    }

    #[test]
    fn a_filler_inside_a_sentence_is_cut_out_of_it() {
        let rows = lines(
            vec![Segment {
                start: 0.0,
                end: 2.0,
                text: "嗯，我我来了！".into(),
                words: vec![
                    word("嗯", 0.0, 0.2),
                    word("我", 0.2, 0.5),
                    word("我", 0.5, 0.8),
                    word("来了", 1.6, 2.0),
                ],
            }],
            10.,
        );
        // 「嗯」 is a filler word; the first 「我」 is an opener the speaker
        // stuttered on, so it goes too; the second 「我」 is kept, and the
        // pause after it makes it a line of its own.
        assert_eq!(
            kinds(&rows),
            [
                Kind::Filler,
                Kind::Filler,
                Kind::Speech,
                Kind::Pause,
                Kind::Speech
            ]
        );
        assert_eq!(texts(&rows), ["嗯", "我", "我", "停顿 0.80 秒", "来了"]);
        // Everything the sentence produced belongs to that sentence.
        assert!(rows.iter().all(|row| row.group == 0));
        assert_eq!(
            (rows[0].start, rows[0].end),
            (0.0, 0.2),
            "the filler is cut where it ends"
        );
        assert_eq!((rows[4].start, rows[4].end), (1.6, 2.0));
    }

    #[test]
    fn every_sentence_keeps_its_own_group() {
        // Gaps shorter than a pause, so each sentence makes exactly one line.
        let rows = lines(
            vec![
                segment(0.0, 1.0, "第一句"),
                segment(1.2, 2.2, "第二句"),
                segment(2.4, 3.4, "第三句"),
            ],
            10.,
        );
        let groups: Vec<usize> = rows.iter().map(|row| row.group).collect();
        assert_eq!(groups, [0, 1, 2]);
    }
}
