// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! A document's sequence, as the renderer draws it: the one translator
//! from the document to [`ExportClip`]s.
//!
//! The document says time in ticks, keys at ticks of an item's content
//! time, speed as a time map from content to source, effects with ids,
//! masks with animated numbers. The renderer takes seconds, keys at a
//! share of the clip, a speed curve by share, effects as package links,
//! and masks as the engine's riding masks. Everything is said once here,
//! so what is saved and what is drawn cannot drift apart.
//!
//! Titles and shapes are not flattened here: they are drawn to pictures
//! by the host and join the list as stills (`concat-host`'s titles).
//! Nested sequences (compound clips) are flattened recursively: each
//! inner lane takes its own renderer track directly above the compound
//! clip's outer lane, and item times are mapped through the nest's time
//! map and clipped to the compound clip's window.

use std::path::Path;

use concat_core::animate::{Ease as AnimEase, Key as AnimKey, MaskTracks, RidingMask, Track};
use concat_core::mask::{MaskMode as EngineMode, MaskShape as EngineShape, ShapeMask, StackedMask};
use concat_core::motion::{Cycle, Looping, Motion as EngineMotion, Move as EngineMove, Moving};
use concat_doc::model::{
    Animated, Background, Blend, Content, Ease, Effect, Entry, ExprProperty, Item, ItemId, LaneId,
    Mask, MaskMode, MaskShape, MaskSource, Media, MediaKind, Model, Motion, Picture,
    PropertyExpression, SequenceId, Take, TimeMap,
};
use concat_doc::time::{Tick, TickDur, TickLen};
use concat_effects::{AppliedFilter, ParamKey};

use crate::chains::{audio_filter_chain, sound_chain};
use crate::{
    ClipKind, ExportBackdrop, ExportClip, ExportKey, ExportMatte, ExportMatteMode, TransitionSpec,
};

/// How many straight pieces a smooth stretch of a speed curve is drawn
/// with: the speed on one is a parabola, and eight chords of it are within
/// a hundredth of the speed on every curve the commands make.
const PIECES: u32 = 8;

/// Every item of `sequence` the renderer draws, in lane order from the
/// bottom, as [`ExportClip`]s. Titles and shapes are left out (the host
/// draws those); compound clips are expanded into the clips of the
/// sequences they nest; an item whose file or lane has gone is skipped.
///
/// With the project folder, a clip with a cutout is told where its file's
/// masks are, a stabilized one where its file's movement is, and one whose
/// voice is set apart where the parts are; without it all three are
/// carried and not rendered.
pub fn clips(model: &Model, sequence: SequenceId, project_dir: Option<&Path>) -> Vec<ExportClip> {
    clips_of(model, sequence, None, project_dir)
}

/// [`clips`] of some of the sequence's items alone, `only`, as if nothing
/// else were on it: what a render of a selection draws. A selected
/// compound clip contributes all of its contents.
pub fn clips_of(
    model: &Model,
    sequence: SequenceId,
    only: Option<&[ItemId]>,
    project_dir: Option<&Path>,
) -> Vec<ExportClip> {
    let mut out = Vec::new();
    let mut chain = Vec::new();
    let view = Slice {
        from: Tick::ZERO,
        to: Tick::new(i64::MAX / 4),
        start: 0.0,
        speed: 1.0,
    };
    flatten_sequence(
        model,
        sequence,
        only,
        project_dir,
        0,
        &view,
        &mut chain,
        &mut out,
    );
    out
}

/// The number of renderer tracks `sequence` uses with its compound clips
/// expanded, so title clips can put word layers above every one of them.
pub fn virtual_lanes(model: &Model, sequence: SequenceId) -> usize {
    let mut chain = Vec::new();
    virtual_lanes_of(model, sequence, &mut chain)
}

fn virtual_lanes_of(model: &Model, sequence: SequenceId, chain: &mut Vec<SequenceId>) -> usize {
    if chain.contains(&sequence) {
        return 0;
    }
    chain.push(sequence);
    let lanes: Vec<LaneId> = model.lanes.index().of(sequence).map(|(id, _)| id).collect();
    let mut total = 0usize;
    for lane in lanes {
        total += 1;
        for (id, _, _) in model.items.index().on_lane(lane) {
            if let Some(item) = model.items.get(id)
                && !item.disabled
                && let Content::Nest(nest) = &item.content
            {
                total += virtual_lanes_of(model, nest.sequence, chain);
            }
        }
    }
    chain.pop();
    total
}

/// A window in a sequence's own time, mapped onto the timeline that
/// renders it: `from..to` in this sequence's ticks sits at `start` outer
/// seconds, with `speed` of this sequence's ticks per outer tick.
#[derive(Clone, Copy)]
struct Slice {
    from: Tick,
    to: Tick,
    start: f64,
    speed: f64,
}

impl Slice {
    /// The part of an item's timeline span inside this slice.
    fn overlap(&self, start: Tick, end: Tick) -> Option<(Tick, Tick)> {
        let a = start.max(self.from);
        let b = end.min(self.to);
        (b > a).then_some((a, b))
    }

    fn outer_start(&self, at: Tick) -> f64 {
        self.start + dur(at - self.from) / self.speed.max(1e-9)
    }

    fn outer_dur(&self, span: TickDur) -> f64 {
        dur(span) / self.speed.max(1e-9)
    }
}

