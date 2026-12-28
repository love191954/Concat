// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! `editCaptions`: a caption list's edits, made as one step.
//!
//! A caption is a title on a caption lane. Its words are what whitespace
//! parts in its text, counted from zero; a word's time, where it has one,
//! is its timed word's (see [`TimedWord`]).

use crate::id::TypedId;
use crate::model::{Content, Item, ItemId, LaneId, TimedWord, Title, realign_words, word_spans};
use crate::time::{TICKS_PER_SECOND, Tick, TickDur, TickLen};

use super::heard::heard_at;
use super::place::is_free;
use super::{CommandError, Ed, MIN_LEN, first_line, refuse};

/// One edit of a caption list, as `editCaptions` takes them.
#[derive(Clone, PartialEq, Debug)]
pub enum CaptionEdit {
    /// New words for a caption. Each word keeps its time where the words
    /// are as many as before, one for one; otherwise each word still there
    /// keeps its own.
    SetText {
        /// The caption.
        item: ItemId,
        /// Its words; not blank.
        text: String,
    },
    /// A caption cut in two before one of its words: the second part
    /// starts where that word is said, or, for a word with no time, as far
    /// into the caption as the word is into its text.
    Split {
        /// The caption.
        item: ItemId,
        /// The word the second part starts with; not the first.
        at_word: usize,
    },
    /// A caption cut in two at a character: the second part takes the
    /// characters from `at_char` on and starts where that character is
    /// said, or as far into the caption as it is into its text. Works for
    /// a caption that is one long run of characters, as Mandarin is.
    SplitAt {
        /// The caption.
        item: ItemId,
        /// The character the second part starts with; after the first and
        /// before the end.
        at_char: u32,
    },
    /// A caption joined with the next on its lane, which goes: the one
    /// caption runs from the first's start to the second's end, its words
    /// both's with a space between.
    Merge {
        /// The first caption.
        item: ItemId,
    },
    /// Captions moved along their lanes by as much each, none before
    /// zero. A caption moved is placed by hand, and is heard in nothing.
    Shift {
        /// The captions.
        items: Vec<ItemId>,
        /// How far; later above zero.
        by: TickDur,
    },
    /// A caption's timing set outright, the way the caption list's start
    /// and end fields do it. It may not run into a neighbour on its lane.
    Retime {
        /// The caption.
        item: ItemId,
        /// Where it now starts.
        start: Tick,
        /// How long it now is.
        len: TickLen,
    },
    /// A long caption broken into balanced shorter cues at most `max_chars`
    /// characters each, their times shared in proportion to their words.
    /// Punctuation is preferred as a break point.
    SplitLong {
        /// The caption.
        item: ItemId,
        /// Most characters a resulting cue may hold.
        max_chars: usize,
    },
    /// One of a caption's words marked as a keyword, or not. A word with
    /// no time is given one as far into the caption as it is into its
    /// text.
    SetKeyword {
        /// The caption.
        item: ItemId,
        /// The word.
        word: usize,
        /// A keyword.
        on: bool,
    },
    /// A stretch of a caption's characters marked as a keyword, or not:
    /// from the character `from` up to `to`, which may lie inside a word,
    /// as it does in a Mandarin caption, that is one long run of them. A
    /// timed word that holds the stretch is cut into the parts before it,
    /// inside it and after it, their times shared out by character, so the
    /// stretch is a word of its own in the keyword look.
    SetKeywordRange {
        /// The caption.
        item: ItemId,
        /// The first character.
        from: u32,
        /// One past the last.
        to: u32,
        /// A keyword.
        on: bool,
    },
    /// Every caption's text with `find` replaced by `with`; how many were
    /// replaced is the command's count.
    Replace {
        /// What to find; not empty.
        find: String,
        /// What to put in its place.
        with: String,
        /// Upper and lower case are told apart.
        match_case: bool,
        /// Only where `find` is a whole word: no letter or digit just
        /// before or after it.
        whole_word: bool,
        /// One caption lane; none for every caption lane of the sequence
        /// showing.
        lane: Option<LaneId>,
    },
    /// Captions taken away.
    Delete {
        /// The captions.
        items: Vec<ItemId>,
    },
}

