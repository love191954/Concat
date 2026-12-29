// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! The Animate panel's cards, played from the engine's own poses: each
//! entrance, exit and loop sampled a thirtieth of a second apart, so a card
//! moves exactly as a clip given that move will.

use concat_core::motion::{Cycle, Move, Pose};
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::ui::{App, MotionPose, MotionTile, MotionTiles};

/// Frames in a card's move, then frames it rests before going round again.
const MOVING: usize = 20;
const RESTING: usize = 14;

fn pose(p: Pose) -> MotionPose {
    MotionPose {
        dx: p.dx as f32,
        dy: p.dy as f32,
        scale: p.scale as f32,
        rotation: p.rotation as f32,
        opacity: p.opacity as f32,
        sx: p.stretch_x as f32,
        sy: p.stretch_y as f32,
    }
}

fn tile(frames: Vec<Pose>, still: Pose) -> MotionTile {
    MotionTile {
        frames: ModelRc::new(VecModel::from(
            frames.into_iter().map(pose).collect::<Vec<_>>(),
        )),
        still: pose(still),
    }
}

/// An entrance's card: arriving, then at rest.
fn entering(kind: Move) -> MotionTile {
    let arriving = (0..MOVING).map(|i| kind.pose(i as f64 / MOVING as f64 - 1.0));
    let frames = arriving
        .chain(std::iter::repeat_n(Pose::REST, RESTING))
        .collect();
    tile(frames, kind.pose(-0.4))
}

/// An exit's card: at rest, then leaving, then a beat of empty frame.
fn leaving(kind: Move) -> MotionTile {
    let rest = std::iter::repeat_n(Pose::REST, RESTING / 2);
    let going = (0..=MOVING).map(|i| kind.pose(i as f64 / MOVING as f64));
    let gone = std::iter::repeat_n(kind.pose(1.0), RESTING / 2);
    tile(rest.chain(going).chain(gone).collect(), kind.pose(0.4))
}

/// A loop's card: two laps of a second each.
fn looping(kind: Cycle) -> MotionTile {
    let frames = (0..60).map(|i| kind.pose(i as f64 / 30.0, 1.0)).collect();
    tile(frames, kind.pose(0.3, 1.0))
}

pub(crate) fn letters(app: &App, prefs: &crate::prefs::Preferences) {
    let tiles = app.global::<MotionTiles>();
    tiles.set_letter_favorites(ModelRc::new(VecModel::from(
        (0..13)
            .filter(|i| prefs.letter_stars.contains(i))
            .collect::<Vec<_>>(),
    )));
    tiles.set_letter_stars(ModelRc::new(VecModel::from(
        (0..13)
            .map(|i| prefs.letter_stars.contains(&i))
            .collect::<Vec<_>>(),
    )));
    let mut saved = Vec::new();
    let mut kinds = Vec::new();
    for (_, animator, motion) in &prefs.letter_bank {
        use concat_doc::model::TextAnimKind::*;
        let (a, m) = concat_doc::file::read_text_motion(animator, motion).unwrap_or_default();
        kinds.push(match a.map(|a| a.kind) {
            Some(Typewriter) => 0,
            Some(Pop) => 1,
            Some(Wave) => 2,
            Some(Rise) => 3,
            Some(Bounce) => 4,
            Some(Emphasis) => 5,
            Some(Karaoke) => 6,
            Some(Cascade) => 7,
            Some(Stack) => 8,
            Some(Horizontal) => 9,
            Some(Arc) => 10,
            Some(Shuffle) => 11,
            Some(Highlight) => 12,
            _ => -1,
        });
        let m = concat_export::flatten::motion(&m).unwrap_or_default();
        let frames = (0..90).map(|i| m.pose_at(i as f64 / 30., 3.)).collect();
        saved.push(tile(frames, m.pose_at(0.15, 3.)));
    }
    tiles.set_saved_letters(ModelRc::new(VecModel::from(kinds)));
    tiles.set_saved_tiles(ModelRc::new(VecModel::from(saved)));
    tiles.set_letter_bank(ModelRc::new(VecModel::from(
        prefs
            .letter_bank
            .iter()
            .map(|p| slint::SharedString::from(p.0.as_str()))
            .collect::<Vec<_>>(),
    )));
}

