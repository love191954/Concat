// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! Importing a timeline from a saved draft: independent ids, same-named
//! files stay apart, missing paths survive for relinking, hidden captions
//! stay hidden, nesting is refused, and nothing writes to the source.

use concat_doc::commands::{Applied, Command, Cue, Edge, TimelineImport, capture_timeline, made};
use concat_doc::model::{
    CaptionLook, Content, Item, ItemId, LaneId, Media, MediaId, MediaKind, Model, SequenceId,
    TimedWord,
};
use concat_doc::{Document, TICKS_PER_SECOND, Tick, TickDur, TickLen, TypedId};

fn secs(s: f64) -> Tick {
    Tick::new((s * TICKS_PER_SECOND as f64).round() as i64)
}

fn dur(s: f64) -> TickDur {
    TickDur::new((s * TICKS_PER_SECOND as f64).round() as i64)
}

fn len(s: f64) -> TickLen {
    TickLen::new((s * TICKS_PER_SECOND as f64).round() as i64).unwrap()
}

fn created<I: TypedId>(applied: &Applied) -> I {
    applied.created.unwrap().typed().unwrap()
}

fn video(path: &str, name: &str, seconds: f64) -> Media {
    Media {
        path: path.into(),
        name: name.into(),
        kind: MediaKind::Video,
        length: Some(len(seconds)),
        has_sound: true,
        ..Media::default()
    }
}

fn with(doc: &Document<Model>, command: Command) -> (Document<Model>, Applied) {
    made(doc, &command).unwrap_or_else(|error| panic!("refused {command:?}: {error}"))
}

fn lanes_of(doc: &Document<Model>, sequence: SequenceId) -> Vec<LaneId> {
    doc.lanes.index().of(sequence).map(|(id, _)| id).collect()
}

fn item_count(doc: &Document<Model>) -> usize {
    doc.items.iter().count()
}

