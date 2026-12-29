// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! Copy Attributes / Paste Attributes, after Jianying: the source clip's
//! used settings are listed in a sheet (each group and each applied effect
//! separately checkable) and pasted onto one or more targets as one undo
//! step. Keyframes can keep their times or be scaled to the target's length.

use std::collections::HashSet;

use concat_doc::commands::ItemPatch;
use concat_doc::model::{Animated, Effect, Key, Mask, MaskSource, Title};

use super::menus::{shifted_effect, shifted_mask};
use super::*;

/// One row shown in the Paste Attributes sheet.
#[derive(Clone)]
pub(crate) struct PasteSession {
    pub source: Item,
    pub targets: Vec<String>,
    pub rows: Vec<PasteAttrOption>,
    pub fit_keys: bool,
    pub has_keys: bool,
}

#[derive(Clone, Copy)]
struct KeyMap {
    source_offset: i64,
    source_len: i64,
    target_offset: i64,
    target_len: i64,
    fit: bool,
}

impl KeyMap {
    fn new(source: &Item, target: &Item, fit: bool) -> Self {
        Self {
            source_offset: source.offset.get(),
            source_len: source.len.get(),
            target_offset: target.offset.get(),
            target_len: target.len.get(),
            fit,
        }
    }

    /// Move keys from the source's content clock onto the target's. "位置不变"
    /// keeps each key's seconds from the clip start and drops keys past the
    /// target's end; fitted mode maps `0..1` of the source onto `0..1` of the target.
    fn keys<T: Clone>(&self, keys: &mut Vec<Key<T>>) {
        remap_param(keys, self);
    }

    fn target_at(&self, relative_ticks: i64) -> Tick {
        Tick::new(self.target_offset + relative_ticks)
    }
}

fn apply_map(values: &mut Animated<f64>, map: &KeyMap) {
    for key in &mut values.keys {
        let delta = (key.at.get() - map.source_offset) as f64;
        let len = map.target_len.max(1) as f64;
        let placed = if map.fit {
            delta / map.source_len.max(1) as f64 * len
        } else {
            delta
        }
        .clamp(0.0, len);
        key.at = map.target_at(placed.round() as i64);
    }
    values.keys.sort_by_key(|key| key.at);
    values.keys.dedup_by_key(|key| key.at);
}

fn remap_param<T: Clone>(keys: &mut Vec<Key<T>>, map: &KeyMap) {
    keys.retain_mut(|key| {
        let delta = (key.at.get() - map.source_offset) as f64;
        let len = map.target_len.max(1) as f64;
        let placed = if map.fit {
            delta / map.source_len.max(1) as f64 * len
        } else {
            delta
        };
        if placed < -0.5 || (!map.fit && placed > len + 0.5) {
            return false;
        }
        key.at = map.target_at(placed.clamp(0.0, len).round() as i64);
        true
    });
    keys.sort_by_key(|key| key.at);
    keys.dedup_by_key(|key| key.at);
}

fn remap_effect(effect: &Effect, map: &KeyMap) -> Effect {
    let mut out = shifted_effect(effect, TickDur::ZERO);
    for param in out.params.values_mut() {
        map.keys(&mut param.keys);
    }
    out
}

fn remap_mask(mask: &Mask, map: &KeyMap) -> Mask {
    let mut out = shifted_mask(mask, TickDur::ZERO);
    for number in [
        &mut out.x,
        &mut out.y,
        &mut out.scale,
        &mut out.rotation,
        &mut out.feather,
        &mut out.expand,
        &mut out.opacity,
    ] {
        apply_map(number, map);
    }
    if let MaskSource::Shape {
        width,
        height,
        roundness,
        ..
    } = &mut out.source
    {
        apply_map(width, map);
        apply_map(height, map);
        apply_map(roundness, map);
    }
    out
}

fn keys_in_effect(effect: &Effect) -> usize {
    effect.params.values().map(|param| param.keys.len()).sum()
}

fn mask_has_keys(mask: &Mask) -> bool {
    !mask.x.keys.is_empty()
        || !mask.y.keys.is_empty()
        || !mask.scale.keys.is_empty()
        || !mask.rotation.keys.is_empty()
        || !mask.feather.keys.is_empty()
        || !mask.expand.keys.is_empty()
        || !mask.opacity.keys.is_empty()
}

