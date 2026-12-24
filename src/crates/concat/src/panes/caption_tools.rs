// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! The caption list's tools, as words alone: the fillers a person says
//! without meaning, the words that carry the point of a line, and the
//! translation of what was said.
//!
//! Each is a pure function of a caption's text, so the pane can show what
//! it found before anything is applied, and apply it as one undoable
//! edit. Nothing here reads the document or the window.

use std::collections::HashMap;

use serde_json::{Value, json};

// ----- 去水词: the words a person says without meaning -----

/// The sounds that hold a sentence together while it is being thought
/// of. One character each, and taken out wherever they stand: they are
/// almost never part of a word.
pub const INTERJECTIONS: &[char] = &[
    '嗯', '呃', '额', '啊', '哦', '唔', '咦', '唉', '哎', '诶', '欸',
];

/// Fillers of more than one character, which are only taken out where
/// they stand alone between stops: 「那个，我们今天讲三点」 loses its
/// 「那个」, and 「那个地方」, where it is part of the sentence, keeps it.
pub const PHRASES: &[&str] = &[
    "那个",
    "这个",
    "就是说",
    "怎么说呢",
    "你知道吗",
    "你知道吧",
    "对吧",
    "对不对",
    "是不是",
    "然后呢",
    "其实呢",
    "基本上",
    "那个啥",
    "哎呀",
    "哎哟",
    "所以说",
    "那么",
    "就是",
    "然后",
    "其实",
];

/// English fillers: one word each, taken out as a whole word, and the
/// phrases among them where they stand alone between stops.
pub const ENGLISH: &[&str] = &[
    "um", "uh", "er", "ah", "hmm", "uhh", "uhm", "erm", "you know", "i mean", "sort of", "kind of",
];

/// Every filler there is, longest first, so that a chip's word is the
/// word that was found.
pub fn every_filler() -> Vec<String> {
    let mut out: Vec<String> = INTERJECTIONS.iter().map(|c| c.to_string()).collect();
    out.extend(PHRASES.iter().map(|p| (*p).to_owned()));
    out.extend(ENGLISH.iter().map(|p| (*p).to_owned()));
    out
}

/// Every filler but those switched off, as the finder takes them.
pub fn active_fillers(off: &[String]) -> Vec<String> {
    every_filler()
        .into_iter()
        .filter(|word| !off.iter().any(|off| off == word))
        .collect()
}

/// A stop: what a filler stands between when it is said for its own sake.
fn is_stop(c: char) -> bool {
    c.is_whitespace()
        || c.is_ascii_punctuation()
        || matches!(
            c,
            '，' | '。'
                | '！'
                | '？'
                | '；'
                | '：'
                | '、'
                | '…'
                | '—'
                | '“'
                | '”'
                | '‘'
                | '’'
                | '（'
                | '）'
                | '《'
                | '》'
                | '「'
                | '」'
        )
}

/// A stop that only joins: one that a line does not start with once its
/// filler has gone.
fn is_weak_stop(c: char) -> bool {
    matches!(c, '，' | '、' | '；' | '：' | ',' | ';' | ':')
}

/// How much a stop ends a sentence, so that two in a row keep the one
/// that does.
fn stop_strength(c: char) -> u8 {
    match c {
        '。' | '！' | '？' | '.' | '!' | '?' => 3,
        '，' | '、' | '；' | '：' | ',' | ';' | ':' => 2,
        _ => 1,
    }
}

fn same(a: char, b: char) -> bool {
    a == b || (a.is_ascii() && b.is_ascii() && a.eq_ignore_ascii_case(&b))
}

/// Whether the stretch at `at`, `len` characters long, is a whole word:
/// no letter or digit just before or after it.
fn whole_word(chars: &[char], at: usize, len: usize) -> bool {
    let before = at.checked_sub(1).and_then(|b| chars.get(b)).copied();
    let after = chars.get(at + len).copied();
    !before.is_some_and(|c| c.is_alphanumeric()) && !after.is_some_and(|c| c.is_alphanumeric())
}