fn flatten_sequence(
    model: &Model,
    sequence: SequenceId,
    only: Option<&[ItemId]>,
    project_dir: Option<&Path>,
    base_track: usize,
    view: &Slice,
    chain: &mut Vec<SequenceId>,
    out: &mut Vec<ExportClip>,
) -> usize {
    if chain.contains(&sequence) {
        return 0;
    }
    let Some(seq) = model.sequences.get(sequence) else {
        return 0;
    };
    chain.push(sequence);
    let wanted = |id: ItemId| only.is_none_or(|only| only.contains(&id));
    let lanes: Vec<LaneId> = model.lanes.index().of(sequence).map(|(id, _)| id).collect();
    // The lowest lane with a picture on it that is actually in view: where
    // the backgrounds draw.
    let ground = lanes.iter().position(|lane| {
        model.items.index().on_lane(*lane).any(|(id, start, end)| {
            wanted(id)
                && view.overlap(start, end).is_some()
                && model
                    .items
                    .get(id)
                    .is_some_and(|item| !item.disabled && is_picture(model, item))
        })
    });
    let mut next = base_track;
    for (index, lane_id) in lanes.iter().enumerate() {
        let Some(lane) = model.lanes.get(*lane_id) else {
            continue;
        };
        let lane_track = next;
        next += 1;
        for (id, _, _) in model.items.index().on_lane(*lane_id) {
            let Some(item) = model
                .items
                .get(id)
                .filter(|item| wanted(id) && !item.disabled)
            else {
                continue;
            };
            if let Content::Nest(nest) = &item.content {
                let base = next;
                let mut fresh = Vec::new();
                next += virtual_lanes_of(model, nest.sequence, &mut fresh);
                if let Some(end) = item.end()
                    && let Some((a, b)) = view.overlap(item.start, end)
                {
                    flatten_nest(
                        model,
                        item,
                        nest,
                        a,
                        b,
                        project_dir,
                        base,
                        view,
                        !lane.visible,
                        lane.muted,
                        chain,
                        out,
                    );
                }
                continue;
            }
            let Some(end) = item.end() else {
                continue;
            };
            let Some((a, b)) = view.overlap(item.start, end) else {
                continue;
            };
            // The item clipped to the view, in its own sequence's time.
            let Some(len) = (b - a).to_len() else {
                continue;
            };
            let mut adjusted = (**item).clone();
            adjusted.offset += a - item.start;
            adjusted.len = len;
            let backdrop = if ground == Some(index) {
                item.picture
                    .background
                    .as_ref()
                    .or(Some(&seq.background))
                    .and_then(|background| backdrop_of(model, background))
            } else {
                None
            };
            if let Some(mut clip) = clip_of(model, &adjusted, lane_track, project_dir) {
                clip.item_id = Some(id.to_string());
                clip.matte = adjusted.matte.as_ref().map(|matte| ExportMatte {
                    source: matte.source.to_string(),
                    mode: match matte.mode.clone() {
                        concat_doc::model::MatteMode::Luma => ExportMatteMode::Luma,
                        concat_doc::model::MatteMode::LumaInverted => ExportMatteMode::LumaInverted,
                        concat_doc::model::MatteMode::Alpha => ExportMatteMode::Alpha,
                        concat_doc::model::MatteMode::AlphaInverted => {
                            ExportMatteMode::AlphaInverted
                        }
                        concat_doc::model::MatteMode::Unknown(_) => ExportMatteMode::Luma,
                    },
                });
                clip.start = view.outer_start(a);
                clip.duration = view.outer_dur(b - a);
                if (view.speed - 1.0).abs() > 1e-9 {
                    clip.speed *= view.speed;
                    for (_, speed) in &mut clip.speed_curve {
                        *speed *= view.speed;
                    }
                    clip.fade_in /= view.speed;
                    clip.fade_out /= view.speed;
                }
                if let Some(transition) = &mut clip.transition {
                    transition.duration /= view.speed;
                }
                clip.hidden |= !lane.visible;
                clip.muted |= lane.muted;
                clip.backdrop = backdrop.filter(|_| clip.kind.is_visual());
                out.push(clip);
            }
        }
    }
    chain.pop();
    let _ = base_track;
    next - base_track
}

#[allow(clippy::too_many_arguments)]
fn flatten_nest(
    model: &Model,
    item: &Item,
    nest: &concat_doc::model::Nest,
    a: Tick,
    b: Tick,
    project_dir: Option<&Path>,
    base_track: usize,
    view: &Slice,
    hidden: bool,
    muted: bool,
    chain: &mut Vec<SequenceId>,
    out: &mut Vec<ExportClip>,
) -> usize {
    let before = out.len();
    let child = nest.sequence;
    if chain.contains(&child) || !model.sequences.contains(child) {
        return 0;
    }
    // The part of the compound clip's outer window `a..b` in the nested
    // sequence's own time.
    let from_content = item.offset + (a - item.start);
    let Some(to_content) = from_content.checked_add((b - a).to_len().unwrap_or(TickLen::ONE))
    else {
        return 0;
    };
    let (Some(child_from), Some(child_to)) = (
        nest.time.source_of(from_content),
        nest.time.source_of(to_content),
    ) else {
        return 0;
    };
    if child_to <= child_from {
        return 0;
    }
    let nest_speed = match &nest.time {
        TimeMap::Linear { speed, .. } => {
            let pace = speed.display().abs();
            if pace > 1e-9 { pace } else { 1.0 }
        }
        _ => 1.0,
    };
    let child_view = Slice {
        from: child_from,
        to: child_to,
        start: view.outer_start(a),
        speed: view.speed * nest_speed,
    };
    let used = flatten_sequence(
        model,
        child,
        None,
        project_dir,
        base_track,
        &child_view,
        chain,
        out,
    );
    for clip in &mut out[before..] {
        clip.hidden |= hidden;
        clip.muted |= muted;
    }
    used
}