fn effect_rows(
    effects: &[Effect],
    key_prefix: &str,
    group: &str,
    label: &str,
    out: &mut Vec<PasteAttrOption>,
) {
    let catalogue = Catalogue::builtin();
    for (index, effect) in effects.iter().enumerate() {
        let package = catalogue.packages().find(|p| p.answers_to(&effect.package));
        let name = package
            .map(|p| p.manifest.effect.name.clone())
            .unwrap_or_else(|| effect.package.clone());
        let key_count = keys_in_effect(effect);
        let mut detail = if !effect.enabled {
            t("pasteAttr.disabled")
        } else {
            String::new()
        };
        if key_count > 0 {
            if !detail.is_empty() {
                detail.push_str(" · ");
            }
            detail.push_str(&tf("pasteAttr.keyCount", &[&key_count]));
        }
        out.push(PasteAttrOption {
            key: format!("{key_prefix}:{index}").into(),
            group: group.into(),
            label: format!("{label} · {name}").into(),
            fx: effect.package.as_str().into(),
            detail: detail.into(),
            checked: true,
            header: false,
        });
    }
}

fn option(key: &str, group: &str, label: &str) -> PasteAttrOption {
    PasteAttrOption {
        key: key.into(),
        group: group.into(),
        label: label.into(),
        fx: "".into(),
        detail: "".into(),
        checked: true,
        header: false,
    }
}

fn header(group: &str) -> PasteAttrOption {
    PasteAttrOption {
        key: "".into(),
        group: group.into(),
        label: group.into(),
        fx: "".into(),
        detail: "".into(),
        checked: false,
        header: true,
    }
}

fn any_target(doc: &Doc, targets: &[String], want: impl Fn(Kind) -> bool) -> bool {
    targets.iter().any(|id| {
        doc_view::parse::<ItemId>(id)
            .and_then(|item| doc_view::item(doc, item))
            .is_some_and(|item| want(doc_view::kind(doc, item)))
    })
}

fn paste_rows(doc: &Doc, source: &Item, targets: &[String]) -> (Vec<PasteAttrOption>, bool) {
    let from = doc_view::kind(doc, source);
    let mut rows = Vec::new();
    let mut has_keys = false;

    // ── picture ────────────────────────────────────────────────────────
    let visual = from.is_visual() && any_target(doc, targets, Kind::is_visual);
    if visual {
        let pic = &source.picture;
        let group = t("pasteAttr.groupPicture");
        rows.push(header(&group));
        rows.push(option("offset", &group, &t("pasteAttr.offset")));
        rows.push(option("scale", &group, &t("pasteAttr.scale")));
        rows.push(option("rotation", &group, &t("pasteAttr.rotation")));
        rows.push(option("edges", &group, &t("pasteAttr.edges")));
        rows.push(option(
            "opacity_blend",
            &group,
            &t("pasteAttr.opacityBlend"),
        ));
        rows.push(option("background", &group, &t("pasteAttr.background")));
        for value in [
            &pic.offset_x,
            &pic.offset_y,
            &pic.scale,
            &pic.stretch_x,
            &pic.stretch_y,
            &pic.rotation,
            &pic.opacity,
        ] {
            has_keys |= !value.keys.is_empty();
        }
        if pic.motion != Default::default() {
            rows.push(option("motion", &group, &t("pasteAttr.motion")));
        }
        if !doc_view::masks(&source.masks).is_empty() {
            rows.push(option("masks", &group, &t("pasteAttr.masks")));
            has_keys |= doc_view::masks(&source.masks)
                .iter()
                .any(|m| mask_has_keys(m));
        }
        if pic.cutout.is_some() && any_target(doc, targets, |k| k == Kind::Video) {
            rows.push(option("cutout", &group, &t("pasteAttr.cutout")));
        }
        if pic.stabilize.is_some() {
            rows.push(option("stabilize", &group, &t("pasteAttr.stabilize")));
        }
        let effects: Vec<Effect> = doc_view::chain(&source.effects)
            .into_iter()
            .cloned()
            .collect();
        has_keys |= effects.iter().any(|e| keys_in_effect(e) > 0);
        effect_rows(
            &effects,
            "effect",
            &group,
            &t("pasteAttr.effect"),
            &mut rows,
        );
    }

    // ── sound ──────────────────────────────────────────────────────────
    let sounds = |kind: Kind, clip: &Item| {
        kind == Kind::Audio || (kind == Kind::Video && doc_view::has_sound(doc, clip))
    };
    let sound = sounds(from, source)
        && targets.iter().any(|id| {
            doc_view::parse::<ItemId>(id)
                .and_then(|item| doc_view::item(doc, item))
                .is_some_and(|item| sounds(doc_view::kind(doc, item), item))
        });
    if sound {
        let group = t("pasteAttr.groupSound");
        rows.push(header(&group));
        rows.push(option("volume_fade", &group, &t("pasteAttr.volumeFade")));
        rows.push(option("channel", &group, &t("pasteAttr.channel")));
        has_keys |= !source.sound.volume.keys.is_empty();
        if matches!(from, Kind::Video | Kind::Audio)
            && doc_view::time_map(source).is_some()
            && targets.iter().any(|id| {
                doc_view::parse::<ItemId>(id)
                    .and_then(|item| doc_view::item(doc, item))
                    .is_some_and(|item| doc_view::time_map(item).is_some())
            })
        {
            rows.push(option("speed", &group, &t("pasteAttr.speed")));
        }
        let filters: Vec<Effect> = doc_view::chain(&source.filters)
            .into_iter()
            .cloned()
            .collect();
        has_keys |= filters.iter().any(|e| keys_in_effect(e) > 0);
        effect_rows(
            &filters,
            "filter",
            &group,
            &t("pasteAttr.filter"),
            &mut rows,
        );
    }

    // ── text / shape ───────────────────────────────────────────────────
    let title = from == Kind::Text && any_target(doc, targets, |k| k == Kind::Text);
    if title && let Some(style) = doc_view::title(source) {
        let group = t("pasteAttr.groupText");
        rows.push(header(&group));
        rows.push(option("title_style", &group, &t("pasteAttr.titleStyle")));
        if style.animator.is_some() {
            rows.push(option("title_anim", &group, &t("pasteAttr.titleAnim")));
        }
    }
    let shape = from == Kind::Shape && any_target(doc, targets, |k| k == Kind::Shape);
    if shape && doc_view::shape(source).is_some() {
        let group = t("pasteAttr.groupShape");
        rows.push(header(&group));
        rows.push(option("shape", &group, &t("pasteAttr.shape")));
    }

    (rows, has_keys)
}