#[test]
fn an_import_gets_fresh_ids_and_keeps_same_named_files_apart() {
    let doc = Document::<Model>::new();
    let (doc, applied) = with(&doc, Command::AddTimeline);
    let sequence = created::<SequenceId>(&applied);
    let (doc, applied) = with(
        &doc,
        Command::AddMedia {
            media: video("C:\\media\\a\\clip.mp4", "clip.mp4", 2.0),
        },
    );
    let first = created::<MediaId>(&applied);
    let (doc, applied) = with(
        &doc,
        Command::AddMedia {
            media: video("C:\\media\\b\\clip.mp4", "clip.mp4", 2.0),
        },
    );
    let second = created::<MediaId>(&applied);
    let lane = lanes_of(&doc, sequence)[0];
    let (doc, applied) = with(
        &doc,
        Command::AddClip {
            media: first,
            lane,
            start: secs(0.0),
            ripple: false,
        },
    );
    let source_clip_a = created::<ItemId>(&applied);
    let (doc, applied) = with(
        &doc,
        Command::AddClip {
            media: second,
            lane,
            start: secs(2.0),
            ripple: false,
        },
    );
    let source_clip_b = created::<ItemId>(&applied);
    let source_before = concat_doc::file::write(&doc);

    // The destination already has a file with the same name in another
    // folder. Importing must neither merge with it nor merge the source's
    // two same-named entries with each other.
    let dest = Document::<Model>::new();
    let (dest, applied) = with(&dest, Command::AddTimeline);
    let dest_sequence = created::<SequenceId>(&applied);
    let (dest, applied) = with(
        &dest,
        Command::AddMedia {
            media: video("D:\\already\\clip.mp4", "clip.mp4", 2.0),
        },
    );
    let existing = created::<MediaId>(&applied);

    let import = capture_timeline(&doc, sequence, Some("Reused cut".into())).expect("captures");
    let (dest, applied) = with(
        &dest,
        Command::ImportTimeline {
            timeline: Box::new(import.clone()),
        },
    );
    let imported_sequence = created::<SequenceId>(&applied);
    assert_ne!(imported_sequence, dest_sequence);
    assert_eq!(
        dest.media.len(),
        3,
        "one existing and two independent imports"
    );
    assert_eq!(dest.view.tabs, vec![dest_sequence, imported_sequence]);
    assert_eq!(dest.view.showing, Some(imported_sequence));
    assert_eq!(
        dest.sequences.get(imported_sequence).unwrap().name,
        "Reused cut"
    );

    let imported_media: Vec<(MediaId, &std::sync::Arc<Media>)> = dest
        .media
        .iter()
        .filter(|(id, _)| *id != existing)
        .collect();
    assert_eq!(imported_media.len(), 2);
    assert_ne!(imported_media[0].0, imported_media[1].0);
    assert_eq!(
        dest.media.get(existing).unwrap().path,
        "D:\\already\\clip.mp4"
    );
    let paths: Vec<&str> = imported_media
        .iter()
        .map(|(_, m)| m.path.as_str())
        .collect();
    assert!(paths.contains(&"C:\\media\\a\\clip.mp4"), "{paths:?}");
    assert!(paths.contains(&"C:\\media\\b\\clip.mp4"), "{paths:?}");

    let imported_lane = lanes_of(&dest, imported_sequence)[0];
    let imported_items: Vec<ItemId> = dest
        .items
        .index()
        .on_lane(imported_lane)
        .map(|(id, _, _)| id)
        .collect();
    assert_eq!(imported_items.len(), 2);
    let first_ids: Vec<MediaId> = imported_media.iter().map(|(id, _)| *id).collect();
    let dest_count = item_count(&dest);

    // Importing the same capture again mints another pair of ids and still
    // keeps the two files apart.
    let (again, applied) = with(
        &dest,
        Command::ImportTimeline {
            timeline: Box::new(import),
        },
    );
    let third_sequence = created::<SequenceId>(&applied);
    assert_ne!(third_sequence, imported_sequence);
    assert_eq!(again.media.len(), 5);
    let second_import_ids: Vec<MediaId> = again
        .media
        .iter()
        .map(|(id, _)| id)
        .filter(|id| !first_ids.contains(id) && *id != existing)
        .collect();
    assert_eq!(
        second_import_ids.len(),
        2,
        "a second import gets fresh file ids"
    );
    let third_lane = lanes_of(&again, third_sequence)[0];
    let second_items: Vec<ItemId> = again
        .items
        .index()
        .on_lane(third_lane)
        .map(|(id, _, _)| id)
        .collect();
    assert_eq!(second_items.len(), 2);
    assert!(
        second_items.iter().all(|id| !imported_items.contains(id)),
        "a second import gets fresh clip ids"
    );
    let _ = (source_clip_a, source_clip_b, first, second);
    assert_eq!(
        again
            .media
            .values()
            .filter(|m| m.path == "C:\\media\\a\\clip.mp4")
            .count(),
        2
    );
    assert_eq!(
        again
            .media
            .values()
            .filter(|m| m.path == "C:\\media\\b\\clip.mp4")
            .count(),
        2
    );
    assert_eq!(item_count(&again), dest_count + 2);

    // Relinking one imported file changes neither the source draft nor any
    // other copied entry or the destination's pre-existing same-named file.
    let one = imported_media[0].0;
    let other = imported_media[1].0;
    let other_path = imported_media[1].1.path.clone();
    let (relinked, _) = with(
        &dest,
        Command::UpdateMediaPath {
            media: one,
            path: "E:\\found\\clip.mp4".into(),
        },
    );
    assert_eq!(relinked.media.get(one).unwrap().path, "E:\\found\\clip.mp4");
    assert_eq!(relinked.media.get(other).unwrap().path, other_path);
    assert!(relinked.media.get(other).unwrap().path != "E:\\found\\clip.mp4");
    assert_eq!(
        relinked.media.get(existing).unwrap().path,
        "D:\\already\\clip.mp4"
    );
    assert_eq!(doc.media.get(first).unwrap().path, "C:\\media\\a\\clip.mp4");
    assert_eq!(
        doc.media.get(second).unwrap().path,
        "C:\\media\\b\\clip.mp4"
    );
    assert_eq!(
        concat_doc::file::write(&doc),
        source_before,
        "the source is untouched"
    );
}