/// Whether an item puts a picture of a file on the screen.
fn is_picture(model: &Model, item: &Item) -> bool {
    match &item.content {
        Content::Media(cut) => {
            cut.take == Take::Whole
                && model
                    .media
                    .get(cut.media)
                    .is_some_and(|media| media.kind.has_picture() == Some(true))
        }
        Content::Nest(_) => true,
        _ => false,
    }
}

/// Seconds, from a place.
fn secs(t: Tick) -> f64 {
    t.display_seconds()
}

/// Seconds, from a distance.
fn dur(d: TickDur) -> f64 {
    d.display_seconds()
}

/// Seconds, from a length.
fn len(l: TickLen) -> f64 {
    TickDur::from(l).display_seconds()
}

/// One item as the renderer takes it, on stack place `index`.
fn clip_of(
    model: &Model,
    item: &Item,
    index: usize,
    project_dir: Option<&Path>,
) -> Option<ExportClip> {
    let (start, duration) = (secs(item.start), len(item.len));
    let blank = |kind| ExportClip::blank(kind, start, duration, index);
    match &item.content {
        // Drawn to pictures by the host; not drawn yet.
        Content::Title(_) | Content::Shape(_) | Content::Nest(_) | Content::Unknown { .. } => None,
        // A treatment of the pictures beneath: its chain over the stack
        // under its lane for its span, its opacity the strength, its fades
        // the ramps.
        Content::Layer => Some(ExportClip {
            muted: true,
            volume: 0.0,
            fade_in: dur(item.sound.fade_in),
            fade_out: dur(item.sound.fade_out),
            effects: links(item, &item.effects),
            opacity: base(item, &item.picture.opacity),
            has_audio: Some(false),
            ..blank(ClipKind::Layer)
        }),
        // A treatment of the sound: its filters over the mix for its span.
        Content::SoundLayer => Some(ExportClip {
            hidden: true,
            muted: item.sound.muted,
            volume: 0.0,
            fade_in: dur(item.sound.fade_in),
            fade_out: dur(item.sound.fade_out),
            filter_chain: audio_filter_chain(&links(item, &item.filters)),
            opacity: base(item, &item.picture.opacity),
            has_audio: Some(false),
            ..blank(ClipKind::SoundLayer)
        }),
        // A transition placed as an item: its package over what is beneath.
        Content::Transition(effect) => Some(ExportClip {
            hidden: !effect.enabled,
            muted: true,
            volume: 0.0,
            has_audio: Some(false),
            transition: Some(TransitionSpec {
                kind: effect.package.clone(),
                duration,
                params: values(effect),
            }),
            ..blank(ClipKind::Transition)
        }),
        Content::Media(cut) => {
            let media = model.media.get(cut.media)?;
            let kind = match (&media.kind, &cut.take) {
                (MediaKind::Audio, _) | (_, Take::Sound) => ClipKind::Audio,
                (MediaKind::Image, Take::Whole) => ClipKind::Image,
                (MediaKind::Video, Take::Whole) => ClipKind::Video,
                _ => return None,
            };
            // An enhanced copy, while it shows, is what is read; the copy
            // starts `copy_start` into the original.
            let (file, shift) = match &cut.enhanced {
                Some(enhanced) if enhanced.on => match model.media.get(enhanced.copy) {
                    Some(copy) => (copy.as_ref(), dur(enhanced.copy_start)),
                    None => (media.as_ref(), 0.0),
                },
                _ => (media.as_ref(), 0.0),
            };
            let timing = timing_of(&cut.time, item);
            Some(ExportClip {
                path: file.path.clone(),
                audio_stream: cut.stream,
                color_range: file.range.as_ref().and_then(crate::engine_range),
                source_start: (timing.source_start - shift).max(0.0),
                muted: item.sound.muted,
                volume: base(item, &item.sound.volume),
                fade_in: dur(item.sound.fade_in),
                fade_out: dur(item.sound.fade_out),
                filter_chain: sound_chain(&item.sound.channel_mix, &links(item, &item.filters)),
                speed: timing.speed,
                preserve_pitch: item.sound.keep_pitch,
                speed_curve: timing.curve,
                frame_interp: item.picture.frame_interp,
                animation: keys(item),
                motion: motion(&item.picture.motion),
                flip_h: item.picture.flip_h,
                flip_v: item.picture.flip_v,
                blend: blend_name(&item.picture.blend).to_owned(),
                crop: item
                    .picture
                    .crop
                    .filter(|c| c.left != 0.0 || c.top != 0.0 || c.right != 0.0 || c.bottom != 0.0)
                    .map(|c| [c.left, c.top, c.right, c.bottom]),
                effects: links(item, &item.effects),
                scale: base(item, &item.picture.scale),
                offset_x: base(item, &item.picture.offset_x),
                offset_y: base(item, &item.picture.offset_y),
                rotation: base(item, &item.picture.rotation),
                stretch_x: base(item, &item.picture.stretch_x),
                stretch_y: base(item, &item.picture.stretch_y),
                opacity: base(item, &item.picture.opacity),
                transition: item.cut_in.as_ref().map(|cut_in| TransitionSpec {
                    kind: cut_in.effect.package.clone(),
                    duration: len(cut_in.len),
                    params: values(&cut_in.effect),
                }),
                media_width: file.size.map(|size| size.width.get()),
                media_height: file.size.map(|size| size.height.get()),
                media_duration: file.length.map(len),
                has_audio: Some(file.has_sound),
                cutout: item.picture.cutout.clone(),
                masks: if kind == ClipKind::Audio {
                    Vec::new()
                } else {
                    masks(item)
                },
                mask_dir: match (&item.picture.cutout, project_dir) {
                    (Some(cutout), Some(dir)) => {
                        concat_vision::mask_dir(dir, &file.path, &cutout.subject)
                            .to_string_lossy()
                            .into_owned()
                    }
                    _ => String::new(),
                },
                stabilize: item
                    .picture
                    .stabilize
                    .as_ref()
                    .filter(|_| kind == ClipKind::Video)
                    .map(|s| concat_vision::stabilize::Settings {
                        smoothness: s.smoothness,
                        max_zoom: s.max_zoom,
                        tripod: s.tripod,
                        keep_rotation: s.keep_rotation,
                    }),
                motion_dir: match (&item.picture.stabilize, project_dir) {
                    (Some(_), Some(dir)) if kind == ClipKind::Video => {
                        concat_vision::stabilize::motion_dir(dir, &file.path)
                            .to_string_lossy()
                            .into_owned()
                    }
                    _ => String::new(),
                },
                voice: voice_of(item, file, cut.stream, kind, project_dir),
                ..blank(kind)
            })
        }
    }
}

