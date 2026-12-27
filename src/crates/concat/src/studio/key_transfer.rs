// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;

#[derive(Clone, Debug)]
pub(super) struct Transfer(Vec<(KeyProperty, f64, f64, model::Ease)>);

impl Transfer {
    fn capture(item: &Item) -> Self {
        let mut keys = Vec::new();
        for prop in doc_view::KEY_PROPERTIES {
            if prop == KeyProperty::Volume {
                continue;
            }
            for k in &doc_view::animated(item, prop).keys {
                keys.push((
                    prop,
                    doc_view::share_of(item, k.at),
                    k.value,
                    k.ease.clone(),
                ));
            }
        }
        Self(keys)
    }
    fn paste(&self, id: ItemId, item: &Item) -> Result<Vec<Command>, &'static str> {
        let mut commands = Vec::new();
        let mut last = None;
        for &(property, share, value, ref ease) in &self.0 {
            if doc_view::animated(item, property).is_keyed() {
                return Err("目标属性已有关键帧，未覆盖");
            }
            let at = doc_view::at_share(item, share);
            if last == Some((property, at)) {
                return Err("目标片段太短，关键帧会重叠");
            }
            last = Some((property, at));
            commands.push(Command::SetClipKey {
                item: id,
                property,
                at,
                value,
                ease: ease.clone(),
            });
        }
        Ok(commands)
    }
}
impl Studio {
    pub(crate) fn transfer_keys(&mut self, paste: bool) {
        let ids = self.selected_ids();
        if ids.is_empty() || (!paste && ids.len() != 1) {
            self.notify("复制时选择一个片段，粘贴时选择目标片段", true);
            return;
        }
        let mut commands = Vec::new();
        for id in ids {
            let Some(item) = doc_view::item(self.committed(), id) else {
                return;
            };
            if !matches!(
                self.kind(item),
                Kind::Video | Kind::Image | Kind::Shape | Kind::Text
            ) || (paste && self.lane_locked(item.lane))
            {
                self.notify("请选择未锁定的画面或文字", true);
                return;
            }
            if !paste {
                let data = Transfer::capture(item);
                if data.0.is_empty() {
                    self.notify("没有变换或透明度关键帧", true);
                    return;
                }
                self.key_transfer = Some(data);
                self.notify("已复制变换及透明度关键帧", false);
                return;
            }
            let Some(data) = &self.key_transfer else {
                self.notify("请先复制关键帧", true);
                return;
            };
            match data.paste(id, item) {
                Ok(v) => commands.extend(v),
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
    fn scales_time_and_protects_existing_animation() {
        let mut b = doc_view::bench::Bench::new();
        let m = b.add_media("a.mp4", model::MediaKind::Video, 2.);
        let a = b.add_clip(m, b.main_lane(), 0.);
        let m = b.add_media("b.mp4", model::MediaKind::Video, 4.);
        let z = b.add_clip(m, b.main_lane(), 2.);
        let src = doc_view::item(b.doc(), a).unwrap();
        let (doc, _) = concat_doc::commands::made(
            &b.document,
            &Command::SetClipKey {
                item: a,
                property: KeyProperty::Scale,
                at: doc_view::at_share(src, 0.5),
                value: 1.5,
                ease: model::Ease::LINEAR,
            },
        )
        .unwrap();
        let src = doc_view::item(&doc, a).unwrap();
        let data = Transfer::capture(src);
        assert!(data.paste(a, src).is_err());
        let dst = doc_view::item(&doc, z).unwrap();
        let commands = data.paste(z, dst).unwrap();
        assert!(
            matches!(commands.as_slice(),[Command::SetClipKey{at,value,..}] if *at==doc_view::at_share(dst,0.5) && *value==1.5)
        );
    }
}
