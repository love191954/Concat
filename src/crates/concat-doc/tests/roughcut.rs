// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! Rough cut speech removes source spans from a clip, its detached sound
//! and the captions heard in it in one step, and one undo puts all of it
//! back.

use concat_doc::commands::{Applied, Command, Cue, CutSpan, run};
use concat_doc::model::{
    CaptionLook, Content, Heard, Item, ItemId, LaneId, LinkKind, Media, MediaId, MediaKind, Model,
    Size, Take, TimedWord,
};
use concat_doc::{
    Budget, Document, Entry as Step, History, Origin, TICKS_PER_SECOND, Tick, TickLen, TypedId,
};

type Hist = History<Model, Command, ()>;

fn secs(s: f64) -> Tick {
    Tick::new((s * TICKS_PER_SECOND as f64).round() as i64)
}

fn len(s: f64) -> TickLen {
    TickLen::new((s * TICKS_PER_SECOND as f64).round() as i64).unwrap()
}

fn seconds(t: Tick) -> f64 {
    t.get() as f64 / TICKS_PER_SECOND as f64
}

fn ms(s: f64) -> f64 {
    (s * 1000.0).round() / 1000.0
}

fn exec(h: &mut Hist, command: Command) -> Applied {
    let before = h.current().clone();
    let outcome = run(&before, &command, Origin(0)).unwrap_or_else(|e| panic!("refused: {e}"));
    let Some(commit) = outcome.commit else {
        return outcome.applied;
    };
    let after = commit.document().clone();
    h.record(commit, Step::new(vec![command], (), ())).unwrap();
    let undone = h.undo().unwrap();
    assert_eq!(undone.document.items, before.items, "undo gives it back");
    let redone = h.redo().unwrap();
    assert_eq!(redone.document.items, after.items, "redo makes it again");
    outcome.applied
}

fn m(h: &Hist) -> &Model {
    h.current().tables()
}

fn item(h: &Hist, id: ItemId) -> Item {
    (**m(h).items.get(id).unwrap()).clone()
}

fn created<I: TypedId>(applied: &Applied) -> I {
    applied.created.unwrap().typed().unwrap()
}

fn project() -> (Hist, MediaId, ItemId) {
    let mut h = History::new(Document::new(), Budget::default());
    exec(&mut h, Command::AddTimeline);
    let media = created(&exec(
        &mut h,
        Command::AddMedia {
            media: Media {
                path: "talk.mp4".into(),
                name: "talk.mp4".into(),
                kind: MediaKind::Video,
                length: Some(len(10.0)),
                size: Size::new(1920, 1080),
                has_sound: true,
                ..Media::default()
            },
        },
    ));
    let clip = created(&exec(
        &mut h,
        Command::AddClipAtFirstFree {
            media,
            start: secs(2.0),
        },
    ));
    (h, media, clip)
}

fn word(start: f64, end: f64, from: u32, to: u32) -> TimedWord {
    TimedWord {
        start,
        end,
        from,
        to,
        keyword: false,
    }
}

fn cue(start: f64, end: f64, text: &str, words: Vec<TimedWord>, clip: ItemId) -> Cue {
    Cue {
        start: secs(start),
        len: len(end - start),
        words: text.into(),
        times: words,
        heard: Some(clip),
    }
}

struct Seen {
    start: f64,
    end: f64,
    text: String,
    heard: Option<ItemId>,
}

fn captions(h: &Hist, lane: LaneId) -> Vec<Seen> {
    m(h).items
        .index()
        .on_lane(lane)
        .map(|(id, _, _)| {
            let caption = item(h, id);
            let Content::Title(title) = &caption.content else {
                panic!("a caption is a title")
            };
            Seen {
                start: ms(seconds(caption.start)),
                end: ms(seconds(caption.start + caption.len)),
                text: title.content.clone(),
                heard: caption.heard.map(|heard| heard.clip),
            }
        })
        .collect()
}