pub(crate) fn stars(app: &App, names: &[String]) {
    app.global::<MotionTiles>()
        .set_stars(ModelRc::new(VecModel::from(
            crate::composer::bank()
                .iter()
                .map(|c| names.contains(&c.name))
                .collect::<Vec<_>>(),
        )));
}

/// Gives the panel its cards; once, at start.
pub(crate) fn install(app: &App, valid_pack: bool) {
    let tiles = app.global::<MotionTiles>();
    let list = |cards: Vec<MotionTile>| ModelRc::new(VecModel::from(cards));
    let bank = crate::composer::bank();
    tiles.set_pack_error(!valid_pack);
    tiles.on_filter_letters(filter_letters);
    tiles.on_filter_presets(|group, query, stars| {
        use slint::Model;
        ModelRc::new(VecModel::from(crate::composer::matches(
            group,
            query.as_str(),
            |i| stars.row_data(i).unwrap_or(false),
        )))
    });
    tiles.set_combo_names(ModelRc::new(VecModel::from(
        bank.iter()
            .map(|c| c.name.as_str().into())
            .collect::<Vec<slint::SharedString>>(),
    )));
    tiles.set_combos(list(
        bank.iter()
            .map(|c| {
                let m = c.fit(3.0);
                let frames = (0..90).map(|i| m.pose_at(i as f64 / 30.0, 3.0)).collect();
                let sample = m.enter.map_or(0.32, |a| a.seconds * 0.28);
                tile(frames, m.pose_at(sample, 3.0))
            })
            .collect(),
    ));
    tiles.set_enter(list(Move::ALL.into_iter().map(entering).collect()));
    tiles.set_exit(list(Move::ALL.into_iter().map(leaving).collect()));
    tiles.set_cycle(list(Cycle::ALL.into_iter().map(looping).collect()));
}

fn filter_letters(
    group: i32,
    query: slint::SharedString,
    names: ModelRc<slint::SharedString>,
    stars: ModelRc<bool>,
) -> ModelRc<i32> {
    use slint::Model;
    let query = query.trim().to_lowercase();
    let ids: Vec<i32> = names
        .iter()
        .enumerate()
        .filter_map(|(i, name)| {
            let visible = match group {
                12 => matches!(i, 0..=2 | 9..=11),
                13 => matches!(i, 3..=6 | 12),
                14 => matches!(i, 7 | 8),
                15 => stars.row_data(i).unwrap_or(false),
                _ => true,
            };
            (visible && name.to_lowercase().contains(&query)).then_some(i as i32)
        })
        .collect();
    ModelRc::new(VecModel::from(ids))
}

#[cfg(test)]
mod gallery_tests {
    use super::*;
    use slint::Model;

    fn ids(group: i32, query: &str) -> Vec<i32> {
        let names: Vec<slint::SharedString> = (0..13).map(|i| format!("动画{i}").into()).collect();
        filter_letters(
            group,
            query.into(),
            ModelRc::new(VecModel::from(names)),
            ModelRc::new(VecModel::from(vec![false, true])),
        )
        .iter()
        .collect()
    }

    #[test]
    fn letter_folders_cover_each_preset_once() {
        let mut all: Vec<_> = (12..=14).flat_map(|g| ids(g, "")).collect();
        all.sort_unstable();
        assert_eq!(all, ids(11, ""));
        assert_eq!(all.len(), 13);
    }

    #[test]
    fn letter_search_preserves_source_ids_and_respects_stars() {
        assert_eq!(ids(12, " 动画1 "), [1, 10, 11]);
        assert_eq!(ids(15, ""), [1]);
        assert!(ids(15, "动画10").is_empty());
        assert!(ids(14, "动画3").is_empty());
    }
}