#[test]
fn a_missing_file_keeps_its_path_and_can_be_relinked_after_importing() {
    let source = Document::<Model>::new();
    let (source, applied) = with(&source, Command::AddTimeline);
    let sequence = created::<SequenceId>(&applied);
    let (source, applied) = with(
        &source,
        Command::AddMedia {
            media: video("Z:\\offline\\gone.mp4", "gone.mp4", 2.0),
        },
    );
    let media = created::<MediaId>(&applied);
    let lane = lanes_of(&source, sequence)[0];
    let (source, _) = with(
        &source,
        Command::AddClip {
            media,
            lane,
            start: Tick::ZERO,
            ripple: false,
        },
    );
    let import = capture_timeline(&source, sequence, None).expect("captures");
    assert_eq!(import.media.len(), 1);
    assert_eq!(import.media[0].1.path, "Z:\\offline\\gone.mp4");

    let dest = Document::<Model>::new();
    let (dest, _) = with(&dest, Command::AddTimeline);
    let (dest, applied) = with(
        &dest,
        Command::ImportTimeline {
            timeline: Box::new(import),
        },
    );
    let imported_sequence = created::<SequenceId>(&applied);
    let source_before = concat_doc::file::write(&source);
    let (copy_id, copy) = dest.media.iter().next().expect("one imported file");
    assert_eq!(
        copy.path, "Z:\\offline\\gone.mp4",
        "missing path stays for relinking"
    );
    let (dest, _) = with(
        &dest,
        Command::UpdateMediaPath {
            media: copy_id,
            path: "E:\\back\\gone.mp4".into(),
        },
    );
    assert_eq!(dest.media.get(copy_id).unwrap().path, "E:\\back\\gone.mp4");
    assert_eq!(
        source.media.get(media).unwrap().path,
        "Z:\\offline\\gone.mp4"
    );
    assert_eq!(concat_doc::file::write(&source), source_before);
    assert_eq!(item_count(&dest), 1);
    assert!(dest.view.tabs.contains(&imported_sequence));
}

#[test]
fn hidden_captions_stay_hidden_under_the_imported_clip() {
    let source = Document::<Model>::new();
    let (source, applied) = with(&source, Command::AddTimeline);
    let sequence = created::<SequenceId>(&applied);
    let (source, applied) = with(
        &source,
        Command::AddMedia {
            media: video("C:\\media\\talk.mp4", "talk.mp4", 10.0),
        },
    );
    let media = created::<MediaId>(&applied);
    let (source, applied) = with(
        &source,
        Command::AddClipAtFirstFree {
            media,
            start: secs(2.0),
        },
    );
    let clip = created::<ItemId>(&applied);
    let cue = |start: f64, end: f64, words: &str| Cue {
        start: secs(start),
        len: len(end - start),
        words: words.into(),
        times: vec![TimedWord {
            start: 0.0,
            end: end - start,
            from: 0,
            to: words.chars().count() as u32,
            keyword: false,
        }],
        heard: Some(clip),
    };
    let (source, _) = with(
        &source,
        Command::PlaceCaptions {
            cues: vec![cue(2.0, 3.0, "one"), cue(3.0, 4.0, "two")],
            look: CaptionLook::default(),
            lane: None,
        },
    );
    let (source, _) = with(
        &source,
        Command::TrimClip {
            item: clip,
            edge: Edge::Head,
            delta: dur(1.5),
            ripple: false,
        },
    );
    let held: usize = source
        .items
        .iter()
        .map(|(_, item)| item.unheard.len())
        .sum();
    assert_eq!(
        held, 1,
        "the cut-away caption is kept hidden under the clip"
    );
    let source_items = item_count(&source);
    let source_before = concat_doc::file::write(&source);

    let import = capture_timeline(&source, sequence, None).expect("captures");
    let dest = Document::<Model>::new();
    let (dest, _) = with(&dest, Command::AddTimeline);
    let (dest, applied) = with(
        &dest,
        Command::ImportTimeline {
            timeline: Box::new(import),
        },
    );
    let imported_sequence = created::<SequenceId>(&applied);
    let source_lanes = lanes_of(&source, sequence).len();
    assert_eq!(lanes_of(&dest, imported_sequence).len(), source_lanes);
    let (new_clip, item): (ItemId, &Item) = {
        let (id, item) = dest
            .items
            .iter()
            .find(|(_, item)| matches!(item.content, Content::Media(_)))
            .expect("the copied clip");
        (id, item.as_ref())
    };
    assert_ne!(new_clip, clip);
    assert_eq!(
        item.unheard.len(),
        1,
        "hidden caption stays in its clip, not on a lane"
    );
    assert_eq!(
        item.unheard[0].heard.as_ref().expect("heard").clip,
        new_clip
    );
    let visible_on_lanes = dest
        .items
        .index()
        .on_lane(lanes_of(&dest, imported_sequence)[0])
        .count();
    assert_eq!(
        visible_on_lanes, 1,
        "the hidden caption did not become a visible item"
    );
    assert_eq!(item_count(&dest), source_items);
    assert_eq!(
        concat_doc::file::write(&source),
        source_before,
        "source is untouched"
    );
}

