// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use concat_doc::model::Effect;

fn bake(
    id: ItemId,
    clip: &Item,
    channel: i32,
    knobs: [f32; 5],
) -> Result<Vec<Command>, &'static str> {
    let [mass, stiffness, damping, duration, amount] = knobs.map(f64::from);
    if !(0.1..=5.).contains(&mass)
        || !(10.0..=500.).contains(&stiffness)
        || !(1.0..=80.).contains(&damping)
        || !(0.1..=5.).contains(&duration)
        || !(-100.0..=100.).contains(&amount)
        || amount.abs() < 0.01
    {
        return Err("请检查弹簧参数，幅度不能为零");
    }
    let property = match channel {
        0 => KeyProperty::Scale,
        1 => KeyProperty::OffsetX,
        2 => KeyProperty::OffsetY,
        3 => KeyProperty::Rotation,
        _ => return Err("请选择属性"),
    };
    let held = doc_view::animated(clip, property);
    if !held.keys.is_empty() {
        return Err("该属性已有关键帧，请换属性或先清除旧关键帧");
    }
    let base = held.value;
    let delta = match channel {
        0 => -base * amount * 0.009,
        3 => amount * 0.9,
        _ => amount * 0.005,
    };
    let span = (duration / doc_view::len_s(clip)).min(1.);
    let mut keys = Vec::new();
    for i in 0..=48 {
        let t = f64::from(i) / 48.;
        let response = concat_core::motion::spring_response(t, mass, stiffness, damping);
        let value = if i == 48 {
            base
        } else {
            base + delta * (1. - response)
        };
        if !value.is_finite() || (channel == 0 && !(0.01..=100.).contains(&value)) {
            return Err("幅度过大，请减小幅度");
        }
        keys.push(Command::SetClipKey {
            item: id,
            property,
            at: doc_view::at_share(clip, t * span),
            value,
            ease: model::Ease::LINEAR,
        });
    }
    Ok(keys)
}

fn is_focus_blur(effect: &Effect) -> bool {
    effect.package == "concat.gaussian-blur"
}

fn focus_patch(item: &Item, reveal: bool) -> Option<ItemPatch> {
    let mut effects = item
        .effects
        .iter()
        .map(|e| e.known().cloned())
        .collect::<Option<Vec<_>>>()?;
    let package = "concat.gaussian-blur";
    if effects.iter().any(|e| e.package == package) {
        return None;
    }
    let mut effect = doc_view::new_effect(package);
    let (a, b) = if reveal { (22., 1.) } else { (1., 22.) };
    doc_view::set_param(&mut effect, "radius", a);
    for (t, value) in [(0., a), (0.15, a), (0.85, b), (1., b)] {
        doc_view::set_param_key(
            &mut effect,
            "radius",
            doc_view::at_share(item, t),
            value,
            doc_view::ease_of([0.42, 0., 0.58, 1.]),
        );
    }
    effects.push(effect);
    Some(ItemPatch {
        effects: Some(effects),
        ..Default::default()
    })
}

impl Studio {
    pub(crate) fn focus_pull(&mut self, reveal: bool) {
        let ids = self.selected_ids();
        if ids.is_empty() {
            self.notify("请选择视频、图片或形状", true);
            return;
        }
        let mut commands = Vec::new();
        for id in ids {
            let Some(item) = doc_view::item(self.committed(), id) else {
                return;
            };
            if self.lane_locked(item.lane)
                || !matches!(self.kind(item), Kind::Video | Kind::Image | Kind::Shape)
            {
                self.notify("只能对未锁定的画面素材转焦", true);
                return;
            }
            let Some(patch) = focus_patch(item, reveal) else {
                self.notify("已有模糊或不兼容效果，未覆盖原效果", true);
                return;
            };
            commands.push(Command::UpdateClip { item: id, patch });
        }
        self.apply(Command::Batch { commands });
    }
    pub(crate) fn spring_keys(&mut self, channel: i32, knobs: [f32; 5]) {
        let ids = self.selected_ids();
        if ids.is_empty() {
            self.notify("请先选择画面或文字", true);
            return;
        }
        let mut commands = Vec::new();
        for id in ids {
            let Some(item) = doc_view::item(self.committed(), id) else {
                return;
            };
            if self.lane_locked(item.lane)
                || !matches!(
                    self.kind(item),
                    Kind::Video | Kind::Image | Kind::Text | Kind::Shape
                )
            {
                self.notify("请选择未锁定的视频、图片或文字", true);
                return;
            }
            match bake(id, item, channel, knobs) {
                Ok(keys) => commands.extend(keys),
                Err(msg) => {
                    self.notify(msg, true);
                    return;
                }
            }
        }
        if self.composer_trial.is_some() {
            self.stop_composer_preview();
        }
        self.apply(Command::Batch { commands });
    }