/// Build the commands for one target from the checked rows of `session`.
fn selected_commands(
    doc: &Doc,
    source: &Item,
    item: ItemId,
    target: &Item,
    ripple: bool,
    session: &PasteSession,
) -> Vec<Command> {
    let on = |key: &str| {
        session
            .rows
            .iter()
            .any(|row| !row.header && row.key == key && row.checked)
    };
    let map = KeyMap::new(source, target, session.fit_keys);
    let (from, to) = (doc_view::kind(doc, source), doc_view::kind(doc, target));
    let mut edits = Vec::new();
    let mut patch = ItemPatch::default();

    if from.is_visual() && to.is_visual() {
        let pic = &source.picture;
        let mut transform = Command::SetClipTransform {
            item,
            offset_x: None,
            offset_y: None,
            rotation: None,
            scale: None,
            stretch_x: None,
            stretch_y: None,
        };
        let mut offset = false;
        let mut scale = false;
        let mut rotation = false;
        if let Command::SetClipTransform {
            offset_x,
            offset_y,
            rotation: rot,
            scale: sc,
            stretch_x,
            stretch_y,
            ..
        } = &mut transform
        {
            if on("offset") {
                *offset_x = Some(pic.offset_x.value);
                *offset_y = Some(pic.offset_y.value);
                offset = true;
            }
            if on("scale") {
                *sc = Some(pic.scale.value);
                *stretch_x = Some(pic.stretch_x.value);
                *stretch_y = Some(pic.stretch_y.value);
                scale = true;
            }
            if on("rotation") {
                *rot = Some(pic.rotation.value);
                rotation = true;
            }
        }
        let any_transform = offset || scale || rotation;
        if any_transform {
            edits.push(transform);
        }
        for (enabled, property) in [
            (offset, KeyProperty::OffsetX),
            (offset, KeyProperty::OffsetY),
            (scale, KeyProperty::Scale),
            (scale, KeyProperty::StretchX),
            (scale, KeyProperty::StretchY),
            (rotation, KeyProperty::Rotation),
        ] {
            if enabled {
                replace_keys(&mut edits, item, property, source, map);
            }
        }
        if on("edges") {
            patch.flip_h = Some(pic.flip_h);
            patch.flip_v = Some(pic.flip_v);
            patch.crop = Some(pic.crop);
        }
        if on("opacity_blend") {
            patch.opacity = Some(pic.opacity.value);
            patch.blend = Some(pic.blend.clone());
            replace_keys(&mut edits, item, KeyProperty::Opacity, source, map);
        }
        if on("background") {
            patch.background = Some(pic.background.clone());
        }
        if on("motion") {
            patch.motion = Some(pic.motion.clone());
        }
        if on("masks") {
            patch.masks = Some(
                doc_view::masks(&source.masks)
                    .into_iter()
                    .map(|mask| remap_mask(mask, &map))
                    .collect(),
            );
        }
        if on("cutout") && pic.cutout != target.picture.cutout {
            edits.push(Command::SetClipCutout {
                item,
                cutout: pic.cutout.clone(),
            });
        }
        if on("stabilize") && pic.stabilize != target.picture.stabilize {
            edits.push(Command::SetClipStabilize {
                item,
                stabilize: pic.stabilize.clone(),
            });
        }
        let effects: Vec<_> = doc_view::chain(&source.effects).into_iter().collect();
        let picked: Vec<Effect> = effects
            .iter()
            .enumerate()
            .filter(|(index, _)| on(&format!("effect:{index}")))
            .map(|(_, effect)| remap_effect(effect, &map))
            .collect();
        if !picked.is_empty() {
            patch.effects = Some(picked);
        }
    }

    let sounds = |kind: Kind, clip: &Item| {
        kind == Kind::Audio || (kind == Kind::Video && doc_view::has_sound(doc, clip))
    };
    if sounds(from, source) && sounds(to, target) {
        let sound = &source.sound;
        if on("volume_fade") {
            patch.volume = Some(sound.volume.value);
            patch.fade_in = Some(sound.fade_in);
            patch.fade_out = Some(sound.fade_out);
            replace_keys(&mut edits, item, KeyProperty::Volume, source, map);
        }
        if on("channel") {
            patch.keep_pitch = Some(sound.keep_pitch);
            patch.channel_mix = Some(sound.channel_mix.clone());
            if sound.voice != target.sound.voice {
                edits.push(Command::SetClipVoice {
                    item,
                    voice: sound.voice.clone(),
                });
            }
        }
        let filters: Vec<_> = doc_view::chain(&source.filters).into_iter().collect();
        let picked: Vec<Effect> = filters
            .iter()
            .enumerate()
            .filter(|(index, _)| on(&format!("filter:{index}")))
            .map(|(_, effect)| remap_effect(effect, &map))
            .collect();
        if !picked.is_empty() {
            patch.filters = Some(picked);
        }
    }

    if let (Some(style), Some(own)) = (doc_view::title(source), doc_view::title(target)) {
        let style_on = on("title_style");
        let anim_on = on("title_anim");
        if style_on || anim_on {
            let mut title = if style_on {
                Title {
                    content: own.content.clone(),
                    runs: own.runs.clone(),
                    words: own.words.clone(),
                    word_looks: own.word_looks.clone(),
                    ..style.clone()
                }
            } else {
                own.clone()
            };
            if anim_on {
                title.animator = style.animator.clone();
            } else if style_on {
                title.animator = own.animator.clone();
            }
            patch.title = Some(title);
        }
    }
    if on("shape")
        && let (Some(shape), Some(_)) = (doc_view::shape(source), doc_view::shape(target))
    {
        patch.shape = Some(shape.clone());
    }
    if patch != ItemPatch::default() {
        edits.push(Command::UpdateClip { item, patch });
    }
    if on("speed") && doc_view::time_map(source).is_some() && doc_view::time_map(target).is_some() {
        edits.extend(chains::speed_commands(item, target, source, ripple));
    }
    edits
}