/// The title of a caption, and the caption.
fn caption(ed: &Ed<'_>, id: ItemId) -> Result<(Item, Title), CommandError> {
    let item = ed.item(id)?;
    let on_captions =
        ed.d.lanes
            .get(item.lane)
            .is_some_and(|lane| lane.captions.is_some());
    match &item.content {
        Content::Title(title) if on_captions => Ok(((*item).clone(), title.clone())),
        _ => refuse("That is not a caption."),
    }
}

/// Seconds in ticks.
fn seconds(t: TickDur) -> f64 {
    t.get() as f64 / TICKS_PER_SECOND as f64
}

/// `old`'s timed words on `new`: one for one where the words are as many
/// and none of them is a keyword, each word still there keeping its own
/// otherwise. Where a keyword is marked the words go over by character
/// instead, so that a mark is not lost to an edit of the words around it.
pub(crate) fn words_for(old: &Title, new: &str) -> Vec<TimedWord> {
    if old.words.iter().any(|word| word.keyword) {
        return marked_words_for(&old.content, &old.words, new);
    }
    let before = word_spans(&old.content);
    let after = word_spans(new);
    if before.len() == after.len() {
        let mut out = Vec::new();
        for (word, (_, from, to)) in before.iter().zip(&after) {
            if let Some(timed) = old.words.iter().find(|w| w.from == word.1) {
                out.push(TimedWord {
                    from: *from,
                    to: *to,
                    ..*timed
                });
            }
        }
        return out;
    }
    realign_words(&old.content, &old.words, new)
}

/// The timed words of `old` on `new`, by character: a word keeps the
/// characters it still has, with its times shared out over them and its
/// keyword mark, and a word the change falls inside of keeps all of it,
/// the changed characters with it. What is gone or new is left without a
/// word of its own.
fn marked_words_for(old: &str, words: &[TimedWord], new: &str) -> Vec<TimedWord> {
    let old_chars: Vec<char> = old.chars().collect();
    let new_chars: Vec<char> = new.chars().collect();
    // What the two texts share at the start and at the end; all between
    // is what the edit changed.
    let most = old_chars.len().min(new_chars.len());
    let prefix = old_chars
        .iter()
        .zip(&new_chars)
        .take_while(|(a, b)| a == b)
        .count();
    let suffix = old_chars
        .iter()
        .rev()
        .zip(new_chars.iter().rev())
        .take_while(|(a, b)| a == b)
        .take(most - prefix)
        .count();
    let changed_to = old_chars.len() - suffix;
    let shift = new_chars.len() as i64 - old_chars.len() as i64;
    let moved = |at: usize| usize::try_from(at as i64 + shift).unwrap_or(new_chars.len());
    let mut out: Vec<TimedWord> = Vec::with_capacity(words.len());
    for word in words {
        let from = (word.from as usize).min(old_chars.len());
        let to = (word.to as usize).clamp(from, old_chars.len());
        if from < prefix && to > changed_to {
            // The change is inside the word: it goes on over it.
            out.push(TimedWord {
                from: from as u32,
                to: moved(to) as u32,
                start: word.start,
                end: word.end,
                keyword: word.keyword,
            });
            continue;
        }
        let kept: Vec<(usize, usize)> = [(from, to.min(prefix)), (from.max(changed_to), to)]
            .into_iter()
            .filter(|(a, b)| a < b)
            .collect();
        let chars: usize = kept.iter().map(|(a, b)| b - a).sum();
        let span = (word.end - word.start).max(0.0);
        let mut at = word.start;
        for (a, b) in kept {
            let share = span * (b - a) as f64 / chars as f64;
            let start = if a >= changed_to { moved(a) } else { a };
            out.push(TimedWord {
                from: start as u32,
                to: (start + (b - a)) as u32,
                start: at,
                end: at + share,
                keyword: word.keyword,
            });
            at += share;
        }
    }
    crate::model::tidy_words(new, &out)
}

