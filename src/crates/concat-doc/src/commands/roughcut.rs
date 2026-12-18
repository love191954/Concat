// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! A transcript-driven rough cut: remove source-time spans from a spoken
//! clip in one transaction, keeping picture, linked sound and captions in
//! step.

use std::collections::{BTreeMap, BTreeSet};

use crate::model::{
    CaptionLook, Content, Item, ItemId, LaneId, LinkKind, Take, TimeMap, TimedWord, Title,
    tidy_words,
};
use crate::time::{Tick, TickDur, TICKS_PER_SECOND};

use super::heard::heard_at;
use super::{CommandError, CutSpan, MIN_LEN, Ed, first_line, refuse};

struct OldWord {
    text: String,
    keyword: bool,
    space_before: bool,
    src_from: Tick,
    src_to: Tick,
}

struct OldCaption {
    lane: LaneId,
    title: Title,
    offset_y: f64,
    words: Vec<OldWord>,
}

struct NewWord {
    text: String,
    keyword: bool,
    space_before: bool,
    start: Tick,
    end: Tick,
    piece: ItemId,
}

fn source_tick(ticks: f64) -> Option<Tick> {
    ticks.is_finite().then(|| Tick::new(ticks.round() as i64))
}

fn timeline_to_source(clip: &Item, map: &TimeMap, timeline: f64) -> Option<f64> {
    let TimeMap::Linear { src_in, speed } = map else {
        return None;
    };
    let content = clip.offset.get() as f64 + (timeline - clip.start.get() as f64);
    Some(src_in.get() as f64 + content * f64::from(speed.num()) / f64::from(speed.den()))
}

fn ws_between(content: &str, from: u32, to: u32) -> bool {
    let chars: Vec<char> = content.chars().collect();
    let from = from as usize;
    let to = (to as usize).min(chars.len());
    from < to && chars[from..to].iter().any(|c| c.is_whitespace())
}

/// Cuts a piece in two with this module's rules: a timeline tick strictly
/// inside, leaving both sides at least [`MIN_LEN`].
fn split_at(ed: &mut Ed<'_>, id: ItemId, at: Tick) -> Result<Option<ItemId>, CommandError> {
    ed.split_one(id, at, MIN_LEN.dur())
}


/// The surviving video pieces of `target` on its lane, in timeline order.
fn target_pieces(ed: &Ed<'_>, known: &[ItemId]) -> Vec<ItemId> {
    let mut ids: Vec<ItemId> = known
        .iter()
        .copied()
        .filter(|id| ed.d.items.get(*id).is_some())
        .collect();
    ids.sort_by_key(|id| ed.d.items.get(*id).map(|item| item.start));
    ids.dedup();
    ids
}

/// Where a source tick plays on the surviving pieces, and in which piece.
fn map_source(ed: &Ed<'_>, pieces: &[ItemId], source: f64) -> Option<(ItemId, Tick)> {
    for id in pieces {
        let item = ed.d.items.get(*id)?;
        let Content::Media(cut) = &item.content else {
            continue;
        };
        let TimeMap::Linear { src_in, speed } = &cut.time else {
            continue;
        };
        let num = f64::from(speed.num());
        let den = f64::from(speed.den());
        if num <= 0.0 || den <= 0.0 {
            continue;
        }
        let low = src_in.get() as f64 + item.offset.get() as f64 * num / den;
        let high = src_in.get() as f64 + (item.offset.get() + item.len.get()) as f64 * num / den;
        let slack = (TICKS_PER_SECOND as f64) / 1_000_000.0;
        if source < low - slack || source > high + slack {
            continue;
        }
        let content = (source - src_in.get() as f64) * den / num;
        let timeline = item.start.get() as f64 + (content - item.offset.get() as f64);
        return Some((*id, Tick::new(timeline.round() as i64)));
    }
    None
}