fn replace_keys(
    edits: &mut Vec<Command>,
    item: ItemId,
    property: KeyProperty,
    source: &Item,
    map: KeyMap,
) {
    edits.push(Command::ClearClipKeys { item, property });
    let source_keys = &doc_view::animated(source, property).keys;
    if source_keys.is_empty() {
        return;
    }
    let original = source.offset.get();
    let len = map.source_len.max(1) as f64;
    let target_len = map.target_len.max(1) as f64;
    let mut keys = source_keys.clone();
    keys.retain_mut(|key| {
        let delta = (key.at.get() - original) as f64;
        let placed = if map.fit {
            delta / len * target_len
        } else {
            delta
        };
        if placed < -0.5 || (!map.fit && placed > target_len + 0.5) {
            return false;
        }
        key.at = map.target_at(placed.clamp(0.0, target_len).round() as i64);
        true
    });
    keys.sort_by_key(|key| key.at);
    keys.dedup_by_key(|key| key.at);
    for key in keys {
        edits.push(Command::SetClipKey {
            item,
            property,
            at: key.at,
            value: key.value,
            ease: key.ease,
        });
    }
}

struct PasteStats {
    pasted: usize,
    locked: usize,
    incompatible: usize,
    unchanged: usize,
}

/// Work out what one Paste Attributes transaction would change, target by
/// target, against a growing copy of the document. A target counts only if
/// its whole command batch commits; locked, incompatible and no-change
/// targets are counted separately for the feedback message.
fn plan_paste(
    doc: &Document<concat_doc::model::Model>,
    session: &PasteSession,
    ripple: bool,
    locked_lane: impl Fn(concat_doc::model::LaneId) -> bool,
) -> (Vec<Command>, PasteStats) {
    let mut current = doc.clone();
    let mut commands = Vec::new();
    let mut stats = PasteStats {
        pasted: 0,
        locked: 0,
        incompatible: 0,
        unchanged: 0,
    };
    for id in &session.targets {
        let Some(item) = doc_view::parse::<ItemId>(id) else {
            stats.incompatible += 1;
            continue;
        };
        let Some(target) = doc_view::item(&current, item).cloned() else {
            stats.incompatible += 1;
            continue;
        };
        if locked_lane(target.lane) {
            stats.locked += 1;
            continue;
        }
        let edits = selected_commands(&current, &session.source, item, &target, ripple, session);
        if edits.is_empty() {
            stats.incompatible += 1;
            continue;
        }
        match concat_doc::commands::run(
            &current,
            &Command::Batch {
                commands: edits.clone(),
            },
            concat_doc::Origin(0),
        ) {
            Ok(outcome) => {
                if let Some(commit) = outcome.commit {
                    current = commit.into_document();
                    commands.extend(edits);
                    stats.pasted += 1;
                } else {
                    stats.unchanged += 1;
                }
            }
            Err(_) => {
                stats.incompatible += 1;
            }
        }
    }
    (commands, stats)
}

