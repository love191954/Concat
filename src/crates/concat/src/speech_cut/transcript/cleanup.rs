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