/// Whether the stretch at `at`, `len` characters long, stands alone
/// between stops.
fn alone(chars: &[char], at: usize, len: usize) -> bool {
    let before = at.checked_sub(1).and_then(|b| chars.get(b)).copied();
    let after = chars.get(at + len).copied();
    before.is_none_or(is_stop) && after.is_none_or(is_stop)
}

/// Every filler in `text`, as ranges of characters, in order. `active`
/// is the fillers to look for; a longer one is found before a shorter
/// one that would overlap it.
pub fn filler_spans(text: &str, active: &[String]) -> Vec<(usize, usize)> {
    let chars: Vec<char> = text.chars().collect();
    let mut taken = vec![false; chars.len()];
    let mut out: Vec<(usize, usize)> = Vec::new();
    let mut words: Vec<&String> = active.iter().collect();
    words.sort_by_key(|word| std::cmp::Reverse(word.chars().count()));
    for word in words {
        let needle: Vec<char> = word.chars().collect();
        if needle.is_empty() || needle.len() > chars.len() {
            continue;
        }
        let single = needle.len() == 1 && INTERJECTIONS.contains(&needle[0]);
        let english = needle.iter().all(|c| c.is_ascii());
        let mut at = 0;
        while at + needle.len() <= chars.len() {
            let hit = (0..needle.len()).all(|k| same(chars[at + k], needle[k]));
            let fits = if single {
                true
            } else if english {
                whole_word(&chars, at, needle.len())
                    && (needle.len() == 1 || alone(&chars, at, needle.len()))
            } else {
                alone(&chars, at, needle.len())
            };
            if hit && fits && (at..at + needle.len()).all(|i| !taken[i]) {
                for i in at..at + needle.len() {
                    taken[i] = true;
                }
                out.push((at, at + needle.len()));
                at += needle.len();
            } else {
                at += 1;
            }
        }
    }
    out.sort();
    out
}

/// `text` with its fillers taken out, and how many were: the stops that
/// are left doubled up are folded into one, a stop the line now starts
/// with is dropped, and a line with nothing but stops left is empty, for
/// the pane to delete.
pub fn strip(text: &str, active: &[String]) -> (String, usize) {
    let chars: Vec<char> = text.chars().collect();
    let spans = filler_spans(text, active);
    if spans.is_empty() {
        return (text.to_owned(), 0);
    }
    let mut kept: Vec<char> = Vec::with_capacity(chars.len());
    let mut after = 0;
    for (from, to) in &spans {
        kept.extend(&chars[after..*from]);
        after = *to;
    }
    kept.extend(&chars[after..]);
    (tidy(&kept), spans.len())
}

/// What is left of a caption once its fillers are gone, read as a line
/// again.
fn tidy(kept: &[char]) -> String {
    let mut out: Vec<char> = Vec::with_capacity(kept.len());
    let mut space = false;
    for c in kept {
        if c.is_whitespace() {
            space = true;
            continue;
        }
        if space && !out.is_empty() && !is_stop(*c) {
            out.push(' ');
        }
        space = false;
        if let Some(last) = out.last().copied()
            && is_stop(*c)
            && is_stop(last)
        {
            // Two stops in a row: the one that ends the sentence stays.
            if stop_strength(*c) > stop_strength(last) {
                out.pop();
                out.push(*c);
            }
            continue;
        }
        out.push(*c);
    }
    while out.first().is_some_and(|first| is_weak_stop(*first)) {
        out.remove(0);
    }
    if !out.iter().any(|c| c.is_alphanumeric()) {
        return String::new();
    }
    out.into_iter().collect::<String>().trim().to_owned()
}

/// Every filler found in `texts`, each with how many of it there are, the
/// most said first.
pub fn tally(texts: &[&str], active: &[String]) -> Vec<(String, usize)> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for text in texts {
        let chars: Vec<char> = text.chars().collect();
        for (from, to) in filler_spans(text, active) {
            let word: String = chars[from..to].iter().collect();
            *counts.entry(word).or_default() += 1;
        }
    }
    let mut out: Vec<(String, usize)> = counts.into_iter().collect();
    out.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    out
}