/// What a paste of `source`'s settings does to `target`, as edits of
/// `item` — the original whole-settings helper kept for callers and tests.
pub(super) fn settings_commands(
    doc: &Doc,
    source: &Item,
    item: ItemId,
    target: &Item,
    ripple: bool,
) -> Vec<Command> {
    let mut rows = vec![
        option("offset", "", ""),
        option("scale", "", ""),
        option("rotation", "", ""),
        option("edges", "", ""),
        option("opacity_blend", "", ""),
        option("background", "", ""),
        option("motion", "", ""),
        option("masks", "", ""),
        option("cutout", "", ""),
        option("stabilize", "", ""),
        option("volume_fade", "", ""),
        option("channel", "", ""),
        option("speed", "", ""),
    ];
    let effects: Vec<_> = doc_view::chain(&source.effects)
        .into_iter()
        .enumerate()
        .collect();
    for (index, _) in &effects {
        rows.push(option(&format!("effect:{index}"), "", ""));
    }
    let filters: Vec<_> = doc_view::chain(&source.filters)
        .into_iter()
        .enumerate()
        .collect();
    for (index, _) in &filters {
        rows.push(option(&format!("filter:{index}"), "", ""));
    }
    rows.push(option("title_style", "", ""));
    if doc_view::title(source).is_some_and(|t| t.animator.is_some()) {
        rows.push(option("title_anim", "", ""));
    }
    rows.push(option("shape", "", ""));
    let session = PasteSession {
        source: source.clone(),
        targets: Vec::new(),
        rows,
        fit_keys: true,
        has_keys: false,
    };
    selected_commands(doc, source, item, target, ripple, &session)
}

impl Studio {
    /// Copy Attributes: the clip as it is, for Paste Attributes to offer.
    pub fn copy_settings(&mut self, id: &str) {
        self.flush_commit();
        let Some(clip) = self.clip(id).cloned() else {
            return;
        };
        self.settings_held = Some(clip);
        self.notify(&t("studio.settingsCopied"), false);
    }