/// Where in a caption's content its `index`th word is said, in seconds:
/// its timed word's start, or as far in as it is into the text.
fn word_time(item: &Item, title: &Title, span: (u32, u32)) -> f64 {
    if let Some(timed) = title.words.iter().find(|w| w.from == span.0) {
        return timed.start;
    }
    let chars = title.content.chars().count().max(1) as f64;
    seconds(item.offset - Tick::ZERO) + seconds(item.len.dur()) * f64::from(span.0) / chars
}

/// Where the character `at` of a caption is said: the start of the timed
/// word holding it (worked out by character within that word), or as far
/// into the caption as the character is into its text.
fn char_time(item: &Item, title: &Title, at: u32) -> f64 {
    for word in &title.words {
        if word.from == at {
            return word.start;
        }
        if word.from < at && at < word.to {
            let span = f64::from((word.to - word.from).max(1));
            return word.start + (word.end - word.start) * f64::from(at - word.from) / span;
        }
    }
    let chars = title.content.chars().count().max(1) as f64;
    seconds(item.offset - Tick::ZERO) + seconds(item.len.dur()) * f64::from(at) / chars
}

/// Whether two captions joined need a space between them: only where the
/// last character of the first and the first of the second are Latin
/// letters or digits. CJK runs join solid, as Jianying joins them.
fn needs_space(before: &str, after: &str) -> bool {
    match (before.chars().last(), after.chars().next()) {
        (Some(a), Some(b)) => a.is_ascii_alphanumeric() && b.is_ascii_alphanumeric(),
        _ => false,
    }
}

/// A character after which a subtitle reads naturally as broken.
fn is_natural_break(c: char) -> bool {
    c.is_whitespace()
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
                | ','
                | '.'
                | '!'
                | '?'
                | ';'
                | ':'
        )
}

/// Every place `find` is in `text`, as ranges of characters, as a
/// [`CaptionEdit::Replace`] finds them: none for an empty `find`.
pub fn caption_matches(
    text: &str,
    find: &str,
    match_case: bool,
    whole_word: bool,
) -> Vec<(usize, usize)> {
    let fold = |c: char| -> String {
        if match_case {
            c.to_string()
        } else {
            c.to_lowercase().collect()
        }
    };
    let text: Vec<char> = text.chars().collect();
    let find: Vec<String> = find.chars().map(fold).collect();
    let word = |c: Option<&char>| c.is_some_and(|c| c.is_alphanumeric());
    let mut out = Vec::new();
    let mut at = 0;
    while at + find.len() <= text.len() && !find.is_empty() {
        let hit = find
            .iter()
            .enumerate()
            .all(|(k, want)| fold(text[at + k]) == *want);
        let end = at + find.len();
        let alone = !whole_word
            || (!word(at.checked_sub(1).and_then(|b| text.get(b))) && !word(text.get(end)));
        if hit && alone {
            out.push((at, end));
            at = end;
        } else {
            at += 1;
        }
    }
    out
}