/// The parts a clip's sound is split into, once both are made.
fn voice_of(
    item: &Item,
    file: &Media,
    stream: Option<u32>,
    kind: ClipKind,
    project_dir: Option<&Path>,
) -> Option<crate::VoiceStems> {
    let (mix, dir) = (item.sound.voice.as_ref()?, project_dir?);
    if kind == ClipKind::Image {
        return None;
    }
    let stems = crate::voice_stems_dir(dir, &file.path, stream, &mix.kind);
    let (voice, rest) = (stems.join("voice.wav"), stems.join("rest.wav"));
    // Until both parts are there the clip plays as recorded, and the host
    // is making them.
    (voice.is_file() && rest.is_file()).then(|| crate::VoiceStems {
        voice: voice.to_string_lossy().into_owned(),
        rest: rest.to_string_lossy().into_owned(),
        voice_gain: mix.voice,
        rest_gain: mix.background,
    })
}

/// What a time map says the renderer plays: where in the source the clip
/// starts, its mean pace, and its curve by share of the clip when the pace
/// changes along it.
struct Timing {
    source_start: f64,
    speed: f64,
    curve: Vec<(f64, f64)>,
}

/// The timing of a map over an item's window.
fn timing_of(map: &TimeMap, item: &Item) -> Timing {
    let from = item.offset;
    let to = item.offset + item.len;
    let source_start = map.source_of(from).map_or(0.0, secs);
    match map {
        TimeMap::Linear { speed, .. } => Timing {
            source_start,
            speed: speed.display().abs(),
            curve: Vec::new(),
        },
        TimeMap::Keyed { first, rest, .. } => {
            let end = map.source_of(to).map_or(source_start, secs);
            let window = len(item.len);
            let speed = if window > 0.0 {
                ((end - source_start) / window).abs()
            } else {
                1.0
            };
            let share = |t: Tick| ((t - from).get() as f64 / item.len.get() as f64).clamp(0.0, 1.0);
            let mut curve: Vec<(f64, f64)> = Vec::new();
            let mut at = *first;
            for (stretch, next) in rest {
                // Only what the window shows.
                if next.at <= from || at.at >= to {
                    at = *next;
                    continue;
                }
                let (a, b) = (at.at.max(from), next.at.min(to));
                let pieces = match stretch {
                    concat_doc::model::TimeCurve::Smooth { .. } => PIECES,
                    _ => 1,
                };
                let span = (b - a).get();
                for k in 0..=pieces {
                    let t = Tick::new(a.get() + span * i64::from(k) / i64::from(pieces));
                    // The pace leaving a key is this stretch's; at the far
                    // end it is this stretch's arriving.
                    let probe = if k == pieces {
                        Tick::new(t.get() - 1).max(a)
                    } else {
                        t
                    };
                    if let Some(pace) = map.pace_at(probe) {
                        curve.push((share(t), pace.abs()));
                    }
                }
                at = *next;
            }
            Timing {
                source_start,
                speed,
                curve,
            }
        }
        TimeMap::Unknown(_) => Timing {
            source_start,
            speed: 1.0,
            curve: Vec::new(),
        },
    }
}

/// Which picture number `number` is, when it is one of the seven an
/// expression can drive.
fn expr_property_of(p: &Picture, number: &Animated<f64>) -> Option<ExprProperty> {
    let pairs: [(&Animated<f64>, ExprProperty); 7] = [
        (&p.scale, ExprProperty::Scale),
        (&p.offset_x, ExprProperty::OffsetX),
        (&p.offset_y, ExprProperty::OffsetY),
        (&p.rotation, ExprProperty::Rotation),
        (&p.stretch_x, ExprProperty::StretchX),
        (&p.stretch_y, ExprProperty::StretchY),
        (&p.opacity, ExprProperty::Opacity),
    ];
    pairs
        .into_iter()
        .find(|(held, _)| std::ptr::eq(*held, number))
        .map(|(_, property)| property)
}