    /// Open the Paste Attributes sheet for the asked clip, or for the whole
    /// selection when the asked clip is in it.
    pub fn paste_settings(&mut self, on: Option<&str>) {
        self.flush_commit();
        let Some(source) = self.settings_held.clone() else {
            self.notify(&t("pasteAttr.nothingCopied"), true);
            return;
        };
        let raw_targets: Vec<String> = match on {
            Some(id) if !self.selection.iter().any(|held| held == id) => vec![id.to_owned()],
            _ => self.selection.clone(),
        };
        // Keep the original targets for the confirmation statistics: locked
        // clips must be counted as skipped, not silently dropped before
        // `plan_paste` sees them. Duplicate ids count once.
        let mut seen = HashSet::new();
        let targets: Vec<String> = raw_targets
            .into_iter()
            .filter(|id| seen.insert(id.clone()))
            .collect();
        let doc = self.doc().clone();
        // Options and compatibility come only from editable clips (present
        // and on an unlocked lane). A locked clip is still kept in the
        // session above so confirmation reports it as locked; if nothing is
        // editable there is no sheet to open.
        let editable: Vec<String> = targets
            .iter()
            .filter(|id| {
                doc_view::parse::<ItemId>(id)
                    .and_then(|item| doc_view::item(&doc, item))
                    .is_some_and(|clip| !self.lane_locked(clip.lane))
            })
            .cloned()
            .collect();
        if editable.is_empty() {
            self.notify(&t("studio.settingsNothingToPaste"), false);
            return;
        }
        let (rows, has_keys) = paste_rows(&doc, &source, &editable);
        let option_count = rows.iter().filter(|row| !row.header).count();
        if option_count == 0 {
            self.notify(&t("studio.settingsNothingToPaste"), false);
            return;
        }
        self.paste_session = Some(PasteSession {
            source,
            targets,
            rows,
            fit_keys: false,
            has_keys,
        });
    }

    pub fn paste_attr_toggle(&mut self, key: &str) {
        if let Some(session) = self.paste_session.as_mut()
            && let Some(row) = session.rows.iter_mut().find(|row| row.key == key)
        {
            row.checked = !row.checked;
        }
    }

    pub fn paste_attr_all(&mut self, on: bool) {
        if let Some(session) = self.paste_session.as_mut() {
            for row in &mut session.rows {
                if !row.header {
                    row.checked = on;
                }
            }
        }
    }

    pub fn paste_attr_retime(&mut self, on: bool) {
        if let Some(session) = self.paste_session.as_mut() {
            session.fit_keys = on;
        }
    }

    pub fn paste_attr_cancel(&mut self) {
        self.paste_session = None;
    }