impl Ed<'_> {
    pub(crate) fn rough_cut(&mut self, target: ItemId, spans: &[CutSpan]) -> Result<(), CommandError> {
        let clip = self.item(target)?;
        let Content::Media(cut) = &clip.content else {
            return refuse("Rough cut needs a clip that plays a file.");
        };
        let TimeMap::Linear { src_in, speed } = &cut.time else {
            return refuse("Rough cut needs a clip at one constant speed.");
        };
        if speed.num() <= 0 || speed.den() <= 0 {
            return refuse("Rough cut needs forward playback.");
        }
        if self.d.media.get(cut.media).is_none() {
            return refuse("The clip's file is missing from the bin.");
        }
        if spans.is_empty() {
            return refuse("There are no cuts to make.");
        }
        let lane = clip.lane;
        let sequence = self.sequence_of(lane)?;
        let start = clip.start.get() as f64;
        let speed_f = f64::from(speed.num()) / f64::from(speed.den());
        let source_low = src_in.get() as f64 + clip.offset.get() as f64 * speed_f;
        let source_high =
            src_in.get() as f64 + (clip.offset.get() + clip.len.get()) as f64 * speed_f;
        let tolerance = (TICKS_PER_SECOND as f64) / 1_000_000.0;

        // Source spans to timeline ticks, clamped to the clip's window and
        // merged where they touch, in ascending order.
        let mut cuts: Vec<(Tick, Tick)> = Vec::new();
        for span in spans {
            if span.from >= span.to {
                continue;
            }
            let low = (span.from.get() as f64).max(source_low);
            let high = (span.to.get() as f64).min(source_high);
            if high - low < tolerance {
                continue;
            }
            let a = start + (low - source_low) / speed_f;
            let b = start + (high - source_low) / speed_f;
            let a = Tick::new(a.round() as i64);
            let b = Tick::new(b.round() as i64);
            if b <= a {
                continue;
            }
            cuts.push((a, b));
        }
        cuts.sort();
        let mut merged: Vec<(Tick, Tick)> = Vec::new();
        for (a, b) in cuts {
            if let Some(last) = merged.last_mut()
                && a <= last.1
            {
                if b > last.1 {
                    last.1 = b;
                }
                continue;
            }
            merged.push((a, b));
        }
        if merged.is_empty() {
            return refuse("There are no cuts to make.");
        }
        let margin = MIN_LEN.get() as i64;
        for (a, b) in &merged {
            if b.get() - a.get() < margin {
                return refuse("A cut is too short to make.");
            }
            if a.get() <= clip.start.get() + margin {
                return refuse("A rough cut must leave some of the clip before it.");
            }
            if b.get() >= (clip.start + clip.len).get() - margin {
                return refuse("A rough cut must leave some of the clip after it.");
            }
        }

        // Gather captions heard in the clip before splitting it. Their words
        // are timed in source time so they can be rebuilt on the surviving
        // pieces.
        let caption_lanes: Vec<LaneId> = self
            .d
            .lanes
            .index()
            .of(sequence)
            .map(|(id, _)| id)
            .filter(|id| self.d.lanes.get(*id).is_some_and(|l| l.captions.is_some()))
            .collect();
        let mut old_caps: Vec<OldCaption> = Vec::new();
        let mut old_cap_ids: BTreeSet<ItemId> = BTreeSet::new();
        for caption_lane in &caption_lanes {
            for (id, _, _) in self.d.items.index().on_lane(*caption_lane) {
                let Some(item) = self.d.items.get(id) else {
                    continue;
                };
                if item.heard.map(|h| h.clip) != Some(target) {
                    continue;
                }
                let Content::Title(title) = &item.content else {
                    continue;
                };
                old_cap_ids.insert(id);
                let zero = item.start.get() - item.offset.get();
                let mut words = Vec::new();
                if title.words.is_empty() {
                    if title.content.trim().is_empty() {
                        continue;
                    }
                    let Some(from) = timeline_to_source(&clip, &cut.time, item.start.get() as f64)
                        .and_then(source_tick)
                    else {
                        continue;
                    };
                    let Some(to) = timeline_to_source(
                        &clip,
                        &cut.time,
                        (item.start + item.len).get() as f64,
                    )
                    .and_then(source_tick)
                    else {
                        continue;
                    };
                    words.push(OldWord {
                        text: title.content.clone(),
                        keyword: false,
                        space_before: false,
                        src_from: from,
                        src_to: to,
                    });
                } else {
                    let chars: Vec<char> = title.content.chars().collect();
                    let mut previous_to = 0u32;
                    for word in &title.words {
                        let (from_c, to_c) = (word.from as usize, word.to as usize);
                        if from_c >= to_c || to_c > chars.len() {
                            continue;
                        }
                        let text: String = chars[from_c..to_c].iter().collect();
                        let timeline_from = zero as f64 + word.start * TICKS_PER_SECOND as f64;
                        let timeline_to = zero as f64 + word.end * TICKS_PER_SECOND as f64;
                        let Some(src_from) = timeline_to_source(&clip, &cut.time, timeline_from)
                            .and_then(source_tick)
                        else {
                            continue;
                        };
                        let Some(src_to) = timeline_to_source(&clip, &cut.time, timeline_to)
                            .and_then(source_tick)
                        else {
                            continue;
                        };
                        words.push(OldWord {
                            text,
                            keyword: word.keyword,
                            space_before: ws_between(&title.content, previous_to, word.from),
                            src_from,
                            src_to,
                        });
                        previous_to = word.to;
                    }
                }
                if !words.is_empty() {
                    old_caps.push(OldCaption {
                        lane: *caption_lane,
                        title: title.clone(),
                        offset_y: item.picture.offset_y.value,
                        words,
                    });
                }
            }
        }
                // Hidden captions of the clip were cut away by an earlier edit; the
        // rebuilt transcript replaces them rather than leaving stale words
        // behind in the clip.
        self.update(target, |item| item.unheard.clear())?;
        for id in &old_cap_ids {
            self.take_out(*id)?;
        }
        let mut looks: BTreeMap<LaneId, CaptionLook> = BTreeMap::new();
        for caption_lane in &caption_lanes {
            let stored = self
                .d
                .lanes
                .get(*caption_lane)
                .and_then(|l| l.captions.clone());
            let look = match stored {
                Some(look) => look,
                None => {
                    let Some(old) = old_caps.iter().find(|c| c.lane == *caption_lane) else {
                        continue;
                    };
                    CaptionLook {
                        title: Title {
                            content: String::new(),
                            runs: Vec::new(),
                            words: Vec::new(),
                            ..old.title.clone()
                        },
                        offset_y: old.offset_y,
                    }
                }
            };
            looks.insert(*caption_lane, look);
        }

        // Gather the detached sound items tied to this clip. They are cut at
        // the same timeline spans and share the hole closing.
        let mut sound_ids: Vec<ItemId> = self
            .d
            .items
            .index()
            .tied_to(target)
            .filter(|id| {
                self.d.items.get(*id).is_some_and(|item| {
                    matches!(&item.link, Some(link) if link.kind == LinkKind::SoundOf && link.to == target)
                })
            })
            .collect();
        sound_ids.sort();
        sound_ids.dedup();
        for sound_id in &sound_ids {
            let sound = self.item(*sound_id)?;
            let Content::Media(sound_cut) = &sound.content else {
                return refuse("The detached sound is not a media clip.");
            };
            if sound.start != clip.start
                || sound.len != clip.len
                || sound.offset != clip.offset
                || sound_cut.time != cut.time
            {
                return refuse("The detached sound does not line up with the clip.");
            }
            if sound_cut.take != Take::Sound {
                return refuse("The linked item is not a sound-only clip.");
            }
        }

        let mut surviving: Vec<ItemId> = vec![target];
        let mut cut_ranges: Vec<(Tick, Tick)> = merged.clone();
        cut_ranges.sort_by(|a, b| b.0.cmp(&a.0));

        for (a, b) in cut_ranges {
            // Split the original head pieces at `a`, then split the middle
            // pieces at `b`. The original ids keep the head; `tail` keeps
            // everything after the cut.
            let Some(video_mid) = split_at(self, target, a)? else {
                return refuse("A cut landed on an edge of its clip.");
            };
            let Some(video_tail) = split_at(self, video_mid, b)? else {
                return refuse("A cut did not leave two pieces of its clip.");
            };
            let mut sound_pairs: Vec<(ItemId, ItemId, ItemId)> = Vec::new();
            for sound_id in &sound_ids {
                let Some(sound_mid) = split_at(self, *sound_id, a)? else {
                    return refuse("A cut landed on an edge of its detached sound.");
                };
                let Some(sound_tail) = split_at(self, sound_mid, b)? else {
                    return refuse("A cut did not leave two pieces of its detached sound.");
                };
                sound_pairs.push((sound_mid, sound_tail, *sound_id));
            }
            for (sound_mid, sound_tail, _) in &sound_pairs {
                self.update(*sound_mid, |item| {
                    item.link = Some(crate::model::Link {
                        to: video_mid,
                        kind: LinkKind::SoundOf,
                    });
                })?;
                self.update(*sound_tail, |item| {
                    item.link = Some(crate::model::Link {
                        to: video_tail,
                        kind: LinkKind::SoundOf,
                    });
                })?;
            }
            let mut removed = vec![video_mid];
            removed.extend(sound_pairs.iter().map(|(mid, _, _)| *mid));
            for id in removed {
                self.take_out(id)?;
            }
            surviving.push(video_tail);

            // Close the hole on every lane of the sequence and move what
            // plays after it left.
            let gone = TickDur::new(b.get().saturating_sub(a.get()));
            let all: Vec<LaneId> = self
                .d
                .lanes
                .index()
                .of(sequence)
                .map(|(id, _)| id)
                .collect();
            for lane_id in all {
                self.ripple(lane_id, b, -gone, false, &[])?;
            }
        }

        let pieces = target_pieces(self, &surviving);
                if pieces.is_empty() {
            return refuse("The rough cut removed the whole clip.");
        }

        // Rebuild the captions from the words whose source survives. Words
        // keep their original order, style and text; a caption that crosses
        // a removed span becomes two captions, each heard in its own piece.
        let mut rebuilt_by_lane: BTreeMap<LaneId, Vec<NewWord>> = BTreeMap::new();
        for old in &old_caps {
            let mut current: Vec<NewWord> = Vec::new();
            let mut current_piece: Option<ItemId> = None;
            for word in &old.words {
                let mid = (word.src_from.get() + word.src_to.get()) as f64 / 2.0;
                let removed = merged
                    .iter()
                    .any(|(a, b)| mid >= a.get() as f64 && mid <= b.get() as f64);
                let mapped = if removed {
                    None
                } else {
                    let from = map_source(self, &pieces, word.src_from.get() as f64);
                    let to = map_source(self, &pieces, word.src_to.get() as f64);
                    match (from, to) {
                        (Some((p1, t1)), Some((p2, t2))) if p1 == p2 => Some((p1, t1, t2)),
                        _ => None,
                    }
                };
                let Some((piece, start_tick, end_tick)) = mapped else {
                    continue;
                };
                if let Some(piece_now) = current_piece
                    && piece_now != piece
                {
                    rebuilt_by_lane.entry(old.lane).or_default().extend(current.drain(..));
                }
                current_piece = Some(piece);
                let start_tick = Tick::new(start_tick.get().min(end_tick.get()));
                let end_tick = Tick::new(start_tick.get().max(end_tick.get()));
                current.push(NewWord {
                    text: word.text.clone(),
                    keyword: word.keyword,
                    space_before: word.space_before,
                    start: start_tick,
                    end: end_tick,
                    piece,
                });
            }
            rebuilt_by_lane.entry(old.lane).or_default().extend(current);
        }

        let mut last_end: BTreeMap<LaneId, Tick> = BTreeMap::new();
        let lane_order: Vec<LaneId> = caption_lanes
            .iter()
            .copied()
            .filter(|lane| rebuilt_by_lane.contains_key(lane))
            .collect();
        for lane_id in lane_order {
            let Some(words) = rebuilt_by_lane.get(&lane_id) else {
                continue;
            };
            let Some(look) = looks.get(&lane_id).cloned() else {
                continue;
            };
            // Group consecutive words in the same surviving piece into a
            // caption laid over the span they are now said.
            let mut index = 0;
            while index < words.len() {
                let piece = words[index].piece;
                let mut end = index + 1;
                while end < words.len() && words[end].piece == piece {
                    end += 1;
                }
                let group = &words[index..end];
                index = end;
                let mut text = String::new();
                let mut count = 0u32;
                let mut times = Vec::with_capacity(group.len());
                let first_start = group[0].start;
                for (n, word) in group.iter().enumerate() {
                    let start = word.start;
                    let end_tick = word.end.max(Tick::new(start.get() + 1));
                    let from = count;
                    if n > 0 && word.space_before {
                        text.push(' ');
                        count += 1;
                    }
                    text.push_str(&word.text);
                    count += word.text.chars().count() as u32;
                    let rel_start =
                        (start.get() - first_start.get()) as f64 / TICKS_PER_SECOND as f64;
                    let rel_end =
                        (end_tick.get() - first_start.get()) as f64 / TICKS_PER_SECOND as f64;
                    times.push(TimedWord {
                        start: rel_start.max(0.0),
                        end: rel_end.max(rel_start.max(0.0)),
                        from,
                        to: count,
                        keyword: word.keyword,
                    });
                }
                text = text.trim().to_owned();
                if text.is_empty() {
                    continue;
                }
                // Rewrite character ranges after trimming leading spaces.
                let trimmed_chars = text.chars().count();
                for word in &mut times {
                    word.to = word.to.min(trimmed_chars as u32);
                    word.from = word.from.min(word.to);
                }
                times.retain(|w| w.from < w.to);
                let times = tidy_words(&text, &times);

                let mut start = first_start;
                if let Some(prev) = last_end.get(&lane_id)
                    && start < *prev
                {
                    start = *prev;
                }
                let last = group
                    .iter()
                    .map(|w| w.end)
                    .max()
                    .unwrap_or(first_start);
                let end_tick = last.max(Tick::new(start.get() + 1));
                let Some(len) = (end_tick - start).to_len() else {
                    continue;
                };
                let title = look.title_for(text.clone(), Vec::new(), times);
                let mut item = Item::new(lane_id, start, len, Content::Title(title));
                item.name = first_line(&text);
                item.picture.offset_y.value = look.offset_y;
                item.heard = heard_at(self.d, piece, lane_id, start, len);
                self.insert_item(item)?;
                last_end.insert(lane_id, end_tick);
            }
        }

        self.out.selection = Some(pieces);
        Ok(())
    }
}