/// The expression driving `number`, if any.
fn expression_for<'a>(item: &'a Item, number: &Animated<f64>) -> Option<&'a PropertyExpression> {
    let property = expr_property_of(&item.picture, number)?;
    item.picture
        .expressions
        .iter()
        .find(|held| held.property == property)
}

/// Whether an expression drives this picture number; a title's or a
/// shape's own picture then starts from the neutral value, as a keyed
/// number does.
pub fn is_expressed(item: &Item, number: &Animated<f64>) -> bool {
    expression_for(item, number).is_some()
}

/// A stable seed for an expression's property, so `random()` and
/// `wiggle()` differ between numbers but repeat every run.
fn expression_seed(property: &ExprProperty) -> f64 {
    match property {
        ExprProperty::Scale => 1.0,
        ExprProperty::OffsetX => 2.0,
        ExprProperty::OffsetY => 3.0,
        ExprProperty::Rotation => 4.0,
        ExprProperty::StretchX => 5.0,
        ExprProperty::StretchY => 6.0,
        ExprProperty::Opacity => 7.0,
        ExprProperty::Unknown(_) => 8.0,
    }
}

/// Holds an expression's result to what the property allows.
fn hold_expression(property: &ExprProperty, value: f64, fallback: f64) -> f64 {
    if !value.is_finite() {
        return fallback;
    }
    match property {
        ExprProperty::Scale => value.clamp(0.05, 8.0),
        ExprProperty::StretchX | ExprProperty::StretchY => value.clamp(0.1, 10.0),
        ExprProperty::Opacity => value.clamp(0.0, 1.0),
        ExprProperty::OffsetX | ExprProperty::OffsetY => value.clamp(-3.0, 3.0),
        ExprProperty::Rotation => value,
        ExprProperty::Unknown(_) => value,
    }
}

/// The share of an item a content tick is at.
fn share_of(item: &Item, at: Tick) -> f64 {
    (at - item.offset).get() as f64 / item.len.get() as f64
}

/// An easing as four numbers; one this build cannot read is a straight
/// line.
fn ease_of(ease: &Ease) -> [f64; 4] {
    match ease {
        Ease::Bezier { x1, y1, x2, y2 } => [*x1, *y1, *x2, *y2],
        Ease::Unknown(_) => [0.0, 0.0, 1.0, 1.0],
    }
}

/// The constant the engine is handed for one of an item's numbers: its
/// own value until it is keyed, and then the neutral value, since a keyed
/// number's keys travel as they are rather than as a factor on it - the
/// engine multiplies a scale or an opacity by its keys, so an item at zero
/// opacity could never be keyed back up otherwise.
fn base(item: &Item, number: &Animated<f64>) -> f64 {
    if !number.is_keyed() && !is_expressed(item, number) {
        return number.value;
    }
    let neutral_one = [
        &item.picture.scale,
        &item.picture.stretch_x,
        &item.picture.stretch_y,
        &item.picture.opacity,
        &item.sound.volume,
    ];
    if neutral_one.iter().any(|n| std::ptr::eq(*n, number)) {
        1.0
    } else {
        0.0
    }
}

/// The keys the engine plays, number by number.
pub fn keys(item: &Item) -> Vec<ExportKey> {
    let p = &item.picture;
    let numbers: [(&str, &Animated<f64>); 8] = [
        ("scale", &p.scale),
        ("offsetX", &p.offset_x),
        ("offsetY", &p.offset_y),
        ("rotation", &p.rotation),
        ("stretchX", &p.stretch_x),
        ("stretchY", &p.stretch_y),
        ("opacity", &p.opacity),
        ("volume", &item.sound.volume),
    ];
    let mut out = Vec::new();
    for (name, number) in numbers {
        if let Some(expression) = expression_for(item, number) {
            out.extend(expression_keys(item, name, number, expression));
            continue;
        }
        out.extend(number.keys.iter().map(|key| ExportKey {
            property: name.to_owned(),
            at: share_of(item, key.at),
            value: key.value,
            ease: ease_of(&key.ease),
        }));
    }
    out
}

/// Bakes an expression into sampled linear keys: dense enough for waves
/// and wiggles to read smoothly, capped so a long clip stays a finite size.
fn expression_keys(
    item: &Item,
    name: &str,
    number: &Animated<f64>,
    expression: &PropertyExpression,
) -> Vec<ExportKey> {
    let Ok(compiled) = concat_core::expr::compile(&expression.source) else {
        return Vec::new();
    };
    let duration = item.len.get() as f64 / concat_doc::time::TICKS_PER_SECOND as f64;
    let steps = ((duration * 24.0).ceil() as usize).clamp(2, 600);
    let base = base(item, number);
    let seed = expression_seed(&expression.property);
    let mut out = Vec::with_capacity(steps + 1);
    for step in 0..=steps {
        let share = step as f64 / steps as f64;
        let env = concat_core::expr::Env {
            t: share * duration,
            duration,
            fps: 30.0,
            value: base,
            seed,
        };
        let value = hold_expression(&expression.property, compiled.evaluate(&env), base);
        out.push(ExportKey {
            property: name.to_owned(),
            at: share,
            value,
            ease: [0.0, 0.0, 1.0, 1.0],
        });
    }
    out
}

