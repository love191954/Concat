// SPDX-License-Identifier: AGPL-3.0-or-later
//! Versioned data-only packs. No paths, scripts or dynamic libraries are resolved.
use super::*;
use crate::{
    host, motion_tiles,
    prefs::Preferences,
    ui::{App, MotionTiles},
};
use concat_doc::file::{read_text_motion, write_text_motion};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{Read, Write};

type Entry = (String, String, String);
type Result<T> = std::result::Result<T, &'static str>;
const LIMIT: u64 = 524288;
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pack {
    api: u32,
    id: String,
    title: String,
    version: u32,
    presets: Vec<Preset>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Preset {
    name: String,
    animator: Value,
    motion: Value,
}

fn valid_name(name: &str) -> bool {
    !name.trim().is_empty()
        && name.trim() == name
        && name.chars().count() <= 32
        && !name.chars().any(char::is_control)
}

fn check(a: &Value, m: &Value) -> Result<(String, String)> {
    use concat_core::motion::{Cycle, Move};
    let (anim, motion) =
        read_text_motion(&a.to_string(), &m.to_string()).ok_or("无法读取动画参数")?;
    if let Some(t) = &anim {
        if matches!(t.kind, model::TextAnimKind::Unknown(_))
            || matches!(t.unit, model::TextUnit::Unknown(_))
            || t.curve > 4
            || !(0.0..=60.).contains(&t.delay)
            || !(0.02..=10.).contains(&t.duration)
            || !(0.0..=5.).contains(&t.stagger)
            || !(0.0..=3.).contains(&t.strength)
            || !(0.0..=1.).contains(&t.range_start)
            || !(t.range_start..=1.).contains(&t.range_end)
        {
            return Err("不支持的文字动画或参数超出范围");
        }
    }
    for edge in [&motion.enter, &motion.exit].into_iter().flatten() {
        if Move::parse(&edge.name).is_none() || !(0.0..=60.).contains(&doc_view::len_secs(edge.len))
        {
            return Err("无效的进出场动作");
        }
    }
    if let Some(l) = &motion.repeat
        && (Cycle::parse(&l.name).is_none()
            || !(0.01..=60.).contains(&doc_view::len_secs(l.lap))
            || !(0.0..=2.).contains(&l.amount))
    {
        return Err("无效的循环动作");
    }
    if anim.is_none() && motion == model::Motion::default() {
        return Err("组合没有动画");
    }
    let (x, y) = write_text_motion(&anim, &motion);
    // Reject unknown fields rather than silently losing a newer package's features.
    fn supported(input: &Value, known: &Value, animator: bool) -> bool {
        if let Value::Object(fields) = input {
            return fields.iter().all(|(k, v)| {
                known.get(k).is_some_and(|out| supported(v, out, false))
                    || (animator && k == "curve" && v == 0)
            });
        }
        true
    }
    for (input, canonical, animator) in [(a, &x, true), (m, &y, false)] {
        if !supported(
            input,
            &serde_json::from_str(canonical).map_err(|_| "无法解析动画数据")?,
            animator,
        ) {
            return Err("含不支持的动画参数");
        }
    }
    Ok((x, y))
}

fn parse(data: &str) -> Result<(Pack, Vec<Entry>)> {
    if data.len() > LIMIT as usize {
        return Err("组合包超过 512 KiB");
    }
    let p: Pack = serde_json::from_str(data.trim_start_matches('\u{feff}'))
        .map_err(|_| "组合包 JSON 格式错误")?;
    if p.api != 1 || p.version == 0 {
        return Err("扩展版本不兼容");
    }
    if !valid_name(&p.title)
        || p.id.is_empty()
        || p.id.len() > 64
        || !p
            .id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
    {
        return Err("无效的扩展名称或 ID");
    }
    if !(1..=128).contains(&p.presets.len()) {
        return Err("每个包须有 1 至 128 个组合");
    }
    let mut entries = Vec::<Entry>::new();
    for item in &p.presets {
        if !valid_name(&item.name) || entries.iter().any(|e| e.0 == item.name) {
            return Err("组合名称无效或重复");
        }
        let (a, m) = check(&item.animator, &item.motion)?;
        entries.push((item.name.clone(), a, m));
    }
    Ok((p, entries))
}

fn encode(items: &[Entry]) -> Result<String> {
    if items.len() > 128 {
        return Err("单个包最多导出 128 项，请按分类导出");
    }
    let mut presets = Vec::new();
    for (name, a, m) in items {
        presets.push(Preset {
            name: name.clone(),
            animator: serde_json::from_str(a).map_err(|_| "文字动画数据错误")?,
            motion: serde_json::from_str(m).map_err(|_| "动作数据错误")?,
        });
    }
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut tag = DefaultHasher::new();
    items.hash(&mut tag);
    let pack = Pack {
        api: 1,
        id: format!("local.composer.{:016x}", tag.finish()),
        title: if items.len() == 1 {
            items[0].0.clone()
        } else {
            "我的动画组合".into()
        },
        version: 1,
        presets,
    };
    let text = serde_json::to_string_pretty(&pack).map_err(|_| "无法生成组合包")?;
    parse(&text)?;
    Ok(text)
}

fn change(prefs: &mut Preferences, action: &str, i: usize, name: &str, data: &str) -> Result<()> {
    match action {
        "import" | "install" => {
            let (p, entries) = parse(data)?;
            if action == "install" {
                if prefs.composer_plugins.iter().any(|x| x.0 == p.id) {
                    return Err("此 ID 已安装，请先卸载旧包");
                }
                prefs
                    .composer_plugins
                    .push((p.id, p.title, p.version, true, entries));
            } else {
                if entries
                    .iter()
                    .any(|e| prefs.letter_bank.iter().any(|old| old.0 == e.0))
                {
                    return Err("存在同名组合，未导入，请先重命名");
                }
                prefs.letter_bank.extend(entries);
            }
        }
        "toggle" => {
            let p = prefs.composer_plugins.get_mut(i).ok_or("请选择扩展")?;
            p.3 = !p.3;
        }
        "uninstall" => {
            if prefs.composer_plugins.get(i).is_none_or(|p| p.0 != name) {
                return Err("请重新选择扩展");
            }
            prefs.composer_plugins.remove(i);
        }
        "rename" | "copy" => {
            let new = name.trim();
            if !valid_name(new) || prefs.letter_bank.iter().any(|e| e.0 == new) {
                return Err("请填写未使用的名称，最多 32 字");
            }
            let item = prefs.letter_bank.get_mut(i).ok_or("请选择组合")?;
            if action == "rename" {
                item.0 = new.into()
            } else {
                let copy = (new.into(), item.1.clone(), item.2.clone());
                prefs.letter_bank.push(copy);
            }
        }
        _ => return Err("不支持此操作"),
    }
    Ok(())
}

fn folder(name: &str) -> &str {
    name.split_once('/')
        .filter(|(a, b)| !a.is_empty() && !b.is_empty())
        .map_or("未分类", |(a, _)| a)
}

pub(crate) fn groups(app: &App, prefs: &Preferences) {
    use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
    let tiles = app.global::<MotionTiles>();
    let mut groups = std::collections::BTreeMap::<&str, Vec<usize>>::new();
    for (i, e) in prefs.letter_bank.iter().enumerate() {
        groups.entry(folder(&e.0)).or_default().push(i)
    }
    let mut labels = vec![SharedString::from("全部分类")];
    let mut rows = Vec::new();
    for (k, ids) in groups {
        labels.push(k.into());
        rows.push(crate::ui::LetterGroup {
            names: ModelRc::new(VecModel::from(
                ids.iter()
                    .map(|i| SharedString::from(prefs.letter_bank[*i].0.as_str()))
                    .collect::<Vec<_>>(),
            )),
            indices: ModelRc::new(VecModel::from(
                ids.iter().map(|i| *i as i32).collect::<Vec<_>>(),
            )),
        });
    }
    tiles.set_groups(ModelRc::new(VecModel::from(rows)));
    tiles.set_folders(ModelRc::new(VecModel::from(labels)));
}

pub(crate) fn publish(app: &App, prefs: &Preferences) {
    use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
    let tiles = app.global::<MotionTiles>();
    let list = |items: Vec<SharedString>| ModelRc::new(VecModel::from(items));
    tiles.set_plugin_labels(list(
        prefs
            .composer_plugins
            .iter()
            .map(|(_, title, version, on, _)| {
                format!(
                    "{} · v{}{}",
                    title,
                    version,
                    if *on { "" } else { " · 已停用" }
                )
                .into()
            })
            .collect(),
    ));
    tiles.set_plugin_ids(list(
        prefs
            .composer_plugins
            .iter()
            .map(|p| p.0.as_str().into())
            .collect(),
    ));
    tiles.set_plugin_entries(list(
        prefs
            .composer_plugins
            .iter()
            .filter(|p| p.3)
            .flat_map(|p| p.4.iter().map(|e| format!("{} / {}", p.1, e.0).into()))
            .collect(),
    ));
}

impl Studio {
    fn pack_change(
        &mut self,
        app: &App,
        action: &str,
        i: usize,
        name: &str,
        data: &str,
    ) -> Result<()> {
        let before = (
            self.prefs.letter_bank.clone(),
            self.prefs.composer_plugins.clone(),
        );
        change(&mut self.prefs, action, i, name, data)?;
        if !self.prefs.save_checked(&self.host.dirs) {
            (self.prefs.letter_bank, self.prefs.composer_plugins) = before;
            return Err("未能保存，设置已恢复");
        }
        motion_tiles::letters(app, &self.prefs);
        groups(app, &self.prefs);
        publish(app, &self.prefs);
        self.notify("动画库已更新", false);
        Ok(())
    }

    pub(crate) fn pack_action(
        &mut self,
        app: &App,
        action: &str,
        i: usize,
        name: &str,
    ) -> Result<()> {
        match action {
            "export" | "all" | "folder" => {
                let subset;
                let items = if action == "folder" {
                    subset = self
                        .prefs
                        .letter_bank
                        .iter()
                        .filter(|e| folder(&e.0) == name)
                        .cloned()
                        .collect::<Vec<_>>();
                    &subset[..]
                } else if action == "all" {
                    &self.prefs.letter_bank[..]
                } else {
                    std::slice::from_ref(self.prefs.letter_bank.get(i).ok_or("请选择组合")?)
                };
                let data = encode(items)?;
                host::after_dialog(
                    || {
                        rfd::FileDialog::new()
                            .set_title("导出动画组合 · 请使用新文件名")
                            .set_file_name("composer-pack.json")
                            .add_filter("JSON", &["json"])
                            .save_file()
                    },
                    move |s, _, _, path| {
                        let result = std::fs::File::create_new(path)
                            .and_then(|mut f| f.write_all(data.as_bytes()));
                        if result.is_ok() {
                            s.notify("组合已导出", false)
                        } else {
                            s.notify("导出失败，请选择可写目录及新文件名", true)
                        }
                    },
                );
            }
            "install" | "import" => {
                let action = action.to_owned();
                host::after_dialog(
                    || {
                        rfd::FileDialog::new()
                            .set_title("选择 Composer 动画包")
                            .add_filter("JSON", &["json"])
                            .pick_file()
                    },
                    move |s, app, _, path| {
                        let mut buf = String::new();
                        if std::fs::File::open(path)
                            .and_then(|f| f.take(LIMIT + 1).read_to_string(&mut buf))
                            .is_err()
                        {
                            s.notify("文件不可读或不是 UTF-8", true);
                            return;
                        }
                        if let Err(msg) = s.pack_change(app, &action, 0, "", &buf) {
                            s.notify(msg, true)
                        }
                    },
                );
            }
            "use" => {
                let (_, a, m) = self
                    .prefs
                    .composer_plugins
                    .iter()
                    .filter(|p| p.3)
                    .flat_map(|p| p.4.iter())
                    .nth(i)
                    .ok_or("请选择已启用的扩展组合")?;
                let (anim, motion) = read_text_motion(a, m).ok_or("扩展参数无效")?;
                let mut commands = Vec::new();
                for id in self.selected_ids() {
                    let item = doc_view::item(self.committed(), id).ok_or("请重新选择素材")?;
                    if self.lane_locked(item.lane) {
                        return Err("轨道已锁定");
                    }
                    if !matches!(
                        self.kind(item),
                        Kind::Video | Kind::Image | Kind::Shape | Kind::Text
                    ) {
                        return Err("请选择画面或文字");
                    }
                    let title = if anim.is_some() {
                        let mut title = doc_view::title(item).ok_or("此组合仅适用于文字")?.clone();
                        title.animator = anim.clone();
                        Some(title)
                    } else {
                        None
                    };
                    let mut next = motion.clone();
                    for edge in [&mut next.enter, &mut next.exit].into_iter().flatten() {
                        if doc_view::len_secs(edge.len) > doc_view::len_s(item) {
                            edge.len = item.len
                        }
                    }
                    commands.push(Command::UpdateClip {
                        item: id,
                        patch: ItemPatch {
                            title,
                            motion: Some(next),
                            ..Default::default()
                        },
                    });
                }
                if commands.is_empty() {
                    return Err("请先选择片段");
                }
                self.apply(Command::Batch { commands });
            }
            _ => self.pack_change(app, action, i, name, "")?,
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const DEMO: &str = include_str!("../../../../../docs/composer-sdk/example.json");
    #[test]
    fn pack_roundtrip_and_rollback_on_duplicate() {
        let mut p = Preferences::default();
        change(&mut p, "import", 0, "", DEMO).unwrap();
        let snapshot = p.letter_bank.clone();
        assert!(change(&mut p, "import", 0, "", DEMO).is_err());
        assert_eq!(p.letter_bank, snapshot);
        assert_eq!(parse(&encode(&snapshot).unwrap()).unwrap().1, snapshot);
        change(&mut p, "copy", 0, "副本", "").unwrap();
        change(&mut p, "rename", 0, "新版", "").unwrap();
        assert_eq!(p.letter_bank.len(), snapshot.len() + 1);
        change(&mut p, "install", 0, "", DEMO).unwrap();
        assert!(change(&mut p, "install", 0, "", DEMO).is_err());
        change(&mut p, "toggle", 0, "", "").unwrap();
        assert!(!p.composer_plugins[0].3);
        assert!(change(&mut p, "uninstall", 0, "wrong", "").is_err());
        change(&mut p, "uninstall", 0, "demo.studio", "").unwrap();
        assert!(p.composer_plugins.is_empty());
    }
    #[test]
    fn folders_and_independent_ids() {
        assert_eq!(folder("访谈/强调"), "访谈");
        assert_eq!(folder("标题"), "未分类");
        let (_, items) = parse(DEMO).unwrap();
        let a = parse(&encode(&items[..1]).unwrap()).unwrap().0;
        let b = parse(&encode(&items[1..]).unwrap()).unwrap().0;
        assert_ne!(a.id, b.id);
        assert!(
            parse(include_str!(
                "../../../../../docs/composer-sdk/starter.json"
            ))
            .is_ok()
        );
    }
    #[test]
    fn malformed_or_future_packs_are_refused() {
        for invalid in [
            DEMO.replace("\"api\": 1", "\"api\": 2"),
            DEMO.replace("fade", "not-a-move"),
            DEMO.replace("\"version\": 1", "\"version\": 1, \"script\": \"no\""),
            "x".repeat(LIMIT as usize + 1),
        ] {
            assert!(parse(&invalid).is_err());
        }
    }
}