#[test]
fn rough_cut_closes_the_hole_on_picture_detached_sound_and_captions_and_undoes_as_one() {
    let (mut h, _, clip) = project();
    exec(&mut h, Command::DetachAudio { item: clip });
    let sound: Vec<ItemId> = m(&h).items.index().tied_to(clip).collect();
    assert_eq!(sound.len(), 1, "one detached sound item");
    let sound_id = sound[0];
    let lane = created(&exec(
        &mut h,
        Command::PlaceCaptions {
            cues: vec![
                cue(2.0, 3.0, "hello", vec![word(0.0, 0.8, 0, 5)], clip),
                cue(3.0, 4.0, "um", vec![word(0.1, 0.7, 0, 2)], clip),
                cue(
                    4.0,
                    5.0,
                    "world again",
                    vec![word(0.0, 0.45, 0, 5), word(0.5, 0.95, 6, 11)],
                    clip,
                ),
            ],
            look: CaptionLook::default(),
            lane: None,
        },
    ));
    assert_eq!(captions(&h, lane).len(), 3);

    exec(
        &mut h,
        Command::RoughCut {
            item: clip,
            spans: vec![CutSpan {
                from: secs(1.0),
                to: secs(2.0),
            }],
        },
    );

    // Picture is two pieces whose total length is one second shorter.
    let mut video: Vec<(f64, f64, f64)> = m(&h)
        .items
        .index()
        .on_lane(m(&h).items.get(clip).unwrap().lane)
        .filter_map(|(id, _, _)| {
            let it = item(&h, id);
            match &it.content {
                Content::Media(cut) if cut.take == Take::Whole => Some((
                    ms(seconds(it.start)),
                    ms(seconds(it.start + it.len)),
                    ms(seconds(it.offset)),
                )),
                _ => None,
            }
        })
        .collect();
    video.sort_by(|a, b| a.0.total_cmp(&b.0));
    assert_eq!(video, [(2.0, 3.0, 0.0), (3.0, 11.0, 2.0)]);

    // Detached sound is two pieces, each tied to its own video piece, and
    // total length matches the picture.
    let video_ids: Vec<ItemId> = {
        let mut ids: Vec<(Tick, ItemId)> = m(&h)
            .items
            .index()
            .on_lane(m(&h).items.get(clip).unwrap().lane)
            .filter_map(|(id, start, _)| {
                matches!(item(&h, id).content, Content::Media(cut) if cut.take == Take::Whole)
                    .then_some((start, id))
            })
            .collect();
        ids.sort();
        ids.into_iter().map(|(_, id)| id).collect()
    };
    assert_eq!(video_ids.len(), 2);
    let mut total_sound = 0.0;
    for video_id in &video_ids {
        let tied: Vec<ItemId> = m(&h).items.index().tied_to(*video_id).collect();
        assert_eq!(tied.len(), 1, "one sound tied to each video piece");
        let sound = item(&h, tied[0]);
        let Content::Media(cut) = &sound.content else {
            panic!("sound is media")
        };
        assert_eq!(cut.take, Take::Sound);
        assert_eq!(sound.start, item(&h, *video_id).start);
        assert_eq!(sound.len, item(&h, *video_id).len);
        assert!(matches!(
            &sound.link,
            Some(link) if link.kind == LinkKind::SoundOf && link.to == *video_id
        ));
        total_sound += seconds(sound.start + sound.len) - seconds(sound.start);
    }
    assert!((total_sound - 9.0).abs() < 1e-9);
    assert!(m(&h).items.get(sound_id).is_some());

    // Captions keep only the surviving words; the filler cue is gone and
    // the following cue sits right after the closed hole.
    let caps = captions(&h, lane);
    assert_eq!(
        caps.iter()
            .map(|c| (c.start, c.end, c.text.as_str()))
            .collect::<Vec<_>>(),
        [(2.0, 2.8, "hello"), (3.0, 3.95, "world again")]
    );
    assert_eq!(caps[0].heard, Some(video_ids[0]));
    assert_eq!(caps[1].heard, Some(video_ids[1]));
    let second = m(&h)
        .items
        .index()
        .on_lane(lane)
        .map(|(id, _, _)| item(&h, id))
        .find(|it| matches!(&it.content, Content::Title(t) if t.content == "world again"))
        .unwrap();
    let Content::Title(title) = &second.content else {
        unreachable!()
    };
    assert_eq!(
        title
            .words
            .iter()
            .map(|w| (ms(w.start), ms(w.end)))
            .collect::<Vec<_>>(),
        [(0.0, 0.45), (0.5, 0.95)]
    );
}