/// An item's gain over its length, as `(share, gain)` pairs, or empty for
/// an item whose gain is one number.
pub fn volume_curve(item: &Item) -> Vec<(f64, f64)> {
    item.sound
        .volume
        .keys
        .iter()
        .map(|key| (share_of(item, key.at), key.value))
        .collect()
}

/// An item's number at a share of it: the key's value there, or its own.
pub fn value_at(item: &Item, number: &Animated<f64>, share: f64) -> f64 {
    if let Some(expression) = expression_for(item, number) {
        let fallback = base(item, number);
        let Ok(compiled) = concat_core::expr::compile(&expression.source) else {
            return fallback;
        };
        let duration = item.len.get() as f64 / concat_doc::time::TICKS_PER_SECOND as f64;
        let env = concat_core::expr::Env {
            t: share.clamp(0.0, 1.0) * duration,
            duration,
            fps: 30.0,
            value: fallback,
            seed: expression_seed(&expression.property),
        };
        let value = hold_expression(&expression.property, compiled.evaluate(&env), fallback);
        return value;
    }
    if !number.is_keyed() {
        return number.value;
    }
    track(item, number).value_at(share, number.value)
}

/// The engine's track of one number's keys.
fn track(item: &Item, number: &Animated<f64>) -> Track {
    Track::new(
        number
            .keys
            .iter()
            .map(|key| {
                let [x1, y1, x2, y2] = ease_of(&key.ease);
                AnimKey {
                    at: share_of(item, key.at),
                    value: key.value,
                    ease: AnimEase::new(x1, y1, x2, y2),
                }
            })
            .collect(),
    )
}

/// An effect's knobs at their set values; a knob with keys and no value
/// has its first key's.
fn values(effect: &Effect) -> std::collections::BTreeMap<String, f64> {
    effect
        .params
        .iter()
        .filter_map(|(name, param)| {
            let value = param
                .value
                .or_else(|| param.keys.first().map(|key| key.value))?;
            Some((name.clone(), value))
        })
        .collect()
}

/// A chain as the renderer runs it: each effect this build can read, as a
/// link to its package with its keys by share of the item.
pub fn links(item: &Item, chain: &[Entry<Effect>]) -> Vec<AppliedFilter> {
    chain
        .iter()
        .filter_map(Entry::known)
        .map(|effect| link_of(effect, |at| share_of(item, at)))
        .collect()
}

/// One effect as a link, its keys placed by `share`.
pub fn link_of(effect: &Effect, share: impl Fn(Tick) -> f64) -> AppliedFilter {
    AppliedFilter {
        id: effect.package.clone(),
        params: values(effect),
        enabled: effect.enabled,
        keys: effect
            .params
            .iter()
            .filter(|(_, param)| param.is_keyed())
            .map(|(name, param)| {
                let keys = param
                    .keys
                    .iter()
                    .map(|key| {
                        let [x1, y1, x2, y2] = ease_of(&key.ease);
                        ParamKey {
                            at: share(key.at),
                            value: key.value,
                            ease: AnimEase::new(x1, y1, x2, y2),
                        }
                    })
                    .collect();
                (name.clone(), keys)
            })
            .collect(),
    }
}

/// The blend's name, as the engine reads it.
pub fn blend_name(blend: &Blend) -> &'static str {
    match blend {
        Blend::Normal | Blend::Unknown(_) => "normal",
        Blend::Multiply => "multiply",
        Blend::Screen => "screen",
        Blend::Add => "add",
        Blend::Lighten => "lighten",
        Blend::Darken => "darken",
    }
}

/// An item's entrance, exit and loop as the engine plays them; a move this
/// build does not know is left out.
pub fn motion(motion: &Motion) -> Option<EngineMotion> {
    let moving = |m: &concat_doc::model::Move| {
        Some(Moving {
            kind: EngineMove::parse(&m.name)?,
            seconds: len(m.len),
        })
    };
    let engine = EngineMotion {
        enter: motion.enter.as_ref().and_then(moving),
        exit: motion.exit.as_ref().and_then(moving),
        cycle: motion.repeat.as_ref().and_then(|l| {
            Some(Looping {
                kind: Cycle::parse(&l.name)?,
                seconds: len(l.lap),
                amount: l.amount,
            })
        }),
    };
    (!engine.is_empty()).then_some(engine)
}

/// An item's masks, top first, as the engine draws them; a mask this build
/// cannot read is left out.
pub fn masks(item: &Item) -> Vec<RidingMask> {
    item.masks
        .iter()
        .filter_map(Entry::known)
        .filter_map(|mask| riding(item, mask))
        .collect()
}

