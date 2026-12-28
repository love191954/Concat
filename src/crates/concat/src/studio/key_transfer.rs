// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use crate::host;
use std::io::{Read, Write};
const LIMIT: u64 = 1024 * 1024;
const TRACKS: [(&str, KeyProperty); 7] = [
    ("scale", KeyProperty::Scale),
    ("x", KeyProperty::OffsetX),
    ("y", KeyProperty::OffsetY),
    ("rotation", KeyProperty::Rotation),
    ("stretchX", KeyProperty::StretchX),
    ("stretchY", KeyProperty::StretchY),
    ("opacity", KeyProperty::Opacity),
];
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct KeyFile {
    concat_keyframes: u8,
    keys: Vec<(String, f64, f64, [f64; 4])>,
}

#[derive(Clone, Debug)]
pub(super) struct Transfer(Vec<(KeyProperty, f64, f64, model::Ease)>);

impl Transfer {
    fn read(bytes: &[u8]) -> Option<Self> {
        if bytes.len() as u64 > LIMIT {
            return None;
        }
        let file: KeyFile = serde_json::from_slice(bytes).ok()?;
        if file.concat_keyframes != 1 || !(1..=4096).contains(&file.keys.len()) {
            return None;
        }
        let mut last = None;
        let mut keys = Vec::new();
        for (name, at, value, ease) in file.keys {
            let i = TRACKS.iter().position(|p| p.0 == name)?;
            let prop = TRACKS[i].1;
            let range = match prop {
                KeyProperty::Opacity => 0.0..=1.0,
                KeyProperty::Scale | KeyProperty::StretchX | KeyProperty::StretchY => 0.0..=100.,
                KeyProperty::Rotation => -36000.0..=36000.,
                _ => -100.0..=100.,
            };
            if !range.contains(&value)
                || !(0.0..=1.).contains(&at)
                || last.is_some_and(|pair| pair >= (i, at))
                || ![ease[0], ease[2]].iter().all(|x| (0.0..=1.).contains(x))
                || ![ease[1], ease[3]].iter().all(|y| y.abs() <= 100.)
            {
                return None;
            }
            last = Some((i, at));
            keys.push((prop, at, value, doc_view::ease_of(ease)));
        }
        Some(Self(keys))
    }
    fn encode(&self) -> Option<Vec<u8>> {
        let mut keys = Vec::new();
        for (prop, t, v, e) in &self.0 {
            if matches!(e, model::Ease::Unknown(_)) {
                return None;
            }
            let name = TRACKS.iter().find(|p| p.1 == *prop)?.0;
            keys.push((name.to_owned(), *t, *v, doc_view::ease_parts(e)));
        }
        let bytes = serde_json::to_vec(&KeyFile {
            concat_keyframes: 1,
            keys,
        })
        .ok()?;
        Self::read(&bytes)?;
        Some(bytes)
    }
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
    pub(crate) fn animation_file(&mut self, save: bool) {
        if save {
            let ids = self.selected_ids();
            if ids.len() != 1 {
                self.notify("请单选需要保存的片段", true);
                return;
            }
            let Some(bytes) = doc_view::item(self.committed(), ids[0])
                .and_then(|c| Transfer::capture(c).encode())
            else {
                self.notify("没有可导出的画面关键帧，或参数超出预设支持范围", true);
                return;
            };
            host::after_dialog(
                || {
                    rfd::FileDialog::new()
                        .set_title("保存动画 · 请使用新文件名")
                        .set_file_name("motion.keys.json")
                        .add_filter("JSON", &["json"])
                        .save_file()
                },
                move |s, _, _, path| {
                    if std::fs::File::create_new(path)
                        .and_then(|mut file| file.write_all(&bytes))
                        .is_ok()
                    {
                        s.notify("已保存画面关键帧", false)
                    } else {
                        s.notify("保存失败，请换用新文件名", true)
                    }
                },
            );
        } else {
            host::after_dialog(
                || {
                    rfd::FileDialog::new()
                        .set_title("读取动画到剪贴板")
                        .add_filter("JSON", &["json"])
                        .pick_file()
                },
                |s, _, _, path| {
                    let mut bytes = Vec::new();
                    if let Some(data) = std::fs::File::open(path)
                        .and_then(|file| file.take(LIMIT + 1).read_to_end(&mut bytes))
                        .ok()
                        .and_then(|_| Transfer::read(&bytes))
                    {
                        s.key_transfer = Some(data);
                        s.notify("已读取动画，选中目标后点击粘贴动画", false);
                    } else {
                        s.notify("无法读取关键帧预设，保留原剪贴板", true)
                    }
                },
            );
        }
    }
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
    fn key_file_preserves_curves_and_rejects_duplicate_or_invalid_keys() {
        let curve = [0.25, -0.5, 0.8, 1.5];
        let mut data = Transfer(vec![(
            KeyProperty::Scale,
            0.25,
            1.2,
            doc_view::ease_of(curve),
        )]);
        let read = Transfer::read(&data.encode().unwrap()).unwrap();
        assert_eq!(read.0, data.0);
        data.0.push(data.0[0].clone());
        assert!(data.encode().is_none());
        data.0[1].1 = 1.5;
        assert!(data.encode().is_none());
        assert!(Transfer::read(b"{}").is_none());
    }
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