// ----- 划重点: the words that carry the point -----

/// A stretch of a caption's words worth marking, as the characters it
/// runs from and up to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pick {
    pub from: u32,
    pub to: u32,
    pub text: String,
}

/// What a number is counted in, where one follows it.
const UNITS: &[&str] = &[
    "%",
    "％",
    "℃",
    "元",
    "万",
    "亿",
    "倍",
    "个",
    "次",
    "年",
    "月",
    "日",
    "天",
    "小时",
    "分钟",
    "秒",
    "米",
    "公里",
    "公斤",
    "克",
    "斤",
    "两",
    "位",
    "名",
    "家",
    "款",
    "件",
    "条",
    "张",
    "页",
    "度",
    "折",
    "人",
    "台",
    "辆",
    "平米",
    "平方米",
    "岁",
    "场",
    "集",
    "课",
    "分",
    "块",
    "毛",
    "角",
    "处",
    "座",
    "项",
    "套",
    "栋",
    "间",
    "户",
    "种",
    "类",
    "批",
    "届",
    "期",
    "轮",
    "支",
    "艘",
    "架",
    "群",
    "组",
];

/// What a Chinese numeral is counted in, where the count is worth
/// marking: 「三个」 is not a point, 「三款」 and 「三十万」 are.
const STRONG_UNITS: &[char] = &[
    '倍', '折', '万', '亿', '元', '款', '件', '条', '张', '位', '名', '家', '场', '集', '课', '米',
    '斤', '岁', '天', '年', '月', '日', '秒',
];

/// The words that say what follows is the point.
const SIGNALS: &[&str] = &[
    "重点是",
    "关键是",
    "核心是",
    "最重要的是",
    "最关键的是",
    "划重点",
    "记住",
    "注意",
    "一定要",
    "千万别",
    "秘诀是",
    "答案是",
    "关键在于",
    "核心在于",
];

fn is_cn_numeral(c: char) -> bool {
    matches!(
        c,
        '一' | '二'
            | '三'
            | '四'
            | '五'
            | '六'
            | '七'
            | '八'
            | '九'
            | '十'
            | '百'
            | '千'
            | '万'
            | '亿'
            | '两'
    )
}

/// Every place `needle` is in `chars`.
fn find_all(chars: &[char], needle: &[char]) -> Vec<usize> {
    if needle.is_empty() || needle.len() > chars.len() {
        return Vec::new();
    }
    (0..=chars.len() - needle.len())
        .filter(|at| (0..needle.len()).all(|k| same(chars[at + k], needle[k])))
        .collect()
}

/// The stretches of `chars` that are counted: a run of digits with the
/// unit that follows it, or a Chinese numeral with a unit worth marking.
fn numbers(chars: &[char]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < chars.len() {
        if chars[at].is_ascii_digit() {
            let start = at;
            while at < chars.len()
                && (chars[at].is_ascii_digit() || matches!(chars[at], '.' | ',' | '，' | '．'))
            {
                at += 1;
            }
            while at > start && matches!(chars[at - 1], '.' | ',' | '，' | '．') {
                at -= 1;
            }
            let mut end = at;
            for unit in UNITS {
                let unit: Vec<char> = unit.chars().collect();
                if chars[end..].starts_with(&unit) {
                    end += unit.len();
                    break;
                }
            }
            // A number on its own is a point when it is more than one
            // digit: a year, a price, a count.
            if end - start >= 2 || end > at {
                out.push((start, end));
            }
        } else if is_cn_numeral(chars[at]) {
            let start = at;
            while at < chars.len() && is_cn_numeral(chars[at]) {
                at += 1;
            }
            if chars.get(at).is_some_and(|c| STRONG_UNITS.contains(c)) {
                out.push((start, at + 1));
            }
        } else {
            at += 1;
        }
    }
    out
}