/// One mask as the engine draws it.
fn riding(item: &Item, mask: &Mask) -> Option<RidingMask> {
    let MaskSource::Shape {
        shape,
        width,
        height,
        roundness,
    } = &mask.source
    else {
        return None;
    };
    let shape = match shape {
        MaskShape::Linear => EngineShape::Linear,
        MaskShape::Mirror => EngineShape::Mirror,
        MaskShape::Circle => EngineShape::Circle,
        MaskShape::Rectangle => EngineShape::Rectangle,
        MaskShape::Heart => EngineShape::Heart,
        MaskShape::Star => EngineShape::Star,
        MaskShape::Unknown(_) => return None,
    };
    let mode = match mask.mode {
        MaskMode::Add => EngineMode::Add,
        MaskMode::Subtract => EngineMode::Subtract,
        MaskMode::Intersect => EngineMode::Intersect,
        MaskMode::None => EngineMode::None,
        MaskMode::Unknown(_) => return None,
    };
    let t = |number: &Animated<f64>| track(item, number);
    Some(RidingMask {
        base: StackedMask {
            shape: ShapeMask {
                shape,
                x: mask.x.value,
                y: mask.y.value,
                width: width.value,
                height: height.value,
                rotation: mask.rotation.value,
                roundness: roundness.value,
                feather: mask.feather.value,
                invert: mask.invert,
            },
            mode,
            opacity: mask.opacity.value,
            expand: mask.expand.value,
        },
        scale: mask.scale.value,
        tracks: MaskTracks {
            x: t(&mask.x),
            y: t(&mask.y),
            width: t(width),
            height: t(height),
            rotation: t(&mask.rotation),
            roundness: t(roundness),
            feather: t(&mask.feather),
            scale: t(&mask.scale),
            opacity: t(&mask.opacity),
            expand: t(&mask.expand),
        },
    })
}

