// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;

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

impl Studio {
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
        self.apply(Command::Batch { commands });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