/// The stretches of `chars` inside quotation marks, without the marks.
fn quoted(chars: &[char]) -> Vec<(usize, usize)> {
    let pairs = [
        ('「', '」'),
        ('“', '”'),
        ('《', '》'),
        ('‘', '’'),
        ('"', '"'),
    ];
    let mut out = Vec::new();
    for (open, close) in pairs {
        let mut at = 0;
        while at < chars.len() {
            if chars[at] != open {
                at += 1;
                continue;
            }
            let from = at + 1;
            let end = chars[from..]
                .iter()
                .take(16)
                .position(|c| *c == close)
                .map(|at| from + at);
            match end {
                Some(to) if to > from => {
                    out.push((from, to));
                    at = to + 1;
                }
                _ => at += 1,
            }
        }
    }
    out
}

/// What each signal word is followed by, up to the next stop: the point
/// it announces.
fn signalled(chars: &[char]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    for signal in SIGNALS {
        let needle: Vec<char> = signal.chars().collect();
        for at in find_all(chars, &needle) {
            let from = at + needle.len();
            let mut to = from;
            while to < chars.len() && to - from < 10 && !is_stop(chars[to]) {
                to += 1;
            }
            if to - from >= 2 {
                out.push((from, to));
            }
        }
    }
    out
}

/// English words that stand out: an acronym in capitals, and a word
/// capitalised in the middle of a sentence, which is a name.
fn names(chars: &[char]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < chars.len() {
        if !chars[at].is_ascii_alphabetic() {
            at += 1;
            continue;
        }
        let start = at;
        while at < chars.len() && (chars[at].is_ascii_alphanumeric() || chars[at] == '\'') {
            at += 1;
        }
        let word = &chars[start..at];
        let acronym = word.len() >= 2 && word.iter().all(|c| c.is_ascii_uppercase());
        let before = start.checked_sub(1).and_then(|b| chars.get(b)).copied();
        let mid_sentence = before.is_some_and(|c| !is_stop(c) && !c.is_whitespace());
        let capitalised = word.len() >= 3
            && word[0].is_ascii_uppercase()
            && word[1..].iter().all(|c| !c.is_ascii_uppercase());
        if acronym || (capitalised && mid_sentence) {
            out.push((start, at));
        }
    }
    out
}

/// The stretches of `text` worth marking as its point, at most `most` of
/// them: what is quoted, what is counted, the names `context` gives (the
/// proper nouns told to the transcriber), what a signal word announces
/// and the names English writes with a capital. The stronger and longer
/// ones win where two would overlap, and they come back in the order
/// they are read.
pub fn keywords(text: &str, context: &[String], most: usize) -> Vec<Pick> {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() || most == 0 {
        return Vec::new();
    }
    let mut found: Vec<(usize, usize, u8)> = Vec::new();
    for (from, to) in quoted(&chars) {
        found.push((from, to, 5));
    }
    for (from, to) in numbers(&chars) {
        found.push((from, to, 4));
    }
    for name in context {
        let needle: Vec<char> = name.trim().chars().collect();
        if needle.len() < 2 {
            continue;
        }
        for at in find_all(&chars, &needle) {
            found.push((at, at + needle.len(), 4));
        }
    }
    for (from, to) in signalled(&chars) {
        found.push((from, to, 3));
    }
    for (from, to) in names(&chars) {
        found.push((from, to, 2));
    }
    found.sort_by(|a, b| {
        b.2.cmp(&a.2)
            .then((b.1 - b.0).cmp(&(a.1 - a.0)))
            .then(a.0.cmp(&b.0))
    });
    let mut taken = vec![false; chars.len()];
    let mut picks: Vec<Pick> = Vec::new();
    for (from, to, _) in found {
        if from >= to || to > chars.len() || (from..to).any(|i| taken[i]) {
            continue;
        }
        let stretch = &chars[from..to];
        let counted = stretch.iter().all(|c| c.is_ascii_digit());
        if stretch.len() < 2 && !counted {
            continue;
        }
        if !stretch.iter().any(|c| c.is_alphanumeric()) {
            continue;
        }
        for i in from..to {
            taken[i] = true;
        }
        picks.push(Pick {
            from: from as u32,
            to: to as u32,
            text: stretch.iter().collect(),
        });
        if picks.len() >= most {
            break;
        }
    }
    picks.sort_by_key(|pick| pick.from);
    picks
}