#[test]
fn rough_cut_splits_a_caption_that_crosses_a_removed_word() {
    let (mut h, _, clip) = project();
    let lane = created(&exec(
        &mut h,
        Command::PlaceCaptions {
            cues: vec![cue(
                2.0,
                5.0,
                "before 嗯 after",
                vec![
                    word(0.0, 0.8, 0, 6),
                    word(1.0, 1.4, 7, 8),
                    word(2.0, 2.8, 9, 14),
                ],
                clip,
            )],
            look: CaptionLook::default(),
            lane: None,
        },
    ));
    exec(
        &mut h,
        Command::RoughCut {
            item: clip,
            spans: vec![CutSpan {
                from: secs(0.9),
                to: secs(1.9),
            }],
        },
    );
    let video_ids: Vec<ItemId> = {
        let mut ids: Vec<(Tick, ItemId)> = m(&h)
            .items
            .index()
            .on_lane(m(&h).items.get(clip).unwrap().lane)
            .map(|(id, start, _)| (start, id))
            .collect();
        ids.sort();
        ids.into_iter().map(|(_, id)| id).collect()
    };
    let caps = captions(&h, lane);
    assert_eq!(
        caps.iter()
            .map(|c| (c.start, c.end, c.text.as_str()))
            .collect::<Vec<_>>(),
        [(2.0, 2.8, "before"), (3.0, 3.8, "after")]
    );
    assert_eq!(caps[0].heard, Some(video_ids[0]));
    assert_eq!(caps[1].heard, Some(video_ids[1]));
}

#[test]
fn rough_cut_handles_several_cuts_in_one_transaction() {
    let (mut h, _, clip) = project();
    exec(&mut h, Command::DetachAudio { item: clip });
    exec(
        &mut h,
        Command::RoughCut {
            item: clip,
            spans: vec![
                CutSpan {
                    from: secs(5.0),
                    to: secs(6.0),
                },
                CutSpan {
                    from: secs(1.0),
                    to: secs(2.0),
                },
            ],
        },
    );
    let lane = m(&h).items.get(clip).unwrap().lane;
    let mut videos: Vec<(f64, f64, f64, ItemId)> = m(&h)
        .items
        .index()
        .on_lane(lane)
        .filter_map(|(id, _, _)| {
            let it = item(&h, id);
            match &it.content {
                Content::Media(cut) if cut.take == Take::Whole => Some((
                    ms(seconds(it.start)),
                    ms(seconds(it.start + it.len)),
                    ms(seconds(it.offset)),
                    id,
                )),
                _ => None,
            }
        })
        .collect();
    videos.sort_by(|a, b| a.0.total_cmp(&b.0));
    assert_eq!(
        videos
            .iter()
            .map(|(s, e, o, _)| (*s, *e, *o))
            .collect::<Vec<_>>(),
        [(2.0, 3.0, 0.0), (3.0, 6.0, 2.0), (6.0, 10.0, 6.0)]
    );
    for (_, _, _, id) in &videos {
        let tied: Vec<ItemId> = m(&h).items.index().tied_to(*id).collect();
        assert_eq!(tied.len(), 1);
        let sound = item(&h, tied[0]);
        let Content::Media(cut) = &sound.content else {
            panic!("sound is media")
        };
        assert_eq!(cut.take, Take::Sound);
        assert!(matches!(&sound.link, Some(link) if link.to == *id));
    }
}

#[test]
fn rough_cut_refuses_removing_everything() {
    let (h, _, clip) = project();
    let doc = h.current().clone();
    let at_edge = run(
        &doc,
        &Command::RoughCut {
            item: clip,
            spans: vec![CutSpan {
                from: secs(0.0),
                to: secs(10.0),
            }],
        },
        Origin(0),
    );
    assert!(at_edge.is_err(), "must retain playable content");

    let _ = Heard {
        clip,
        from: secs(0.0),
        to: secs(1.0),
    };
    let _ = h;
}
#[test]
fn sentence_cut_can_remove_both_edges() {
    let (mut h, _, clip) = project();
    let lane = item(&h, clip).lane;
    exec(&mut h, Command::DetachAudio { item: clip });
    exec(
        &mut h,
        Command::RoughCut {
            item: clip,
            spans: vec![
                CutSpan {
                    from: secs(0.0),
                    to: secs(2.0),
                },
                CutSpan {
                    from: secs(8.0),
                    to: secs(10.0),
                },
            ],
        },
    );
    let (id, _, _) = m(&h).items.index().on_lane(lane).next().unwrap();
    let piece = item(&h, id);
    assert_eq!(piece.start, secs(2.0));
    assert_eq!(piece.start + piece.len, secs(8.0));
    assert_eq!(piece.offset, secs(2.0));
    assert_eq!(m(&h).items.index().tied_to(id).count(), 1);
}
