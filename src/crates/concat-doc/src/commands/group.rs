// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! Grouping clips, making a compound clip (a nested sub-timeline), and
//! spreading one lane's clips onto lanes of their own.

use std::collections::{BTreeMap, BTreeSet};

use crate::id::TypedId;
use crate::model::{Content, Item, ItemId, LaneId, Nest, Sequence, SequenceId, TimeMap};
use crate::time::Tick;

use super::place::{Stack, is_free, lanes};
use super::{CommandError, Ed, refuse};

impl Ed<'_> {
    /// The existing items named, each once, in the order given.
    fn existing_items(&self, items: &[ItemId]) -> Vec<ItemId> {
        let mut seen = BTreeSet::new();
        items
            .iter()
            .copied()
            .filter(|id| seen.insert(*id) && self.d.items.contains(*id))
            .collect()
    }

    /// `groupClips`: clips tied into one group, so a press on one takes
    /// the whole group.
    pub(crate) fn group_clips(&mut self, items: &[ItemId]) -> Result<(), CommandError> {
        let ids = self.existing_items(items);
        if ids.len() < 2 {
            return refuse("Select at least two clips to group.");
        }
        let sequences = self.sequences_of(&ids);
        if sequences.len() != 1 {
            return refuse("Clips can only be grouped within one timeline.");
        }
        let token: ItemId = self.mint()?;
        let key = format!("grp-{token}");
        for id in &ids {
            self.update(*id, |item| item.group = Some(key.clone()))?;
        }
        self.out.selection = Some(ids);
        Ok(())
    }

    /// `ungroupClips`: the groups the named clips belong to are let go.
    pub(crate) fn ungroup_clips(&mut self, items: &[ItemId]) -> Result<(), CommandError> {
        let ids = self.existing_items(items);
        if ids.is_empty() {
            return Ok(());
        }
        let groups: BTreeSet<String> = ids
            .iter()
            .filter_map(|id| self.d.items.get(*id).and_then(|item| item.group.clone()))
            .collect();
        if groups.is_empty() {
            return Ok(());
        }
        let all: Vec<ItemId> = self
            .d
            .items
            .iter()
            .filter(|(_, item)| item.group.as_ref().is_some_and(|g| groups.contains(g)))
            .map(|(id, _)| id)
            .collect();
        for id in all {
            self.update(id, |item| item.group = None)?;
        }
        self.out.selection = Some(ids);
        Ok(())
    }

    /// `makeCompound`: the named clips moved into a new nested sequence
    /// (a sub-timeline) and replaced at the same place by one compound
    /// clip playing it. One undo step.
    pub(crate) fn make_compound(
        &mut self,
        items: &[ItemId],
        name: Option<&str>,
        lane: Option<LaneId>,
    ) -> Result<(), CommandError> {
        let ids = self.existing_items(items);
        if ids.is_empty() {
            return refuse("Select at least one clip to make a compound clip.");
        }
        let sequences = self.sequences_of(&ids);
        if sequences.len() != 1 {
            return refuse("A compound clip can only be made from clips of one timeline.");
        }
        let seq = *sequences.iter().next().expect("checked one sequence");
        let parent = self
            .d
            .sequences
            .get(seq)
            .ok_or(CommandError::Gone {
                what: "sequence",
                id: seq.any(),
            })?
            .clone();

        let mut span_start: Option<Tick> = None;
        let mut span_end: Option<Tick> = None;
        let mut lanes_involved: Vec<LaneId> = Vec::new();
        for id in &ids {
            let item = self.item(*id)?;
            span_start = Some(span_start.map_or(item.start, |at| at.min(item.start)));
            let end = item.start + item.len;
            span_end = Some(span_end.map_or(end, |at| at.max(end)));
            if !lanes_involved.contains(&item.lane) {
                lanes_involved.push(item.lane);
            }
        }
        let span_start = span_start.expect("checked non-empty");
        let span_end = span_end.expect("checked non-empty");
        let Some(span_len) = (span_end - span_start).to_len() else {
            return refuse("The selected clips have no length.");
        };

        let name = match name.map(str::trim).filter(|name| !name.is_empty()) {
            Some(name) => name.to_owned(),
            None => {
                let highest = self
                    .d
                    .sequences
                    .iter()
                    .filter_map(|(_, s)| {
                        s.name.strip_prefix("复合片段 ")?.trim().parse::<u64>().ok()
                    })
                    .max()
                    .unwrap_or(0);
                format!("复合片段 {}", highest.saturating_add(1))
            }
        };

        let child_id: SequenceId = self.mint()?;
        let mut child = Sequence::new(name.clone(), parent.frame.clone());
        child.linkage = false;
        self.d.sequences.insert(child_id, child)?;

        // One lane in the sub-timeline for each parent lane that holds a
        // selected clip, keeping their bottom-to-top order and flags.
        let mut lane_map: BTreeMap<LaneId, LaneId> = BTreeMap::new();
        let mut copies: Vec<(ItemId, ItemId)> = Vec::new();
        let mut group_map: BTreeMap<String, String> = BTreeMap::new();
        for old_lane in lanes(self.d, seq) {
            let on_lane: Vec<ItemId> = self
                .d
                .items
                .index()
                .on_lane(old_lane)
                .filter(|(id, _, _)| ids.contains(id))
                .map(|(id, _, _)| id)
                .collect();
            if on_lane.is_empty() {
                continue;
            }
            let new_lane = self.new_lane(child_id, Stack::Top)?;
            if let Some(source_lane) = self.d.lanes.get(old_lane) {
                let visible = source_lane.visible;
                let muted = source_lane.muted;
                let captions = source_lane.captions.clone();
                self.d.lanes.update(new_lane, |lane| {
                    lane.visible = visible;
                    lane.muted = muted;
                    lane.captions = captions;
                })?;
            }
            lane_map.insert(old_lane, new_lane);
        }

        for id in &ids {
            let item = self.item(*id)?;
            let new_lane = *lane_map.get(&item.lane).ok_or_else(|| {
                CommandError::Refused("No sub-timeline lane for the selection.".to_owned())
            })?;
            let mut copy = self.copy_of(&item)?;
            copy.lane = new_lane;
            copy.start = Tick::ZERO + (item.start - span_start);
            copy.cut_in = item.cut_in.clone();
            if let Some(group) = &item.group {
                let token: ItemId = self.mint()?;
                let fresh = group_map
                    .entry(group.clone())
                    .or_insert_with(|| format!("grp-{token}"))
                    .clone();
                copy.group = Some(fresh);
            }
            copies.push((*id, self.insert_item(copy)?));
        }

        // Ties between selected clips stay tied inside the sub-timeline;
        // ties reaching outside it are let go.
        let id_map: BTreeMap<ItemId, ItemId> = copies.iter().copied().collect();
        for (old_id, new_id) in &copies {
            let link = self.d.items.get(*old_id).and_then(|item| item.link.clone());
            if let Some(mut link) = link {
                if let Some(target) = id_map.get(&link.to) {
                    link.to = *target;
                    self.d
                        .items
                        .update(*new_id, |item| item.link = Some(link))?;
                }
            }
        }

        // Take the originals out of the parent timeline.
        self.remove_clips(&ids, false)?;

        let target = match lane {
            Some(lane) => {
                if self.sequence_of(lane)? != seq {
                    return refuse("The target lane belongs to another timeline.");
                }
                if !is_free(self.d, lane, span_start, span_len, &[]) {
                    return refuse("The target lane is already occupied there.");
                }
                lane
            }
            None => {
                let mut found = None;
                for old_lane in lanes(self.d, seq) {
                    if lanes_involved.contains(&old_lane)
                        && is_free(self.d, old_lane, span_start, span_len, &[])
                    {
                        found = Some(old_lane);
                        break;
                    }
                }
                match found {
                    Some(lane) => lane,
                    None => self.new_lane(seq, Stack::Top)?,
                }
            }
        };

        let compound = Item::new(
            target,
            span_start,
            span_len,
            Content::Nest(Nest {
                sequence: child_id,
                time: TimeMap::default(),
            }),
        );
        let mut compound = compound;
        compound.name = name;
        let compound_id = self.insert_item(compound)?;
        if !self.d.view.tabs.contains(&child_id) {
            self.d.view.tabs.push(child_id);
        }
        self.out.created = Some(compound_id.any());
        self.out.selection = Some(vec![compound_id]);
        Ok(())
    }

    /// `expandTrack`: every clip on one lane after the first given a lane
    /// of its own directly above it, keeping its place in time. Answers
    /// with the first new lane, if any.
    pub(crate) fn expand_track(&mut self, lane: LaneId) -> Result<(), CommandError> {
        let sequence = self.sequence_of(lane)?;
        let mut on: Vec<(ItemId, Tick)> = self
            .d
            .items
            .index()
            .on_lane(lane)
            .map(|(id, start, _)| (id, start))
            .collect();
        on.sort_by_key(|(id, start)| (*start, *id));
        if on.len() < 2 {
            return Ok(());
        }
        let mut above = lane;
        let mut first_new = None;
        for (id, _) in on.into_iter().skip(1) {
            let new_lane = self.new_lane(sequence, Stack::Above(above))?;
            if first_new.is_none() {
                first_new = Some(new_lane);
            }
            self.update(id, |item| item.lane = new_lane)?;
            above = new_lane;
        }
        if let Some(first) = first_new {
            self.out.created = Some(first.any());
        }
        Ok(())
    }
}