// ----- 双语字幕: what was said, in another language -----

/// The languages the bilingual captions are made in, by the name the
/// prompt gives the model.
pub const LANGUAGES: &[&str] = &[
    "英语",
    "日语",
    "韩语",
    "法语",
    "德语",
    "西班牙语",
    "俄语",
    "葡萄牙语",
    "意大利语",
    "阿拉伯语",
    "越南语",
    "泰语",
    "印尼语",
    "繁体中文",
];

/// The same languages, each in its own tongue, as the picker lists them.
pub const LANGUAGE_NAMES: &[&str] = &[
    "English",
    "日本語",
    "한국어",
    "Français",
    "Deutsch",
    "Español",
    "Русский",
    "Português",
    "Italiano",
    "العربية",
    "Tiếng Việt",
    "ไทย",
    "Bahasa Indonesia",
    "繁體中文",
];

/// How many captions are sent to the model at a time: enough to keep
/// their order and few enough for a small local model to answer.
const BATCH: usize = 10;

/// Every caption in `texts` translated into `language`, in the same
/// order, through an OpenAI-compatible chat server. `report` is told how
/// many are done and how many there are, as each batch lands.
pub fn translate(
    config: &concat_host::copilot::Config,
    texts: &[String],
    language: &str,
    report: impl Fn(usize, usize),
) -> Result<Vec<String>, String> {
    config.check()?;
    let mut out: Vec<String> = Vec::with_capacity(texts.len());
    for chunk in texts.chunks(BATCH) {
        let input = Value::Array(
            chunk
                .iter()
                .map(|text| Value::String(text.clone()))
                .collect(),
        );
        let prompt = format!(
            "把下面每一条字幕翻译成{language}。要求：口语化、简洁，长度与原句相称；\
             不要解释，不要加引号，不要加序号。\n\
             只输出一个 JSON 数组，数组里的每个元素是一条翻译后的字符串，\
             顺序与条数都与输入完全一致（共 {} 条）。\n\
             输入：{}",
            chunk.len(),
            input
        );
        let message = concat_host::copilot::chat(
            config,
            &[json!({ "role": "user", "content": prompt })],
            &[],
        )?;
        let content = message
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default();
        out.extend(answers(content, chunk.len())?);
        report(out.len(), texts.len());
    }
    Ok(out)
}

/// The model's answer read as `want` translated captions: a JSON array
/// where it gives one, and one line each where it does not.
pub fn answers(content: &str, want: usize) -> Result<Vec<String>, String> {
    let text = content.trim();
    let bare = text
        .strip_prefix("```json")
        .or_else(|| text.strip_prefix("```"))
        .map(|rest| rest.trim_end_matches("```").trim())
        .unwrap_or(text);
    if let (Some(from), Some(to)) = (bare.find('['), bare.rfind(']'))
        && from < to
        && let Ok(lines) = serde_json::from_str::<Vec<String>>(&bare[from..=to])
        && lines.len() == want
    {
        return Ok(lines);
    }
    // A model that answers in lines instead: one a caption, with whatever
    // numbering or bullet it put before it.
    let lines: Vec<String> = bare
        .lines()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .map(|line| {
            let line = line.trim_start_matches(['-', '*', '·', '•', ' ']);
            let digits = line.chars().take_while(char::is_ascii_digit).count();
            let rest = line[digits..].trim_start_matches(['.', '、', ')', '）', ':', '：', ' ']);
            if digits > 0 && !rest.is_empty() {
                rest.to_owned()
            } else {
                line.to_owned()
            }
        })
        .collect();
    if lines.len() == want {
        return Ok(lines);
    }
    Err(format!(
        "模型没有按条数回答（要 {want} 条，拿到 {} 条）：{}",
        lines.len(),
        brief(bare)
    ))
}

