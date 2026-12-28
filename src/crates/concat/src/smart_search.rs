// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors
//! Smart search across the media bin, the clips on the timeline and the
//! words of every caption/title, in one box.
//!
//! A tiny local matcher rather than a model call: it strips the filler
//! words a spoken request carries ("帮我找…的那一段", "about … clip"), then
//! matches exact phrases, all keywords, or a majority of overlapping
//! two-character chunks for Chinese. That last path lets "报名流程" find
//! "先点报名进入流程" without a word segmenter.

use crate::doc_view;
use crate::ui::SearchHitData;

const MAX_HITS: usize = 40;

/// Filler phrases a spoken or typed request wraps around what it wants.
/// Longest first, so "那一段" wins over "段".
const FILLERS: &[&str] = &[
    "帮我找一下",
    "帮我找找",
    "帮我找",
    "找一下",
    "看一下",
    "有没有",
    "那一段",
    "那一个",
    "这一段",
    "这一个",
    "那个",
    "这个",
    "里面",
    "关于",
    "视频",
    "片段",
    "素材",
    "镜头",
    "内容",
    "一下",
    "帮我",
    "看看",
    "请",
    "找",
    "的",
    "讲",
    "说",
    "里",
    "中",
    " a ",
    " the ",
    " clip",
    " video",
    " about",
];

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || ('\u{4e00}'..='\u{9fff}').contains(&c)
}

fn normalise(text: &str) -> String {
    text.trim().to_lowercase()
}

fn strip_fillers(query: &str) -> String {
    // Only the ends of the request are wrappers: "帮我找讲报名的视频的" loses
    // its lead-ins and tails, while "短视频" keeps its word because taking
    // "视频" off would leave a single character behind.
    let mut out = query.trim().to_string();
    loop {
        let before = out.clone();
        let trimmed = out.trim();
        for filler in FILLERS {
            let filler = filler.trim();
            if filler.is_empty() {
                continue;
            }
            let stripped = trimmed
                .strip_prefix(filler)
                .map(|rest| rest.trim_start())
                .filter(|rest| rest.chars().count() >= 2)
                .or_else(|| {
                    trimmed
                        .strip_suffix(filler)
                        .map(|rest| rest.trim_end())
                        .filter(|rest| rest.chars().count() >= 2)
                });
            if let Some(rest) = stripped {
                out = rest.to_string();
                break;
            }
        }
        if out == before {
            break;
        }
    }
    out.trim().to_string()
}