    /// Clear the rack-focus blur added by 由虚转实 / 由实转虚 on the selected
    /// picture clips, as one undo step.
    pub(crate) fn focus_clear(&mut self) {
        let ids = self.selected_ids();
        if ids.is_empty() {
            self.notify(&t("composer.focusClearNone"), true);
            return;
        }
        let mut commands = Vec::new();
        for id in ids {
            let Some(item) = doc_view::item(self.committed(), id) else {
                continue;
            };
            if self.lane_locked(item.lane) {
                continue;
            }
            let known = doc_view::chain(&item.effects);
            if known.len() != item.effects.len() {
                continue;
            }
            let chain: Vec<Effect> = known
                .into_iter()
                .filter(|effect| !is_focus_blur(effect))
                .cloned()
                .collect();
            if chain.len() == item.effects.len() {
                continue;
            }
            commands.push(Command::UpdateClip {
                item: id,
                patch: ItemPatch {
                    effects: Some(chain),
                    ..Default::default()
                },
            });
        }
        if commands.is_empty() {
            self.notify(&t("composer.focusClearNone"), true);
            return;
        }
        self.apply(Command::Batch { commands });
        self.notify(&t("composer.focusCleared"), false);
    }

    /// Preview the spring on the selected clip in the monitor without
    /// writing any keyframes: a scratch document is flattened with the
    /// same commands the apply button would run.
    pub(crate) fn preview_spring(&mut self, channel: i32, knobs: [f32; 5]) {
        let Some(id) = self.sole_selection() else {
            self.notify(&t("composer.previewNeedsOne"), true);
            return;
        };
        let Some(item) = self.clip(id.as_str()) else {
            return;
        };
        if self.lane_locked(item.lane)
            || !matches!(
                self.kind(item),
                Kind::Video | Kind::Image | Kind::Text | Kind::Shape
            )
        {
            self.notify(&t("composer.previewNeedsOne"), true);
            return;
        }
        let Some(item_id) = doc_view::parse::<ItemId>(&id) else {
            return;
        };
        let start = doc_view::start_s(item) as f32;
        let duration = doc_view::len_s(item) as f32;
        match bake(item_id, item, channel, knobs) {
            Ok(commands) => {
                if self.start_scratch_trial(
                    id,
                    2000 + channel.max(0) as usize,
                    commands,
                    start,
                    start + duration.min(6.0),
                ) {
                    self.notify(&t("composer.previewing"), false);
                }
            }
            Err(msg) => self.notify(msg, true),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rack_focus_uses_editable_keys_and_leaves_existing_blur_alone() {
        let mut b = doc_view::bench::Bench::new();
        let m = b.add_media("test.mp4", model::MediaKind::Video, 2.);
        let id = b.add_clip(m, b.main_lane(), 0.);
        for reveal in [true, false] {
            let patch = focus_patch(doc_view::item(b.doc(), id).unwrap(), reveal).unwrap();
            let (doc, _) =
                concat_doc::commands::made(&b.document, &Command::UpdateClip { item: id, patch })
                    .unwrap();
            let item = doc_view::item(&doc, id).unwrap();
            let effect = item.effects[0].known().unwrap();
            let keys = &effect.params["radius"].keys;
            assert_eq!(keys.len(), 4);
            assert_eq!(keys[0].value > keys[3].value, reveal);
            assert!(focus_patch(item, reveal).is_none());
        }
    }
    #[test]
    fn spring_bakes_to_editable_keys_without_overwriting_existing_curves() {
        let mut b = doc_view::bench::Bench::new();
        let m = b.add_media("test.mp4", model::MediaKind::Video, 0.5);
        let id = b.add_clip(m, b.main_lane(), 0.);
        let knobs = [1., 160., 10., 1., 60.];
        for ch in 0..4 {
            let original = doc_view::item(b.doc(), id).unwrap();
            let commands = bake(id, original, ch, knobs).unwrap();
            let (out, _) =
                concat_doc::commands::made(&b.document, &Command::Batch { commands }).unwrap();
            let item = doc_view::item(&out, id).unwrap();
            let prop = [
                KeyProperty::Scale,
                KeyProperty::OffsetX,
                KeyProperty::OffsetY,
                KeyProperty::Rotation,
            ][ch as usize];
            let held = doc_view::animated(item, prop);
            assert_eq!(held.keys.len(), 49);
            assert_eq!(
                held.keys.last().unwrap().value,
                doc_view::animated(original, prop).value
            );
            assert!(bake(id, item, ch, knobs).is_err());
        }
    }
}