/// The first words of an answer, for the reason it was not understood.
fn brief(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars().take(120) {
        out.push(c);
    }
    if text.chars().count() > 120 {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn active() -> Vec<String> {
        active_fillers(&[])
    }

    #[test]
    fn every_language_has_a_name_of_its_own() {
        assert_eq!(LANGUAGES.len(), LANGUAGE_NAMES.len());
        assert!(LANGUAGE_NAMES.iter().all(|name| !name.trim().is_empty()));
    }

    #[test]
    fn a_filler_between_stops_goes_and_one_inside_a_sentence_stays() {
        assert_eq!(
            strip("那个，我们今天讲三点", &active()),
            ("我们今天讲三点".to_owned(), 1)
        );
        assert_eq!(
            strip("扬州那个地方很好", &active()),
            ("扬州那个地方很好".to_owned(), 0)
        );
    }

    #[test]
    fn an_interjection_goes_wherever_it_stands() {
        assert_eq!(
            strip("嗯，我觉得可以", &active()),
            ("我觉得可以".to_owned(), 1)
        );
        assert_eq!(
            strip("我嗯觉得可以", &active()),
            ("我觉得可以".to_owned(), 1)
        );
    }

    #[test]
    fn a_caption_that_is_nothing_but_fillers_is_left_empty() {
        assert_eq!(strip("嗯，啊。", &active()), (String::new(), 2));
        assert_eq!(strip("呃", &active()), (String::new(), 1));
    }

    #[test]
    fn a_longer_filler_is_found_before_the_shorter_one_inside_it() {
        let spans = filler_spans("那个啥，我们走", &active());
        assert_eq!(spans, [(0, 3)]);
        assert_eq!(strip("那个啥，我们走", &active()), ("我们走".to_owned(), 1));
    }

    #[test]
    fn a_switched_off_filler_is_left_alone() {
        let off = vec!["那个".to_owned()];
        let on = active_fillers(&off);
        assert_eq!(
            strip("那个，我们今天讲三点", &on),
            ("那个，我们今天讲三点".to_owned(), 0)
        );
    }

    #[test]
    fn english_fillers_are_whole_words() {
        assert_eq!(
            strip("um, this is it", &active()),
            ("this is it".to_owned(), 1)
        );
        assert_eq!(strip("umbrella", &active()), ("umbrella".to_owned(), 0));
    }

    #[test]
    fn a_count_with_a_unit_is_the_point_of_its_line() {
        let picks = keywords("扬州有各类文博场馆149处", &[], 3);
        assert_eq!(picks.len(), 1);
        assert_eq!(picks[0].text, "149处");
        assert_eq!((picks[0].from, picks[0].to), (9, 13));
    }

    #[test]
    fn a_name_told_to_the_transcriber_is_marked() {
        let context = vec!["扬州".to_owned(), "瘦西湖".to_owned()];
        let picks = keywords("扬州炒饭和瘦西湖一样有名", &context, 3);
        let words: Vec<&str> = picks.iter().map(|p| p.text.as_str()).collect();
        assert_eq!(words, ["扬州", "瘦西湖"]);
    }

    #[test]
    fn what_a_signal_word_announces_is_marked() {
        let picks = keywords("重点是火候，不是调料", &[], 3);
        assert_eq!(picks.len(), 1);
        assert_eq!(picks[0].text, "火候");
    }

    #[test]
    fn what_is_quoted_is_marked_without_its_marks() {
        let picks = keywords("列入「人类非物质文化遗产代表作名录」", &[], 3);
        assert_eq!(picks.len(), 1);
        assert_eq!(picks[0].text, "人类非物质文化遗产代表作名录");
    }

    #[test]
    fn no_more_picks_are_made_than_were_asked_for() {
        let picks = keywords("2024年扬州有149处场馆，三款产品卖了三万套", &[], 2);
        assert_eq!(picks.len(), 2);
        assert!(picks[0].from < picks[1].from, "in the order they are read");
    }

    #[test]
    fn an_answer_read_as_a_json_array_or_as_lines() {
        assert_eq!(
            answers("```json\n[\"one\", \"two\"]\n```", 2).unwrap(),
            ["one", "two"]
        );
        assert_eq!(answers("1. one\n2. two", 2).unwrap(), ["one", "two"]);
        assert!(answers("one", 2).is_err());
    }
}