fn tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    for c in text.chars() {
        if is_word(c) {
            current.push(c);
        } else if !current.is_empty() {
            out.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

fn bigrams(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().filter(|c| is_word(*c)).collect();
    chars
        .windows(2)
        .map(|pair| pair.iter().collect::<String>())
        .collect()
}

/// How well `haystack` answers `query`, or None when it does not. Larger
/// is a better match.
pub(crate) fn score(query: &str, haystack: &str) -> Option<u32> {
    let query = normalise(query);
    if query.is_empty() {
        return None;
    }
    let hay = normalise(haystack);
    if hay.contains(&query) {
        return Some(120);
    }
    let cleaned = strip_fillers(&query);
    if !cleaned.is_empty() && hay.contains(&cleaned) {
        return Some(100);
    }
    let raw_tokens = tokens(&query);
    if !raw_tokens.is_empty() && raw_tokens.iter().all(|word| hay.contains(word)) {
        return Some(90 + raw_tokens.len().min(5) as u32 * 2);
    }
    let clean_tokens = tokens(&cleaned);
    if clean_tokens.len() > 1 && clean_tokens.iter().all(|word| hay.contains(word)) {
        return Some(84);
    }
    // Overlapping two-character chunks, on the cleaned words and on the
    // raw request: if stripping a wrapper happened to bite a real word
    // ("中国历史" losing its leading 中), the raw chunks still match.
    let chunks = |text: &str| -> Option<u32> {
        let pairs = bigrams(text);
        if pairs.len() < 2 {
            return None;
        }
        let found = pairs
            .iter()
            .filter(|pair| hay.contains(pair.as_str()))
            .count();
        (found >= 2 && found * 2 >= pairs.len()).then(|| 40 + (found * 40 / pairs.len()) as u32)
    };
    chunks(&cleaned).max(chunks(&query))
}

fn ellipse(text: &str, limit: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= limit {
        return flat;
    }
    let mut out: String = flat.chars().take(limit.saturating_sub(1)).collect();
    out.push('…');
    out
}

impl crate::studio::Studio {
    /// Recomputes the smart search rows for `query`. Empty query clears
    /// them. Called on every keystroke in the search dialog.
    pub fn search_update(&mut self, query: &str) {
        self.search_query = query.to_string();
        self.search_hits.clear();
        if query.trim().is_empty() {
            return;
        }
        let doc = self.committed();
        let fps = doc_view::rate(doc) as f32;
        let mut found: Vec<(u32, f32, String, SearchHitData)> = Vec::new();

        // The timeline first: captions and titles, then pictures/sounds.
        for (id, item) in doc_view::items(doc) {
            let id_text = id.to_string();
            let title = doc_view::title(item);
            let media = doc_view::media_of(doc, item);
            let lane_caption =
                doc_view::lane(doc, item.lane).is_some_and(|lane| lane.captions.is_some());
            let (kind, haystack, label, snippet) = match title {
                Some(title) => {
                    let words = title.content.as_str();
                    let mut hay = format!("{} {}", words, item.name);
                    if let Some(media) = media {
                        hay.push(' ');
                        hay.push_str(&media.name);
                    }
                    (
                        if lane_caption { "caption" } else { "text" },
                        hay,
                        ellipse(words, 80),
                        if lane_caption { "字幕" } else { "文本" }.to_owned(),
                    )
                }
                None => {
                    let name = item
                        .name
                        .trim()
                        .is_empty()
                        .then_some(media.map(|media| media.name.as_str()))
                        .flatten()
                        .unwrap_or(item.name.as_str());
                    let media_name = media.map(|media| media.name.as_str()).unwrap_or_default();
                    (
                        "clip",
                        format!("{} {}", item.name, media_name),
                        ellipse(name, 60),
                        media_name.to_owned(),
                    )
                }
            };
            if let Some(score) = score(query, &haystack) {
                let start = doc_view::start_s(item) as f32;
                let hit = SearchHitData {
                    id: id_text.clone().into(),
                    kind: kind.into(),
                    label: label.into(),
                    snippet: snippet.into(),
                    time: crate::format::frames_timecode(start, fps).into(),
                    seconds: start,
                };
                found.push((score, start, id_text, hit));
            }
        }

        // The media bin: files not necessarily placed on the timeline yet.
        for (id, media) in doc_view::bin(doc) {
            let haystack = format!("{} {}", media.name, media.path);
            if let Some(score) = score(query, &haystack) {
                let hit = SearchHitData {
                    id: format!("media:{}", id).into(),
                    kind: "media".into(),
                    label: ellipse(&media.name, 60).into(),
                    snippet: media.path.as_str().into(),
                    time: "00:00:00:00".into(),
                    seconds: 0.0,
                };
                found.push((score, -1.0, format!("media:{}", id), hit));
            }
        }

        found.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| a.1.total_cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
        });
        found.truncate(MAX_HITS);
        self.search_hits = found.into_iter().map(|(_, _, _, hit)| hit).collect();
    }

    /// A search row was clicked: a timeline hit selects its clip and parks
    /// the playhead at its start; a media-bin hit reveals that card and
    /// previews it on the monitor.
    pub fn search_picked(&mut self, id: &str, seconds: f32) {
        if let Some(media_id) = id.strip_prefix("media:") {
            self.handle(crate::panes::Msg::Media(
                crate::panes::media_bin::MediaMsg::Reveal(media_id.to_owned()),
            ));
            return;
        }
        if self.clip(id).is_none() {
            return;
        }
        self.flush_commit();
        self.pause();
        self.selection = vec![id.to_owned()];
        self.single_caption = None;
        self.transition_selected = None;
        self.seek(seconds.max(0.0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_and_keyword_queries_score() {
        assert!(score("报名", "先点报名进入流程").is_some());
        assert!(score("报名 流程", "先点报名进入流程").is_some());
        assert!(score("剪映", "Final Cut Pro").is_none());
    }

    #[test]
    fn spoken_fillers_are_stripped() {
        assert_eq!(strip_fillers("帮我找讲报名流程的那一段视频"), "报名流程");
        assert!(score("帮我找讲报名流程的那一段", "先点报名进入流程").is_some());
    }

    #[test]
    fn chinese_bigrams_find_words_in_the_middle() {
        // The exact phrase is not present, the overlapping chunks are.
        assert!(score("报名流程", "先点报名进入流程").is_some());
    }

    #[test]
    fn english_is_case_insensitive() {
        assert!(score("TITLE", "the title card").is_some());
    }

    #[test]
    fn real_words_keep_their_leading_characters() {
        assert!(score("中国历史", "中国的历史").is_some());
        assert!(score("短视频", "短视频剪辑技巧").is_some());
    }
}