#[test]
fn a_nested_timeline_is_refused_by_capture_and_by_import() {
    use concat_doc::model::{Lane, Nest, OrderKey, Sequence, TimeMap};
    use concat_doc::{Origin, TickLen};

    let doc = Document::<Model>::new();
    let mut draft = doc.begin("Nested", Origin(0));
    let outer: SequenceId = draft.mint().unwrap();
    let inner: SequenceId = draft.mint().unwrap();
    let lane: LaneId = draft.mint().unwrap();
    draft
        .sequences
        .insert(
            outer,
            Sequence::new("Outer", concat_doc::model::Frame::hd()),
        )
        .unwrap();
    draft
        .sequences
        .insert(
            inner,
            Sequence::new("Inner", concat_doc::model::Frame::hd()),
        )
        .unwrap();
    draft
        .lanes
        .insert(lane, Lane::new(outer, OrderKey::middle()))
        .unwrap();
    draft.view.showing = Some(outer);
    draft.view.tabs = vec![outer, inner];
    let item: ItemId = draft.mint().unwrap();
    draft
        .items
        .insert(
            item,
            Item::new(
                lane,
                Tick::ZERO,
                TickLen::new(concat_doc::TICKS_PER_SECOND).unwrap(),
                Content::Nest(Nest {
                    sequence: inner,
                    time: TimeMap::default(),
                }),
            ),
        )
        .unwrap();
    let nested = draft
        .commit()
        .expect("a valid one-way nest")
        .into_document();
    let error = capture_timeline(&nested, outer, None).expect_err("nested timelines refused");
    assert!(error.to_lowercase().contains("nested"), "{error}");

    // A forged import carrying a nest is refused by the edit itself as well.
    let empty = Document::<Model>::new();
    let (empty, applied) = with(&empty, Command::AddTimeline);
    let sequence = created::<SequenceId>(&applied);
    let lane = lanes_of(&empty, sequence)[0];
    let forged = TimelineImport {
        name: "Bad".into(),
        sequence: empty.sequences.get(sequence).unwrap().as_ref().clone(),
        lanes: vec![(lane, empty.lanes.get(lane).unwrap().as_ref().clone())],
        items: vec![(
            item,
            Item::new(
                lane,
                Tick::ZERO,
                TickLen::new(concat_doc::TICKS_PER_SECOND).unwrap(),
                Content::Nest(Nest {
                    sequence: inner,
                    time: TimeMap::default(),
                }),
            ),
        )],
        media: vec![],
        fonts: vec![],
    };
    let error = made(
        &empty,
        &Command::ImportTimeline {
            timeline: Box::new(forged),
        },
    )
    .expect_err("import refuses nesting");
    assert!(
        error.to_string().to_lowercase().contains("nested"),
        "{error}"
    );
}

#[test]
fn capturing_twice_gives_the_same_import_and_does_not_change_the_source() {
    let source = Document::<Model>::new();
    let (source, applied) = with(&source, Command::AddTimeline);
    let sequence = created::<SequenceId>(&applied);
    let (source, applied) = with(
        &source,
        Command::AddMedia {
            media: video("C:\\media\\a\\clip.mp4", "clip.mp4", 2.0),
        },
    );
    let media = created::<MediaId>(&applied);
    let lane = lanes_of(&source, sequence)[0];
    let (source, _) = with(
        &source,
        Command::AddClip {
            media,
            lane,
            start: Tick::ZERO,
            ripple: false,
        },
    );
    let before = concat_doc::file::write(&source);
    let first = capture_timeline(&source, sequence, None).unwrap();
    let second = capture_timeline(&source, sequence, None).unwrap();
    assert_eq!(first, second);
    assert_eq!(first.media.len(), 1);
    assert_eq!(first.items.len(), 1);
    assert_eq!(concat_doc::file::write(&source), before);
}
