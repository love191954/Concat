// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! Copying a timeline out of one project document into another as a
//! standalone timeline.
//!
//! Nothing links the copy back to the source: every sequence, lane, item,
//! media entry, effect, mask, marker and transition gets an id of its own
//! in the destination, so editing the imported timeline (or relinking one
//! of its files) never changes the source draft or any timeline already in
//! the destination. Media entries are copied by what they point at, never
//! matched by file name: two files called `clip.mp4` in different folders
//! stay two separate entries, and a missing file keeps its path so the
//! ordinary relink flow can find it later.
//!
//! Nested timelines are deliberately not copied yet. The model keeps and
//! validates them, but export does not draw a `Content::Nest` item and a
//! source with one is refused rather than imported half-working. A source
//! that nests itself cannot even be opened: the document checks refuse a
//! cycle when it is read.

use std::collections::{BTreeMap, BTreeSet};

use crate::document::Document;
use crate::id::TypedId;
use crate::model::{
    Background, Content, Font, Item, ItemId, Lane, LaneId, Media, MediaId, Model, Sequence,
    SequenceId,
};

use super::{CommandError, Ed, refuse};

/// A timeline lifted out of a source document, ready for
/// [`Command::ImportTimeline`](super::Command::ImportTimeline).
///
/// The ids inside are the source document's; [`Ed::import_timeline`] mints
/// a fresh id for everything and rewrites every reference, so the same
/// capture can be imported more than once without sharing anything.
#[derive(Clone, PartialEq, Debug)]
pub struct TimelineImport {
    /// The name the imported timeline takes.
    pub name: String,
    /// The source sequence's frame, background, linkage, markers and
    /// unknown fields; its name is replaced by [`Self::name`].
    pub sequence: Sequence,
    /// Every lane of the source timeline, empty ones included.
    pub lanes: Vec<(LaneId, Lane)>,
    /// Every item on those lanes, hidden captions included through their
    /// holder.
    pub items: Vec<(ItemId, Item)>,
    /// Every bin entry the timeline names: cuts, enhanced copies, still
    /// backgrounds and any file hidden captions name.
    pub media: Vec<(MediaId, Media)>,
    /// The source project's added fonts, so titles in the copy keep them.
    pub fonts: Vec<Font>,
}

/// Takes the timeline `sequence` out of `document` as a [`TimelineImport`].
///
/// Refuses a missing sequence, a timeline that places another timeline,
/// and a reference to a bin entry or lane the source document does not
/// hold. A valid source document has all of these, so a refusal means the
/// document is malformed rather than merely using a feature the import
/// does not support.
pub fn capture_timeline(
    document: &Document<Model>,
    sequence: SequenceId,
    name: Option<String>,
) -> Result<TimelineImport, String> {
    let source = document
        .sequences
        .get(sequence)
        .ok_or_else(|| format!("The draft has no timeline {sequence}."))?;
    let lanes: Vec<(LaneId, Lane)> = document
        .lanes
        .iter()
        .filter(|(_, lane)| lane.sequence == sequence)
        .map(|(id, lane)| (id, (**lane).clone()))
        .collect();
    if lanes.is_empty() {
        return Err("The timeline to import has no lanes.".to_owned());
    }
    let lane_set: BTreeSet<LaneId> = lanes.iter().map(|(id, _)| *id).collect();
    let items: Vec<(ItemId, Item)> = document
        .items
        .iter()
        .filter(|(_, item)| lane_set.contains(&item.lane))
        .map(|(id, item)| (id, (**item).clone()))
        .collect();
    if items
        .iter()
        .any(|(_, item)| matches!(item.content, Content::Nest(_)))
    {
        return Err(
            "That timeline places another timeline inside it; nested timelines cannot be imported yet. Flatten it first."
                .to_owned(),
        );
    }

    let mut wanted: BTreeSet<MediaId> = BTreeSet::new();
    wanted.extend(source.background.media());
    for (_, item) in &items {
        wanted.extend(item.media());
        for hidden in &item.unheard {
            wanted.extend(hidden.media());
        }
    }
    let mut media = Vec::with_capacity(wanted.len());
    for id in wanted {
        let file = document.media.get(id).ok_or_else(|| {
            format!("The timeline to import names file {id}, which is not in its bin.")
        })?;
        media.push((id, (**file).clone()));
    }

    let name = name
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| source.name.clone());

    Ok(TimelineImport {
        name,
        sequence: (**source).clone(),
        lanes,
        items,
        media,
        fonts: document.fonts.clone(),
    })
}

fn map_media(media: &BTreeMap<MediaId, MediaId>, old: MediaId) -> Result<MediaId, CommandError> {
    media.get(&old).copied().ok_or_else(|| {
        CommandError::Refused(format!(
            "The timeline to import names file {old}, which was not copied with it."
        ))
    })
}

fn map_background(
    background: Background,
    media: &BTreeMap<MediaId, MediaId>,
) -> Result<Background, CommandError> {
    Ok(match background {
        Background::Image(old) => Background::Image(map_media(media, old)?),
        other => other,
    })
}

fn map_item(
    item: &mut Item,
    media: &BTreeMap<MediaId, MediaId>,
    items: &BTreeMap<ItemId, ItemId>,
) -> Result<(), CommandError> {
    match &mut item.content {
        Content::Media(cut) => {
            cut.media = map_media(media, cut.media)?;
            if let Some(enhanced) = &mut cut.enhanced {
                enhanced.copy = map_media(media, enhanced.copy)?;
            }
        }
        Content::Nest(_) => {
            return refuse("Nested timelines cannot be imported yet; flatten the draft first.");
        }
        _ => {}
    }
    if let Some(background) = item.picture.background.take() {
        item.picture.background = Some(map_background(background, media)?);
    }
    if let Some(link) = &mut item.link {
        link.to = *items.get(&link.to).ok_or_else(|| {
            CommandError::Refused(
                "The timeline to import ties a clip to one outside the timeline.".to_owned(),
            )
        })?;
    }
    if let Some(heard) = &mut item.heard {
        heard.clip = *items.get(&heard.clip).ok_or_else(|| {
            CommandError::Refused(
                "The timeline to import ties a caption to a clip outside the timeline.".to_owned(),
            )
        })?;
    }
    Ok(())
}