/// A background as it is drawn: a blur and a colour as they are, a still
/// found in the bin. None for none, and for a still that is not there - a
/// background that cannot be drawn is no background, never a failed frame.
fn backdrop_of(model: &Model, background: &Background) -> Option<ExportBackdrop> {
    match background {
        Background::None | Background::Unknown(_) => None,
        Background::Blur { amount } => Some(ExportBackdrop::Blur { amount: *amount }),
        Background::Color(color) => Some(ExportBackdrop::Colour {
            rgb: [color.r, color.g, color.b],
        }),
        Background::Image(media) => model
            .media
            .get(*media)
            .filter(|item| item.kind == MediaKind::Image)
            .map(|item| ExportBackdrop::Image {
                path: item.path.clone(),
                width: item.size.map(|size| size.width.get()),
                height: item.size.map(|size| size.height.get()),
            }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use concat_doc::commands::{self, Command};
    use concat_doc::model::{MediaKind, Size};
    use concat_doc::{Document, Origin};

    fn run(document: &mut Document<Model>, command: Command) -> commands::Applied {
        let outcome = commands::run(document, &command, Origin(0)).expect("applies");
        if let Some(commit) = outcome.commit {
            *document = commit.into_document();
        }
        outcome.applied
    }

    fn video(path: &str, seconds: i64) -> Media {
        Media {
            path: path.to_owned(),
            name: path.to_owned(),
            kind: MediaKind::Video,
            length: TickLen::new(seconds * concat_doc::TICKS_PER_SECOND),
            size: Size::new(1920, 1080),
            has_sound: true,
            ..Media::default()
        }
    }

    /// A document with one timeline and a ten-second file on it at two
    /// seconds in.
    fn one_clip() -> (Document<Model>, SequenceId) {
        let mut document = Document::new();
        run(&mut document, Command::AddTimeline);
        let sequence = document.view.showing.expect("a timeline shows");
        let media = run(
            &mut document,
            Command::AddMedia {
                media: video("/a.mp4", 10),
            },
        )
        .created
        .expect("a file");
        let media: concat_doc::model::MediaId = media.typed().expect("a file id");
        run(
            &mut document,
            Command::AddClipAtFirstFree {
                media,
                start: Tick::from_whole_seconds(2).expect("a tick"),
            },
        );
        (document, sequence)
    }

    #[test]
    fn a_clip_of_a_file_flattens_in_seconds_on_the_bottom_lane() {
        let (document, sequence) = one_clip();
        let flat = clips(&document, sequence, None);
        assert_eq!(flat.len(), 1);
        let clip = &flat[0];
        assert_eq!(clip.path, "/a.mp4");
        assert!(clip.kind == ClipKind::Video);
        assert!((clip.start - 2.0).abs() < 1e-9);
        assert!((clip.duration - 10.0).abs() < 1e-9);
        assert_eq!(clip.track, 0);
        assert_eq!(clip.media_width, Some(1920));
        assert_eq!(clip.has_audio, Some(true));
        assert!((clip.speed - 1.0).abs() < 1e-9);
    }

    #[test]
    fn a_disabled_clip_is_left_out_of_the_flattened_clips_until_it_is_enabled_again() {
        let (mut document, sequence) = one_clip();
        let item = document.items.ids().next().expect("an item");
        let patch = |disabled| concat_doc::commands::ItemPatch {
            disabled: Some(disabled),
            ..Default::default()
        };
        run(
            &mut document,
            Command::UpdateClip {
                item,
                patch: patch(true),
            },
        );
        assert!(document.items.get(item).is_some_and(|clip| clip.disabled));
        assert!(clips(&document, sequence, None).is_empty());
        run(
            &mut document,
            Command::UpdateClip {
                item,
                patch: patch(false),
            },
        );
        assert_eq!(clips(&document, sequence, None).len(), 1);
    }

    #[test]
    fn a_speed_ramp_flattens_to_a_curve_by_share_of_the_clip() {
        let (mut document, sequence) = one_clip();
        let item = document.items.ids().next().expect("an item");
        run(
            &mut document,
            Command::SetClipSpeedCurve {
                item,
                curve: Some(vec![
                    concat_doc::model::SpeedPoint {
                        at: 0.0,
                        speed: 1.0,
                        slope: None,
                    },
                    concat_doc::model::SpeedPoint {
                        at: 1.0,
                        speed: 2.0,
                        slope: None,
                    },
                ]),
                ripple: false,
            },
        );
        let clip = &clips(&document, sequence, None)[0];
        assert!(!clip.speed_curve.is_empty());
        let (first, last) = (
            clip.speed_curve[0],
            clip.speed_curve[clip.speed_curve.len() - 1],
        );
        assert!(
            first.0.abs() < 1e-9 && (first.1 - 1.0).abs() < 0.05,
            "{first:?}"
        );
        assert!(
            (last.0 - 1.0).abs() < 1e-9 && (last.1 - 2.0).abs() < 0.05,
            "{last:?}"
        );
        // Ten seconds of source at a mean of one and a half: 6.67 s.
        assert!(
            (clip.duration - 10.0 / 1.5).abs() < 0.01,
            "{}",
            clip.duration
        );
        assert!((clip.speed - 1.5).abs() < 0.01);
    }

    #[test]
    fn a_compound_clip_flattens_its_sub_timeline_items() {
        let mut document = Document::new();
        run(&mut document, Command::AddTimeline);
        let sequence = document.view.showing.expect("a timeline shows");
        let lane = document
            .lanes
            .index()
            .of(sequence)
            .next()
            .expect("a lane")
            .0;
        let media: concat_doc::model::MediaId = run(
            &mut document,
            Command::AddMedia {
                media: video("/a.mp4", 2),
            },
        )
        .created
        .expect("a file")
        .typed()
        .expect("a file id");
        let mut clips_on = Vec::new();
        for start in [0, 2] {
            let id = run(
                &mut document,
                Command::AddClip {
                    media,
                    lane,
                    start: Tick::from_whole_seconds(start).expect("a tick"),
                    ripple: false,
                },
            )
            .created
            .expect("a clip")
            .typed()
            .expect("a clip id");
            clips_on.push(id);
        }
        let applied = run(
            &mut document,
            Command::MakeCompound {
                items: clips_on,
                name: Some("组合".into()),
                lane: None,
            },
        );
        let compound: ItemId = applied.created.expect("a clip").typed().expect("id");
        let flat = clips(&document, sequence, None);
        assert_eq!(flat.len(), 2, "both sub-timeline clips are exported");
        assert!((flat[0].start - 0.0).abs() < 1e-6);
        assert!((flat[1].start - 2.0).abs() < 1e-6);
        assert!((flat[0].duration - 2.0).abs() < 1e-6);
        assert_eq!(flat[0].track, flat[1].track);
        assert_eq!(
            virtual_lanes(&document, sequence),
            5,
            "four outer lanes plus one nested lane"
        );

        run(
            &mut document,
            Command::SetTrackFlag {
                lane,
                flag: concat_doc::commands::LaneFlag::Visible,
                value: false,
            },
        );
        let hidden = clips(&document, sequence, None);
        assert_eq!(hidden.len(), 2);
        assert!(
            hidden.iter().all(|clip| clip.hidden),
            "outer lane visibility reaches nested clips"
        );
        let _ = compound;
    }

    #[test]
    fn nested_compounds_flatten_recursively() {
        let mut document = Document::new();
        run(&mut document, Command::AddTimeline);
        let sequence = document.view.showing.expect("a timeline shows");
        let lane = document
            .lanes
            .index()
            .of(sequence)
            .next()
            .expect("a lane")
            .0;
        let media: concat_doc::model::MediaId = run(
            &mut document,
            Command::AddMedia {
                media: video("/a.mp4", 2),
            },
        )
        .created
        .expect("a file")
        .typed()
        .expect("a file id");
        let first = run(
            &mut document,
            Command::AddClip {
                media,
                lane,
                start: Tick::from_whole_seconds(0).expect("a tick"),
                ripple: false,
            },
        )
        .created
        .expect("a clip")
        .typed()
        .expect("a clip id");
        let second = run(
            &mut document,
            Command::AddClip {
                media,
                lane,
                start: Tick::from_whole_seconds(2).expect("a tick"),
                ripple: false,
            },
        )
        .created
        .expect("a clip")
        .typed()
        .expect("a clip id");
        let compound = run(
            &mut document,
            Command::MakeCompound {
                items: vec![first, second],
                name: None,
                lane: None,
            },
        )
        .created
        .expect("a clip")
        .typed()
        .expect("a clip id");
        let third = run(
            &mut document,
            Command::AddClip {
                media,
                lane,
                start: Tick::from_whole_seconds(4).expect("a tick"),
                ripple: false,
            },
        )
        .created
        .expect("a clip")
        .typed()
        .expect("a clip id");
        run(
            &mut document,
            Command::MakeCompound {
                items: vec![compound, third],
                name: None,
                lane: None,
            },
        );
        let flat = clips(&document, sequence, None);
        assert_eq!(flat.len(), 3, "all three leaves survive two nesting levels");
        let starts: Vec<f64> = flat.iter().map(|clip| clip.start).collect();
        assert_eq!(starts.len(), 3);
        for (got, want) in starts.iter().zip([0.0, 2.0, 4.0]) {
            assert!((got - want).abs() < 1e-6, "{got} != {want}");
        }
        assert!(flat.iter().all(|clip| (clip.duration - 2.0).abs() < 1e-6));
    }
}