impl Ed<'_> {
    /// `editCaptions`.
    pub(crate) fn edit_captions(&mut self, edits: &[CaptionEdit]) -> Result<(), CommandError> {
        let mut count = 0;
        for edit in edits {
            match edit {
                CaptionEdit::SetText { item, text } => self.set_caption_text(*item, text)?,
                CaptionEdit::Split { item, at_word } => self.split_caption(*item, *at_word)?,
                CaptionEdit::SplitAt { item, at_char } => self.split_caption_at(*item, *at_char)?,
                CaptionEdit::Merge { item } => self.merge_caption(*item)?,
                CaptionEdit::Shift { items, by } => self.shift_captions(items, *by)?,
                CaptionEdit::Retime { item, start, len } => {
                    self.retime_caption(*item, *start, *len)?;
                }
                CaptionEdit::SplitLong { item, max_chars } => {
                    count += self.split_long_caption(*item, *max_chars)?;
                }
                CaptionEdit::SetKeyword { item, word, on } => {
                    self.set_keyword(*item, *word, *on)?;
                }
                CaptionEdit::SetKeywordRange { item, from, to, on } => {
                    self.set_keyword_range(*item, *from, *to, *on)?;
                }
                CaptionEdit::Replace {
                    find,
                    with,
                    match_case,
                    whole_word,
                    lane,
                } => {
                    count +=
                        self.replace_in_captions(find, with, *match_case, *whole_word, *lane)?
                }
                CaptionEdit::Delete { items } => {
                    for id in items {
                        caption(self, *id)?;
                    }
                    self.remove_clips(items, false)?;
                }
            }
        }
        self.out.count = Some(count);
        Ok(())
    }

    fn set_caption_text(&mut self, id: ItemId, text: &str) -> Result<(), CommandError> {
        let (_, title) = caption(self, id)?;
        if text.trim().is_empty() {
            return refuse("A caption needs words: delete it instead.");
        }
        let words = words_for(&title, text);
        self.update(id, |item| {
            item.name = first_line(text);
            if let Content::Title(title) = &mut item.content {
                if title.content.chars().count() != text.chars().count() {
                    title.runs.clear();
                }
                title.content = text.to_owned();
                title.words = words;
            }
        })
    }

    fn split_caption(&mut self, id: ItemId, at_word: usize) -> Result<(), CommandError> {
        let (item, title) = caption(self, id)?;
        let spans = word_spans(&title.content);
        let Some((_, cut, _)) = spans.get(at_word).filter(|_| at_word > 0).cloned() else {
            return refuse("A caption is split before one of its words after the first.");
        };
        let said = word_time(&item, &title, (cut, 0));
        self.split_caption_at_seconds(id, cut, said)
    }

    /// A caption cut at character `cut`: the second part starts where
    /// that character is said, falling back on the share of the text when
    /// no timed word puts it inside the caption.
    fn split_caption_at(&mut self, id: ItemId, cut: u32) -> Result<(), CommandError> {
        let (item, title) = caption(self, id)?;
        let chars = title.content.chars().count() as u32;
        if cut == 0 || cut >= chars {
            return refuse("A caption is split inside its words.");
        }
        let dur = seconds(item.len.dur());
        let share = dur * f64::from(cut) / f64::from(chars);
        let said = char_time(&item, &title, cut);
        let said = if said > 0.0 && said < dur {
            said
        } else {
            share
        };
        self.split_caption_at_seconds(id, cut, said)
    }

    fn split_caption_at_seconds(
        &mut self,
        id: ItemId,
        cut: u32,
        said: f64,
    ) -> Result<(), CommandError> {
        let (item, title) = caption(self, id)?;
        let zero = item.start - (item.offset - Tick::ZERO);
        let Some(at) = Tick::from_display_seconds(zero.display_seconds() + said) else {
            return refuse("That word is said past the end of time.");
        };
        let chars: Vec<char> = title.content.chars().collect();
        if cut == 0 || cut as usize >= chars.len() {
            return refuse("A caption is split inside its words.");
        }
        let raw_head: String = chars[..cut as usize].iter().collect();
        let raw_tail: String = chars[cut as usize..].iter().collect();
        let head_text = raw_head.trim_end().to_owned();
        let tail_text = raw_tail.trim_start().to_owned();
        if head_text.is_empty() || tail_text.is_empty() {
            return refuse("A caption is split inside its words.");
        }
        let tail_start = cut + raw_tail.chars().take_while(|c| c.is_whitespace()).count() as u32;
        let head_chars = head_text.chars().count() as u32;
        let mut head_words: Vec<TimedWord> = Vec::new();
        let mut tail_words: Vec<TimedWord> = Vec::new();
        for word in &title.words {
            if word.to <= cut {
                let to = word.to.min(head_chars);
                if word.from < to {
                    head_words.push(TimedWord { to, ..*word });
                }
            } else if word.from >= tail_start {
                tail_words.push(TimedWord {
                    from: word.from - tail_start,
                    to: word.to - tail_start,
                    ..*word
                });
            } else {
                // The cut falls inside the word: its times are shared out
                // by character over the parts left on either side.
                let span = f64::from((word.to - word.from).max(1));
                let time_at = |at: u32| {
                    word.start + (word.end - word.start) * f64::from(at - word.from) / span
                };
                if word.from < cut {
                    let to = cut.min(word.to).min(head_chars);
                    if word.from < to {
                        head_words.push(TimedWord {
                            from: word.from,
                            to,
                            start: word.start,
                            end: time_at(to),
                            keyword: word.keyword,
                        });
                    }
                }
                if word.to > tail_start {
                    tail_words.push(TimedWord {
                        from: 0,
                        to: word.to - tail_start,
                        start: time_at(tail_start.max(word.from)),
                        end: word.end,
                        keyword: word.keyword,
                    });
                }
            }
        }
        let Some(tail) = self.split_one(id, at, TickDur::ZERO)? else {
            return refuse("That word is said outside the caption.");
        };
        let clip = item.heard.map(|heard| heard.clip);
        for (piece, text, words) in [(id, head_text, head_words), (tail, tail_text, tail_words)] {
            self.update(piece, |item| {
                item.name = first_line(&text);
                if let Content::Title(title) = &mut item.content {
                    title.content = text;
                    title.runs.clear();
                    title.words = words;
                }
            })?;
            self.hear_again(piece, clip)?;
        }
        self.out.created = Some(tail.any());
        Ok(())
    }

    /// A caption cut or joined, heard again in `clip` over what it now
    /// spans when it was heard in it: its content time starting where it
    /// starts, its words timed from there.
    fn hear_again(&mut self, id: ItemId, clip: Option<ItemId>) -> Result<(), CommandError> {
        let item = self.item(id)?;
        let heard = clip.and_then(|clip| heard_at(self.d, clip, item.lane, item.start, item.len));
        let shift = seconds(item.offset - Tick::ZERO);
        self.update(id, |item| {
            item.heard = heard;
            if heard.is_some() {
                item.offset = Tick::ZERO;
                if let Content::Title(title) = &mut item.content {
                    for word in &mut title.words {
                        word.start = (word.start - shift).max(0.0);
                        word.end = (word.end - shift).max(word.start);
                    }
                }
            }
        })
    }

    fn merge_caption(&mut self, id: ItemId) -> Result<(), CommandError> {
        let (first, title) = caption(self, id)?;
        let next = self
            .d
            .items
            .index()
            .on_lane(first.lane)
            .find(|(other, start, _)| *other != id && *start >= first.start)
            .map(|(other, _, _)| other);
        let Some(next) = next else {
            return refuse("There is no caption after it to join.");
        };
        let (second, then) = caption(self, next)?;
        let Some(end) = second.end() else {
            return refuse("That caption ends past the end of time.");
        };
        let head = title.content.trim_end();
        let tail = then.content.trim_start();
        let space = needs_space(head, tail);
        let joined = if space {
            format!("{head} {tail}")
        } else {
            format!("{head}{tail}")
        };
        let lead = head.chars().count() as u32 + u32::from(space);
        let trimmed = then.content.chars().count() as u32 - tail.chars().count() as u32;
        // The second's words, timed from the first's content zero.
        let zero = |item: &Item| item.start - (item.offset - Tick::ZERO);
        let gap = seconds(zero(&second) - zero(&first));
        let mut words = title.words.clone();
        words.extend(
            then.words
                .iter()
                .filter(|w| w.from >= trimmed)
                .map(|w| TimedWord {
                    start: w.start + gap,
                    end: w.end + gap,
                    from: w.from - trimmed + lead,
                    to: w.to - trimmed + lead,
                    ..*w
                }),
        );
        let Some(len) = (end - first.start).to_len() else {
            return refuse("Those captions are out of order.");
        };
        let same_clip = match (first.heard, second.heard) {
            (Some(a), Some(b)) if a.clip == b.clip => Some(a.clip),
            _ => None,
        };
        self.take_out(next)?;
        self.update(id, |item| {
            item.len = len;
            item.name = first_line(&joined);
            if let Content::Title(title) = &mut item.content {
                title.content = joined.clone();
                title.runs.clear();
                title.words = crate::model::tidy_words(&joined, &words);
            }
        })?;
        self.hear_again(id, same_clip)
    }

    fn shift_captions(&mut self, items: &[ItemId], by: TickDur) -> Result<(), CommandError> {
        let mut moves = Vec::new();
        for id in items {
            let (item, _) = caption(self, *id)?;
            moves.push((*id, item.lane, (item.start + by).max(Tick::ZERO), item.len));
        }
        for (id, lane, start, len) in &moves {
            if !is_free(self.d, *lane, *start, *len, items) {
                return refuse("That would run a caption into another.");
            }
            for (other, l, s, n) in &moves {
                let apart = *s + *n <= *start || *start + *len <= *s;
                if other != id && l == lane && !apart {
                    return refuse("That would run a caption into another.");
                }
            }
        }
        for (id, _, start, _) in moves {
            self.update(id, |item| item.start = start)?;
        }
        Ok(())
    }

    fn retime_caption(
        &mut self,
        id: ItemId,
        start: Tick,
        len: TickLen,
    ) -> Result<(), CommandError> {
        let (item, _) = caption(self, id)?;
        if start < Tick::ZERO {
            return refuse("A caption cannot start before zero.");
        }
        if len.get() <= 0 {
            return refuse("A caption must last some time.");
        }
        if !is_free(self.d, item.lane, start, len, &[id]) {
            return refuse("That would run a caption into another.");
        }
        self.update(id, |item| {
            item.start = start;
            item.len = len;
        })?;
        Ok(())
    }

    /// Break one caption into balanced lines no longer than `max_chars`.
    /// Returns how many new cues were made.
    fn split_long_caption(&mut self, id: ItemId, max_chars: usize) -> Result<usize, CommandError> {
        let max = max_chars.clamp(2, 96);
        let mut rest = id;
        let mut made = 0;
        loop {
            let (item, title) = caption(self, rest)?;
            let chars: Vec<char> = title.content.chars().collect();
            if chars.len() <= max || item.len.get() < MIN_LEN.get() * 2 {
                break;
            }
            let chunks = chars.len().div_ceil(max);
            let target = chars.len().div_ceil(chunks);
            let hi = target.min(max).min(chars.len() - 1).max(1);
            let floor = (target / 2).max(1).min(hi);
            let cut = (floor..=hi)
                .rev()
                .find(|&i| is_natural_break(chars[i - 1]))
                .unwrap_or(hi);
            let raw_head: String = chars[..cut].iter().collect();
            let raw_tail: String = chars[cut..].iter().collect();
            let head_text = raw_head.trim_end().to_owned();
            let tail_text = raw_tail.trim_start().to_owned();
            if head_text.is_empty() || tail_text.is_empty() {
                break;
            }
            let head_chars = head_text.chars().count();
            let tail_lead = raw_tail.chars().take_while(|c| c.is_whitespace()).count();
            let tail_start = (cut + tail_lead) as u32;
            let head_words: Vec<TimedWord> = title
                .words
                .iter()
                .filter(|w| w.to <= head_chars as u32)
                .copied()
                .collect();
            let tail_words: Vec<TimedWord> = title
                .words
                .iter()
                .filter(|w| w.from >= tail_start)
                .map(|w| TimedWord {
                    from: w.from - tail_start,
                    to: w.to - tail_start,
                    ..*w
                })
                .collect();
            let fraction = cut as f64 / chars.len() as f64;
            let mut ticks = (item.len.get() as f64 * fraction).round() as i64;
            ticks = ticks.clamp(MIN_LEN.get(), item.len.get() - MIN_LEN.get());
            let Some(at) = item.start.checked_add(TickDur::new(ticks)) else {
                break;
            };
            let Some(tail) = self.split_one(rest, at, MIN_LEN.dur())? else {
                break;
            };
            let clip = item.heard.map(|heard| heard.clip);
            for (piece, text, words) in
                [(rest, head_text, head_words), (tail, tail_text, tail_words)]
            {
                self.update(piece, |item| {
                    item.name = first_line(&text);
                    if let Content::Title(title) = &mut item.content {
                        title.content = text;
                        title.runs.clear();
                        title.words = words;
                    }
                })?;
                self.hear_again(piece, clip)?;
            }
            made += 1;
            rest = tail;
        }
        Ok(made)
    }

    fn set_keyword(&mut self, id: ItemId, word: usize, on: bool) -> Result<(), CommandError> {
        let (item, title) = caption(self, id)?;
        let spans = word_spans(&title.content);
        let Some((_, from, to)) = spans.get(word).cloned() else {
            return refuse("The caption has no such word.");
        };
        let mut words = title.words.clone();
        match words.iter_mut().find(|w| w.from == from) {
            Some(timed) => timed.keyword = on,
            None => {
                let start = word_time(&item, &title, (from, to));
                let next = spans
                    .get(word + 1)
                    .map(|(_, f, t)| word_time(&item, &title, (*f, *t)))
                    .unwrap_or(start);
                let at = words
                    .iter()
                    .position(|w| w.from > from)
                    .unwrap_or(words.len());
                words.insert(
                    at,
                    TimedWord {
                        start,
                        end: next.max(start),
                        from,
                        to,
                        keyword: on,
                    },
                );
            }
        }
        // A word given a time between others keeps them in order.
        let words = crate::model::tidy_words(&title.content, &words);
        self.update(id, |item| {
            if let Content::Title(title) = &mut item.content {
                title.words = words;
            }
        })
    }

    /// The characters `from` up to `to` of a caption marked as a keyword,
    /// or not. A timed word that holds any of them is cut into the parts
    /// before the stretch, inside it and after it, their times shared out
    /// by character, so the stretch is a word of its own in the keyword
    /// look; marking a stretch of a word that was a keyword takes the
    /// rest of it out of that look, and unmarking one leaves the rest as
    /// it was. A stretch no timed word holds is given a time as far into
    /// the caption as it is into its text.
    fn set_keyword_range(
        &mut self,
        id: ItemId,
        from: u32,
        to: u32,
        on: bool,
    ) -> Result<(), CommandError> {
        let (item, title) = caption(self, id)?;
        let chars = title.content.chars().count() as u32;
        if from >= to || to > chars {
            return refuse("The caption has no such stretch of words.");
        }
        let mut words: Vec<TimedWord> = Vec::with_capacity(title.words.len() + 2);
        let mut held = false;
        for word in &title.words {
            if word.to <= from || word.from >= to {
                words.push(*word);
                continue;
            }
            held = true;
            let span = f64::from((word.to - word.from).max(1));
            let at =
                |at: u32| word.start + (word.end - word.start) * f64::from(at - word.from) / span;
            let rest = word.keyword && !on;
            let (lo, hi) = (word.from.max(from), word.to.min(to));
            if word.from < lo {
                words.push(TimedWord {
                    from: word.from,
                    to: lo,
                    start: word.start,
                    end: at(lo),
                    keyword: rest,
                });
            }
            words.push(TimedWord {
                from: lo,
                to: hi,
                start: at(lo),
                end: at(hi),
                keyword: on,
            });
            if hi < word.to {
                words.push(TimedWord {
                    from: hi,
                    to: word.to,
                    start: at(hi),
                    end: word.end,
                    keyword: rest,
                });
            }
        }
        if !held {
            let start = word_time(&item, &title, (from, to));
            let len = seconds(item.len.dur()) * f64::from(to - from) / f64::from(chars.max(1));
            words.push(TimedWord {
                from,
                to,
                start,
                end: start + len.max(0.0),
                keyword: on,
            });
        }
        words.sort_by_key(|word| word.from);
        let words = crate::model::tidy_words(&title.content, &words);
        self.update(id, |item| {
            if let Content::Title(title) = &mut item.content {
                title.words = words;
            }
        })
    }

    fn replace_in_captions(
        &mut self,
        find: &str,
        with: &str,
        match_case: bool,
        whole_word: bool,
        lane: Option<LaneId>,
    ) -> Result<usize, CommandError> {
        if find.is_empty() {
            return refuse("There is nothing to find.");
        }
        let lanes: Vec<LaneId> = match lane {
            Some(lane) => vec![lane],
            None => {
                let sequence = self.showing()?;
                let lanes: Vec<LaneId> = self
                    .d
                    .lanes
                    .index()
                    .of(sequence)
                    .map(|(id, _)| id)
                    .collect();
                lanes
                    .into_iter()
                    .filter(|id| self.d.lanes.get(*id).is_some_and(|l| l.captions.is_some()))
                    .collect()
            }
        };
        let mut count = 0;
        for lane in lanes {
            if self.d.lanes.get(lane).is_none_or(|l| l.captions.is_none()) {
                return refuse("That is not a caption lane.");
            }
            let on: Vec<ItemId> = self
                .d
                .items
                .index()
                .on_lane(lane)
                .map(|(id, _, _)| id)
                .collect();
            for id in on {
                let Ok((_, title)) = caption(self, id) else {
                    continue;
                };
                let hits = caption_matches(&title.content, find, match_case, whole_word);
                if hits.is_empty() {
                    continue;
                }
                let chars: Vec<char> = title.content.chars().collect();
                let mut text = String::new();
                let mut after = 0;
                for (from, to) in &hits {
                    text.extend(&chars[after..*from]);
                    text.push_str(with);
                    after = *to;
                }
                text.extend(&chars[after..]);
                if text.trim().is_empty() {
                    continue;
                }
                count += hits.len();
                self.set_caption_text(id, &text)?;
            }
        }
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::{caption_matches, marked_words_for, needs_space};
    use crate::model::TimedWord;

    fn word(from: u32, to: u32, start: f64, keyword: bool) -> TimedWord {
        TimedWord {
            start,
            end: start + 0.5,
            from,
            to,
            keyword,
        }
    }

    /// A mark survives an edit of the words around it: it moves with the
    /// characters it still has, and a change inside it keeps all of it.
    #[test]
    fn a_keyword_keeps_its_mark_when_the_text_around_it_changes() {
        let old = "那个，扬州有各类文博场馆149处。";
        let words = [
            word(0, 3, 0.0, false),
            word(3, 5, 0.5, false),
            word(5, 12, 1.0, false),
            word(12, 16, 1.5, true),
            word(16, 17, 2.0, false),
        ];
        let marked = |new: &str| -> Vec<(u32, u32)> {
            marked_words_for(old, &words, new)
                .iter()
                .filter(|word| word.keyword)
                .map(|word| (word.from, word.to))
                .collect()
        };
        // The filler at the start goes: the mark moves up with its words.
        assert_eq!(marked("扬州有各类文博场馆149处。"), [(9, 13)]);
        // A number in the marked stretch changes: all of it stays marked.
        assert_eq!(marked("那个，扬州有各类文博场馆150处。"), [(12, 16)]);
        // The marked stretch is written over: what is left of it is marked.
        assert_eq!(marked("那个，扬州有各类文博场馆很多处。"), [(14, 15)]);
    }

    #[test]
    fn joined_captions_take_a_space_only_between_latin_words() {
        assert!(needs_space("Hello", "world"));
        assert!(needs_space("part 1", "2nd part"));
        assert!(!needs_space("你好", "世界"));
        assert!(!needs_space("说完了", "接下来"));
        assert!(!needs_space("end", "完"));
    }

    #[test]
    fn find_tells_case_and_whole_words_apart_when_asked() {
        assert_eq!(
            caption_matches("Cat cat concat", "cat", false, false).len(),
            3
        );
        assert_eq!(
            caption_matches("Cat cat concat", "cat", true, false).len(),
            2
        );
        assert_eq!(
            caption_matches("Cat cat concat", "cat", false, true),
            [(0, 3), (4, 7)]
        );
        assert_eq!(caption_matches("aaa", "aa", false, false), [(0, 2)]);
    }
}
