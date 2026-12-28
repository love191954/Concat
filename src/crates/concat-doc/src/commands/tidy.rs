// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! Tidying a timeline: packing audio-only lanes and reclaiming empty lanes.

use crate::model::LaneId;
use crate::time::{Tick, TickLen};

use super::place::lanes;
use super::{CommandError, Ed};

impl Ed<'_> {
    /// `tidyTracks`: pack audio-only lanes with the same visibility and mute
    /// state into as few lanes as the clips' overlaps need, then remove
    /// empty lanes that carry no caption look. A timeline keeps one lane;
    /// an audio-only timeline keeps one empty main lane for pictures.
    pub(crate) fn tidy_tracks(
        &mut self,
        merge_audio: bool,
        remove_empty: bool,
    ) -> Result<(), CommandError> {
        let sequence = self.showing()?;
        if merge_audio {
            for state in [(true, true), (true, false), (false, true), (false, false)] {
                let group: Vec<LaneId> = lanes(self.d, sequence)
                    .into_iter()
                    .filter(|lane| {
                        self.audio_only_lane(*lane)
                            && self.d.lanes.get(*lane).is_some_and(|lane| {
                                lane.captions.is_none()
                                    && lane.visible == state.0
                                    && lane.muted == state.1
                            })
                    })
                    .collect();
                if group.len() < 2 {
                    continue;
                }
                let mut clips: Vec<(crate::model::ItemId, Tick, TickLen)> = Vec::new();
                for lane in &group {
                    for (id, start, end) in self.d.items.index().on_lane(*lane) {
                        if let Some(item) = self.d.items.get(id) {
                            clips.push((id, start, item.len));
                            let _ = end;
                        }
                    }
                }
                clips.sort_by_key(|(id, start, _)| (*start, *id));
                let mut last_ends: Vec<Tick> = Vec::new();
                let mut assigned: Vec<usize> = Vec::with_capacity(clips.len());
                for (_, start, len) in &clips {
                    let end = *start + *len;
                    if let Some(bin) = last_ends.iter().position(|last| *last <= *start) {
                        last_ends[bin] = end;
                        assigned.push(bin);
                    } else {
                        last_ends.push(end);
                        assigned.push(last_ends.len() - 1);
                    }
                }
                if last_ends.len() > group.len() {
                    continue;
                }
                let kept = &group[..last_ends.len()];
                for ((id, _, _), bin) in clips.iter().zip(&assigned) {
                    let target = kept[*bin];
                    if self
                        .d
                        .items
                        .get(*id)
                        .is_some_and(|item| item.lane != target)
                    {
                        self.update(*id, |item| item.lane = target)?;
                    }
                }
            }
        }
        if remove_empty {
            let all = lanes(self.d, sequence);
            let mut empty: Vec<LaneId> = all
                .iter()
                .copied()
                .filter(|lane| {
                    self.lane_empty(*lane)
                        && self
                            .d
                            .lanes
                            .get(*lane)
                            .is_some_and(|lane| lane.captions.is_none())
                })
                .collect();
            // If nothing but sound would remain, keep the topmost empty lane
            // as the picture/main lane. An all-empty timeline keeps one lane.
            let has_picture = all
                .iter()
                .any(|lane| !empty.contains(lane) && self.lane_has_picture(*lane));
            if !has_picture && !empty.is_empty() {
                empty.pop();
            }
            for lane in empty {
                if lanes(self.d, sequence).len() > 1 {
                    self.remove_lane(lane)?;
                }
            }
        }
        Ok(())
    }
}