    pub fn paste_attr_confirm(&mut self) {
        self.flush_commit();
        let Some(session) = self.paste_session.take() else {
            return;
        };
        let ripple = self.prefs.magnetic;
        let doc = self.document.clone();
        let (commands, stats) = plan_paste(&doc, &session, ripple, |lane| self.lane_locked(lane));
        let PasteStats {
            pasted,
            locked,
            incompatible,
            unchanged,
        } = stats;
        let skipped = locked + incompatible + unchanged;
        if commands.is_empty() {
            let said = tf(
                "studio.settingsPasteSkipped",
                &[
                    &"0",
                    &locked.to_string(),
                    &incompatible.to_string(),
                    &unchanged.to_string(),
                ],
            );
            self.notify(&said, true);
            self.paste_session = Some(session);
            return;
        }
        match self.apply_result(Command::Batch { commands }) {
            super::edit::EditOutcome::Committed(_) => {
                let said = if skipped == 0 {
                    if pasted == 1 {
                        t("studio.settingsPastedOne")
                    } else {
                        tf("studio.settingsPasted", &[&pasted.to_string()])
                    }
                } else {
                    tf(
                        "studio.settingsPasteSkipped",
                        &[
                            &pasted.to_string(),
                            &locked.to_string(),
                            &incompatible.to_string(),
                            &unchanged.to_string(),
                        ],
                    )
                };
                self.notify(&said, false);
            }
            super::edit::EditOutcome::Unchanged(_) => {
                let said = tf(
                    "studio.settingsPasteSkipped",
                    &[
                        &"0",
                        &locked.to_string(),
                        &incompatible.to_string(),
                        &unchanged.to_string(),
                    ],
                );
                self.notify(&said, true);
                self.paste_session = Some(session);
            }
            super::edit::EditOutcome::Refused(error) => {
                self.notify(&tf("studio.settingsPasteFailed", &[&error]), true);
                self.paste_session = Some(session);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use concat_doc::commands::{Command, ItemPatch, speed_from_decimal};
    use concat_doc::model::{Item, ItemId, MediaKind};

    use super::{
        PasteSession, PasteStats, paste_rows, plan_paste, selected_commands, settings_commands,
    };
    use crate::doc_view::{self, bench::Bench};

    fn clip(bench: &Bench, id: ItemId) -> Item {
        doc_view::item(bench.doc(), id)
            .expect("on the timeline")
            .clone()
    }

    fn paste(bench: &mut Bench, source: ItemId, target: ItemId) {
        let (from, to) = (clip(bench, source), clip(bench, target));
        let commands = settings_commands(bench.doc(), &from, target, &to, false);
        bench.apply(&Command::Batch { commands });
    }

    /// A video's look, sound and pace onto another video; its own file,
    /// name and start stay its own.
    #[test]
    fn a_video_takes_another_videos_look_sound_and_pace() {
        let mut bench = Bench::new();
        let lane = bench.main_lane();
        let (a, b) = (
            bench.add_media("a.mov", MediaKind::Video, 10.0),
            bench.add_media("b.mov", MediaKind::Video, 10.0),
        );
        let source = bench.add_clip(a, lane, 0.0);
        let target = bench.add_clip(b, lane, 20.0);
        bench.apply(&Command::SetClipTransform {
            item: source,
            offset_x: Some(0.25),
            offset_y: None,
            rotation: Some(12.0),
            scale: Some(1.5),
            stretch_x: None,
            stretch_y: None,
        });
        bench.apply(&Command::UpdateClip {
            item: source,
            patch: ItemPatch {
                opacity: Some(0.5),
                volume: Some(0.25),
                flip_h: Some(true),
                ..ItemPatch::default()
            },
        });
        bench.apply(&Command::SetClipSpeed {
            item: source,
            speed: speed_from_decimal(2.0).expect("a speed"),
            ripple: false,
        });
        let before = clip(&bench, target);
        paste(&mut bench, source, target);
        let after = clip(&bench, target);
        assert_eq!(after.picture.scale.value, 1.5);
        assert_eq!(after.picture.rotation.value, 12.0);
        assert_eq!(after.picture.offset_x.value, 0.25);
        assert_eq!(after.picture.opacity.value, 0.5);
        assert!(after.picture.flip_h);
        assert_eq!(after.sound.volume.value, 0.25);
        assert!((doc_view::len_s(&after) - 5.0).abs() < 1e-6, "at 2x");
        assert_eq!(after.name, before.name);
        assert_eq!(after.start, before.start);
        assert_eq!(doc_view::media_id(&after), doc_view::media_id(&before));
    }

    #[test]
    fn selective_paste_only_applies_checked_groups_and_effects() {
        let mut bench = Bench::new();
        let lane = bench.main_lane();
        let (a, b) = (
            bench.add_media("a.mov", MediaKind::Video, 10.0),
            bench.add_media("b.mov", MediaKind::Video, 10.0),
        );
        let source = bench.add_clip(a, lane, 0.0);
        let target = bench.add_clip(b, lane, 20.0);
        bench.apply(&Command::SetClipTransform {
            item: source,
            offset_x: Some(0.3),
            offset_y: None,
            rotation: Some(20.0),
            scale: Some(1.8),
            stretch_x: None,
            stretch_y: None,
        });
        bench.apply(&Command::UpdateClip {
            item: source,
            patch: ItemPatch {
                effects: Some(vec![doc_view::new_effect("concat.gaussian-blur")]),
                ..ItemPatch::default()
            },
        });
        let source_clip = clip(&bench, source);
        let target_clip = clip(&bench, target);
        let (rows, _) = paste_rows(bench.doc(), &source_clip, &[target.to_string()]);
        let mut session = PasteSession {
            source: source_clip,
            targets: vec![target.to_string()],
            rows,
            fit_keys: false,
            has_keys: false,
        };
        // Leave only rotation checked: no scale/effects should reach target.
        for row in &mut session.rows {
            if !row.header {
                row.checked = row.key == "rotation";
            }
        }
        let commands = selected_commands(
            bench.doc(),
            &session.source,
            target,
            &target_clip,
            false,
            &session,
        );
        bench.apply(&Command::Batch { commands });
        let after = clip(&bench, target);
        assert_eq!(after.picture.rotation.value, 20.0);
        assert_eq!(after.picture.scale.value, 1.0);
        assert_eq!(after.picture.offset_x.value, 0.0);
        assert!(
            after.effects.is_empty(),
            "unchecked effect must not be pasted"
        );
        let _ = source_clip;
    }

    /// Sound onto sound, picture nowhere: a recording takes a video's
    /// volume and nothing of its picture; a still takes the picture and
    /// no sound, and no pace, having none.
    #[test]
    fn each_clip_takes_only_what_it_has() {
        let mut bench = Bench::new();
        let lane = bench.main_lane();
        let video = bench.add_media("a.mov", MediaKind::Video, 10.0);
        let voice = bench.add_media("v.wav", MediaKind::Audio, 10.0);
        let still = bench.add_media("s.png", MediaKind::Image, 0.0);
        let source = bench.add_clip(video, lane, 0.0);
        let sound = bench.add_clip(voice, bench.lane(1), 0.0);
        let picture = bench.add_clip(still, lane, 20.0);
        bench.apply(&Command::SetClipTransform {
            item: source,
            offset_x: None,
            offset_y: None,
            rotation: None,
            scale: Some(2.0),
            stretch_x: None,
            stretch_y: None,
        });
        bench.apply(&Command::UpdateClip {
            item: source,
            patch: ItemPatch {
                volume: Some(0.5),
                ..ItemPatch::default()
            },
        });
        let (from, to) = (clip(&bench, source), clip(&bench, sound));
        let commands = settings_commands(bench.doc(), &from, sound, &to, false);
        assert!(
            commands
                .iter()
                .all(|command| !matches!(command, Command::SetClipTransform { .. })),
            "no picture for a recording"
        );
        paste(&mut bench, source, sound);
        assert_eq!(clip(&bench, sound).sound.volume.value, 0.5);

        paste(&mut bench, source, picture);
        let still_after = clip(&bench, picture);
        assert_eq!(still_after.picture.scale.value, 2.0);
    }

    #[test]
    fn paste_counts_changed_target_clips_and_reports_skipped_ones() {
        let mut bench = Bench::new();
        let lane = bench.main_lane();
        let video = bench.add_media("a.mov", MediaKind::Video, 10.0);
        let source = bench.add_clip(video, lane, 0.0);
        let same = bench.add_clip(video, lane, 10.0);
        let changed = bench.add_clip(video, lane, 20.0);
        let lock_lane = bench.lane(2);
        let locked = bench.add_clip(video, lock_lane, 0.0);
        let audio_lane = bench.lane(1);
        let voice = bench.add_media("v.wav", MediaKind::Audio, 10.0);
        let audio = bench.add_clip(voice, audio_lane, 0.0);
        bench.apply(&Command::SetClipTransform {
            item: source,
            offset_x: None,
            offset_y: None,
            rotation: Some(12.0),
            scale: Some(1.5),
            stretch_x: None,
            stretch_y: None,
        });
        for id in [same, changed, locked] {
            bench.apply(&Command::SetClipTransform {
                item: id,
                offset_x: None,
                offset_y: None,
                rotation: Some(12.0),
                scale: Some(1.5),
                stretch_x: None,
                stretch_y: None,
            });
        }
        // 只改 rotation，并让目标里出现可改的、值相同的、锁定的和不兼容的片段。
        bench.apply(&Command::SetClipTransform {
            item: changed,
            offset_x: None,
            offset_y: None,
            rotation: Some(0.0),
            scale: Some(1.5),
            stretch_x: None,
            stretch_y: None,
        });
        let source_clip = clip(&bench, source);
        let targets: Vec<String> = [same, changed, locked, audio]
            .iter()
            .map(ToString::to_string)
            .collect();
        let (rows, _) = paste_rows(bench.doc(), &source_clip, &targets);
        let mut session = PasteSession {
            source: source_clip.clone(),
            targets: targets.clone(),
            rows,
            fit_keys: false,
            has_keys: false,
        };
        for row in &mut session.rows {
            if !row.header {
                row.checked = row.key == "rotation";
            }
        }
        let locked_lane = bench.doc().items.get(locked).expect("locked target").lane;
        let (commands, stats) =
            plan_paste(&bench.document, &session, false, |lane| lane == locked_lane);
        assert!(!commands.is_empty(), "changed target produces commands");
        let PasteStats {
            pasted,
            locked: locked_count,
            incompatible,
            unchanged,
        } = stats;
        assert_eq!(pasted, 1, "only the changed compatible target counts");
        assert_eq!(locked_count, 1);
        assert_eq!(incompatible, 1, "audio target cannot take picture rotation");
        assert_eq!(unchanged, 1, "target already at 12° needs no edit");
        session.fit_keys = false;
        let _ = session;
    }
}