impl Ed<'_> {
    /// `importTimeline`: a captured timeline as a new, independent timeline
    /// in this document, shown in a tab of its own.
    pub(crate) fn import_timeline(&mut self, import: &TimelineImport) -> Result<(), CommandError> {
        let name = import.name.trim();
        if name.is_empty() {
            return refuse("An imported timeline needs a name.");
        }
        if import
            .items
            .iter()
            .any(|(_, item)| matches!(item.content, Content::Nest(_)))
        {
            return refuse("Nested timelines cannot be imported yet; flatten the draft first.");
        }
        let lane_set: BTreeSet<LaneId> = import.lanes.iter().map(|(id, _)| *id).collect();
        if let Some((_, item)) = import
            .items
            .iter()
            .find(|(_, item)| !lane_set.contains(&item.lane))
        {
            return refuse(&format!(
                "The timeline to import has a clip on lane {}, which is not part of the timeline.",
                item.lane
            ));
        }

        // Files first: each source entry gets a destination id of its own,
        // whether or not the destination already has a file at that path.
        // Matching by path for reuse would tie relinking one timeline to
        // the other, and matching by name would tie two different files
        // that happen to share a name.
        let mut media_map: BTreeMap<MediaId, MediaId> = BTreeMap::new();
        for (old, file) in &import.media {
            let id: MediaId = self.mint()?;
            let mut copy = file.clone();
            copy.residual.derived = None;
            self.d.media.insert(id, copy)?;
            media_map.insert(*old, id);
        }

        let sequence_id: SequenceId = self.mint()?;
        let mut sequence = import.sequence.clone();
        sequence.name = name.to_owned();
        sequence.background = map_background(sequence.background.clone(), &media_map)?;
        sequence.residual.derived = None;
        let mut markers = Vec::with_capacity(sequence.markers.len());
        for entry in sequence.markers.drain(..) {
            match entry {
                crate::model::Entry::Known(mut marker) => {
                    marker.id = self.mint()?;
                    marker.residual.derived = None;
                    markers.push(crate::model::Entry::Known(marker));
                }
                crate::model::Entry::Unread(raw) => {
                    markers.push(crate::model::Entry::Unread(raw));
                }
            }
        }
        sequence.markers = markers;
        self.d.sequences.insert(sequence_id, sequence)?;

        let mut lane_map: BTreeMap<LaneId, LaneId> = BTreeMap::new();
        for (old, lane) in &import.lanes {
            let id: LaneId = self.mint()?;
            let mut copy = lane.clone();
            copy.sequence = sequence_id;
            copy.residual.derived = None;
            self.d.lanes.insert(id, copy)?;
            lane_map.insert(*old, id);
        }

        // Mints every clip id before the copies are tied to each other, so
        // a link or heard caption can name a clip that comes later in the
        // table.
        let mut item_map: BTreeMap<ItemId, ItemId> = BTreeMap::new();
        for (old, _) in &import.items {
            let id: ItemId = self.mint()?;
            item_map.insert(*old, id);
        }

        let mut copies: Vec<(ItemId, Item)> = Vec::with_capacity(import.items.len());
        for (old, item) in &import.items {
            let id = *item_map
                .get(old)
                .expect("every source item was given an id above");
            let lane = *lane_map.get(&item.lane).ok_or_else(|| {
                CommandError::Refused(
                    "The timeline to import names a lane outside the timeline.".to_owned(),
                )
            })?;
            let mut copy = self.copy_of(item)?;
            copy.lane = lane;
            copy.heard = item.heard;
            map_item(&mut copy, &media_map, &item_map)?;

            // Hidden captions live inside their clip (`unheard`), not as
            // items of their own on a lane. Copy and retie each one to the
            // new clip and lane, then keep it hidden under the copy where
            // it was. Inserting it as a standalone item would turn a
            // hidden caption into a visible caption that can collide with
            // the clips on its lane.
            let mut hidden_copies = Vec::with_capacity(item.unheard.len());
            for hidden in &item.unheard {
                let lane = *lane_map.get(&hidden.lane).ok_or_else(|| {
                    CommandError::Refused(
                        "The timeline to import keeps a hidden caption on a lane outside it."
                            .to_owned(),
                    )
                })?;
                let mut hidden_copy = self.copy_of(hidden)?;
                hidden_copy.lane = lane;
                hidden_copy.heard = hidden.heard;
                map_item(&mut hidden_copy, &media_map, &item_map)?;
                hidden_copies.push(hidden_copy);
            }
            copy.unheard = hidden_copies;
            copies.push((id, copy));
        }
        for (id, item) in copies {
            self.d.items.insert(id, item)?;
        }

        for font in &import.fonts {
            let family_taken = self.d.fonts.iter().any(|held| held.family == font.family);
            let path_taken = self.d.fonts.iter().any(|held| held.path == font.path);
            if !family_taken && !path_taken {
                self.d.fonts.push(font.clone());
            }
        }

        self.d.view.showing = Some(sequence_id);
        if !self.d.view.tabs.contains(&sequence_id) {
            self.d.view.tabs.push(sequence_id);
        }
        self.out.created = Some(sequence_id.any());
        Ok(())
    }
}
