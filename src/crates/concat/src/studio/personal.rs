// SPDX-License-Identifier: AGPL-3.0-or-later
//! Local, cross-project references. Saving and removing never touches the source.
use super::*;
use crate::{
    host,
    prefs::TitleLook,
    ui::{App, PersonalData, PersonalShelf, TemplateShelf, TextPresetData},
};
use slint::{ComponentHandle, VecModel};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct SavedAsset {
    name: String,
    group: String,
    source: Source,
    #[serde(default)]
    style_only: bool,
}
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
enum Source {
    File(PathBuf),
    Text(Box<TitleLook>),
    /// A shipped original template, referenced by its stable preset id.
    Template(String),
}

fn template_entry(items: &[SavedAsset], id: &str) -> Option<usize> {
    items
        .iter()
        .position(|asset| matches!(&asset.source, Source::Template(held) if held == id))
}

fn summary_of(family: &str, size: f64, stroke: bool, shadow: bool, plate: bool) -> String {
    let mut summary = format!("{} · {:.1}%", family, size * 100.);
    if stroke {
        summary.push_str(" · 描边");
    }
    if shadow {
        summary.push_str(" · 阴影");
    }
    if plate {
        summary.push_str(" · 背景");
    }
    summary
}

fn save_text(title: &Title, style_only: bool) -> SavedAsset {
    let mut look = TitleLook::from_title(title);
    let (name, group) = if style_only {
        look.content.clear();
        look.runs.clear();
        (
            format!("{} · {:.1}%", look.font_family, look.font_size * 100.),
            "字幕样式",
        )
    } else {
        let label = title
            .content
            .lines()
            .next()
            .unwrap_or("")
            .chars()
            .take(24)
            .collect::<String>();
        (name_or(&label, "文字预设"), "文字预设")
    };
    SavedAsset {
        name,
        group: group.into(),
        source: Source::Text(Box::new(look)),
        style_only,
    }
}

fn name_or(value: &str, default: &str) -> String {
    let s = value.trim();
    if s.is_empty() {
        default.to_owned()
    } else {
        s.to_owned()
    }
}

fn stored(items: &[SavedAsset], path: &Path) -> Option<usize> {
    items
        .iter()
        .position(|a| matches!(&a.source,Source::File(p) if p==path))
}
fn groups(items: &[SavedAsset]) -> Vec<String> {
    let mut names: Vec<_> = items.iter().map(|a| a.group.clone()).collect();
    names.sort();
    names.dedup();
    names
}
fn filtered(items: &[SavedAsset], query: &str, group: Option<&str>) -> Vec<usize> {
    let needle = query.trim().to_lowercase();
    items
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, a)| {
            group.is_none_or(|g| g == a.group)
                && (a.name.to_lowercase().contains(&needle)
                    || a.group.to_lowercase().contains(&needle))
        })
        .map(|(i, _)| i)
        .collect()
}

fn revise(
    items: &mut [SavedAsset],
    i: usize,
    name: &str,
    group: &str,
    path: &str,
) -> Result<(), &'static str> {
    let old = items.get(i).ok_or("条目已更新，请重新打开")?;
    if name.trim().is_empty() {
        return Err("请填写名称");
    }
    if let Source::File(p) = &old.source {
        let next = PathBuf::from(path.trim().trim_matches('"'));
        if &next != p {
            if !next.is_absolute() || !next.is_file() {
                return Err("请选择有效的原文件路径");
            }
            if stored(items, &next).is_some() {
                return Err("该文件已收藏");
            }
            items[i].source = Source::File(next);
        }
    }
    items[i].name = name.trim().to_owned();
    items[i].group = name_or(group, "未分组");
    Ok(())
}

impl Studio {
    fn store_assets(&mut self, items: Vec<SavedAsset>) -> Result<(), &'static str> {
        let old = std::mem::replace(&mut self.prefs.personal_assets, items);
        if !self.prefs.save_checked(&self.host.dirs) {
            self.prefs.personal_assets = old;
            return Err("保存失败，已保留原收藏");
        }
        Ok(())
    }
    pub(super) fn has_asset(&self, path: &Path) -> bool {
        stored(&self.prefs.personal_assets, path).is_some()
    }
    pub(super) fn has_template(&self, id: &str) -> bool {
        template_entry(&self.prefs.personal_assets, id).is_some()
    }
    /// Keeps or releases a shipped template in the same shelf as user-made
    /// presets and collected media. The entry references the template's id,
    /// so a later build's improved look is picked up, and a template that
    /// no longer exists is reported instead of silently doing nothing.
    pub(super) fn toggle_template_favorite(&mut self, id: &str) {
        let Some(name) = self
            .text_presets
            .iter()
            .find(|preset| preset.id == id)
            .map(|preset| preset.name.clone())
        else {
            self.notify("模板已不存在", true);
            return;
        };
        let mut items = self.prefs.personal_assets.clone();
        let added = match template_entry(&items, id) {
            Some(index) => {
                items.remove(index);
                false
            }
            None => {
                items.push(SavedAsset {
                    name,
                    group: "我的模板".into(),
                    source: Source::Template(id.to_owned()),
                    style_only: false,
                });
                true
            }
        };
        match self.store_assets(items) {
            Ok(()) => self.notify(
                if added {
                    "已收藏模板，可在「我的预设」里添加"
                } else {
                    "已取消收藏模板"
                },
                false,
            ),
            Err(error) => self.notify(error, true),
        }
    }
    pub(super) fn toggle_asset(&mut self, path: PathBuf, name: String) {
        let mut items = self.prefs.personal_assets.clone();
        let message = if let Some(i) = stored(&items, &path) {
            items.remove(i);
            "已取消收藏，原文件未改动"
        } else {
            items.push(SavedAsset {
                name: name_or(&name, "素材"),
                group: "未分组".into(),
                source: Source::File(path),
                style_only: false,
            });
            "已添加到我的收藏"
        };
        match self.store_assets(items) {
            Ok(()) => self.notify(message, false),
            Err(e) => self.notify(e, true),
        }
    }
    fn use_asset(&mut self, item: &SavedAsset) -> Result<(), &'static str> {
        if item.style_only {
            return Err("样式不含文字，请套用到已有字幕");
        }
        if let Source::Template(id) = &item.source {
            if self.session.is_none() {
                return Err("请先打开工程");
            }
            if !self.text_presets.iter().any(|preset| preset.id == *id) {
                return Err("模板已不存在，请取消收藏");
            }
            self.place_at_playhead(&format!("text:{id}:Title"));
            return Ok(());
        }
        let session = self.session.as_ref().ok_or("请先打开工程")?;
        match &item.source {
            Source::Template(_) => unreachable!("handled above"),
            Source::File(p) => {
                if !p.is_file() {
                    return Err("原文件已移动，请点编辑更新路径");
                }
                let project = Path::new(session.path());
                let existing = doc_view::bin(self.doc())
                    .find(|(_, m)| project.join(&m.path) == *p)
                    .map(|(id, _)| id);
                if let Some(media) = existing {
                    let start = doc_view::tick(f64::from(self.playhead.max(0.)));
                    let id = self
                        .apply_making(Command::AddClipAtFirstFree { media, start })
                        .ok_or("无法添加到时间线")?;
                    self.selection = vec![id];
                } else {
                    self.handle(crate::panes::Msg::Media(
                        crate::panes::media_bin::MediaMsg::Import(vec![p.clone()]),
                    ));
                }
            }
            Source::Text(look) => {
                let start = doc_view::tick(f64::from(self.playhead.max(0.)));
                let id = self
                    .apply_making(Command::AddTextClip {
                        start,
                        len: None,
                        lane: None,
                        above: true,
                        offset_y: None,
                        title: Some(look.to_title()),
                    })
                    .ok_or("无法添加文字")?;
                self.selection = vec![id];
            }
        }
        Ok(())
    }
    fn personal_action(
        &mut self,
        action: &str,
        index: i32,
        name: &str,
        group: &str,
        path: &str,
    ) -> Result<(), &'static str> {
        self.flush_commit();
        let mut items = self.prefs.personal_assets.clone();
        let i = index as usize;
        match action {
            "save" | "save-style" => {
                let ids = self.edit_targets();
                if ids.len() != 1 {
                    return Err("请先在时间线上选中一条文字或字幕");
                }
                let title = self
                    .clip(&ids[0])
                    .and_then(doc_view::title)
                    .ok_or("请选择文字或字幕片段")?;
                items.push(save_text(title, action == "save-style"));
            }
            "selected" | "lane" => {
                let Some(SavedAsset {
                    source: Source::Text(look),
                    ..
                }) = items.get(i)
                else {
                    return Err("请选择文字预设");
                };
                return self.apply_saved_style(look.to_title(), action == "lane");
            }
            "update" => revise(&mut items, i, name, group, path)?,
            "remove" if i < items.len() => {
                items.remove(i);
            }
            "use" => return self.use_asset(items.get(i).ok_or("条目已更新")?),
            _ => return Err("请重新打开收藏"),
        }
        self.store_assets(items)
    }
}

fn refresh(studio: &Studio, app: &App) {
    let ui = app.global::<PersonalShelf>();
    let items = &studio.prefs.personal_assets;
    let names = groups(items);
    let chosen = ui.get_group_name().to_string();
    let current = names.iter().position(|s| s == &chosen);
    let labels: Vec<slint::SharedString> = std::iter::once("全部分组")
        .chain(names.iter().map(String::as_str))
        .map(Into::into)
        .collect();
    ui.set_groups(std::rc::Rc::new(VecModel::from(labels)).into());
    ui.set_current(current.map_or(0, |i| i as i32 + 1));
    if current.is_none() {
        ui.set_group_name("".into())
    }
    let project = studio.session.as_ref().map(|s| Path::new(s.path()));
    let paths: std::collections::HashSet<_> = doc_view::bin(studio.doc())
        .filter_map(|(_, m)| Some(project?.join(&m.path)))
        .collect();
    let data: Vec<_> = filtered(items, &ui.get_query(), current.map(|i| names[i].as_str()))
        .into_iter()
        .map(|i| {
            let asset = &items[i];
            let preset_of = |id: &str| studio.text_presets.iter().find(|preset| preset.id == id);
            let (path, kind, verb) = match &asset.source {
                Source::File(p) => (
                    p.to_string_lossy().to_string(),
                    "素材",
                    if paths.contains(p) {
                        "放入时间线"
                    } else {
                        "导入素材"
                    },
                ),
                Source::Text(_) if asset.style_only => (String::new(), "字幕样式", ""),
                Source::Text(_) => (String::new(), "文字", "添加文字"),
                Source::Template(id) => (
                    String::new(),
                    "模板",
                    if preset_of(id).is_some() {
                        "添加文字"
                    } else {
                        ""
                    },
                ),
            };
            let (summary, swatch) = match &asset.source {
                Source::File(_) => (String::new(), model::Color::WHITE),
                Source::Text(t) => (
                    summary_of(
                        &t.font_family,
                        t.font_size,
                        t.stroke_width > 0.0,
                        t.shadow,
                        t.plate.is_some(),
                    ),
                    doc_view::parse_hex(&t.color).unwrap_or(model::Color::WHITE),
                ),
                Source::Template(id) => match preset_of(id) {
                    Some(preset) => {
                        let style = &preset.style;
                        let mut summary = summary_of(
                            &style.font_family,
                            style.font_size,
                            style.stroke_width > 0.0,
                            style.shadow,
                            style.plate.is_some(),
                        );
                        if let Some(category) = preset.category {
                            summary = format!("{} · {summary}", category.label());
                        }
                        (summary, style.color)
                    }
                    None => (
                        "模板已失效，可编辑分组或移出收藏".into(),
                        model::Color::WHITE,
                    ),
                },
            };
            PersonalData {
                summary: summary.into(),
                swatch: doc_view::to_slint(swatch),
                slot: i as i32,
                name: asset.name.as_str().into(),
                category: asset.group.as_str().into(),
                path: path.into(),
                kind: kind.into(),
                verb: verb.into(),
            }
        })
        .collect();
    ui.set_total(items.len() as i32);
    ui.set_entries(std::rc::Rc::new(VecModel::from(data)).into());
}

pub(crate) fn bind(app: &App) {
    let ui = app.global::<PersonalShelf>();
    ui.on_refresh(|| {
        host::Shell::with(|shell, app| {
            if let Ok(studio) = shell.studio.try_borrow() {
                refresh(&studio, &app);
            }
        })
    });
    ui.on_action(|action, index, name, group, path| {
        host::Shell::with(|shell, app| {
            let mut studio = shell.studio.borrow_mut();
            let ui = app.global::<PersonalShelf>();
            let result = studio.personal_action(&action, index, &name, &group, &path);
            match result {
                Ok(()) => {
                    ui.set_editing(-1);
                    if matches!(action.as_str(), "save" | "save-style") {
                        ui.set_query("".into());
                        ui.set_group_name("".into());
                        studio.notify(
                            if action.as_str() == "save-style" {
                                "已保存样式，不含原文"
                            } else {
                                "已保存文字内容和样式"
                            },
                            false,
                        );
                    }
                    if action.as_str() == "update" {
                        ui.set_query("".into());
                        ui.set_group_name("".into());
                        studio.notify("已更新名称和分组", false);
                    }
                    if action.as_str() == "remove" {
                        studio.notify("已移出收藏", false)
                    }
                }
                Err(e) => {
                    studio.notify(e, true);
                    studio.publish(&app, &shell.models);
                    return;
                }
            }
            refresh(&studio, &app);
            studio.publish(&app, &shell.models);
        })
    });

    let templates = app.global::<TemplateShelf>();
    templates.on_refresh(|| {
        host::Shell::with(|shell, app| {
            if let Ok(studio) = shell.studio.try_borrow() {
                refresh_templates(&studio, &app);
            }
        })
    });
    templates.on_favorite(|id| {
        host::Shell::with(|shell, app| {
            let mut studio = shell.studio.borrow_mut();
            studio.toggle_template_favorite(&id);
            refresh_templates(&studio, &app);
            refresh(&studio, &app);
            studio.publish(&app, &shell.models);
        });
    });
    templates.on_scale_changed(|value| {
        host::Shell::with(|shell, app| {
            let mut studio = shell.studio.borrow_mut();
            studio.prefs.template_scale = Some(value);
            let held = studio.prefs.template_scale();
            studio.prefs.save(&studio.host.dirs);
            app.global::<TemplateShelf>().set_scale(held);
        });
    });
}

/// The cards a shelf shows for `group`:
/// - 0/1/2/3/4/6: the original 文字模板 shelf — all, title, nameplate,
///   emphasis, chapter, favourites (static, no 花字/字幕模板 here).
/// - 100..=107: the static 花字 shelf — all, 综艺爆款, 描边大字, 渐变质感,
///   发光霓虹, 甜美可爱, 极简高级, favourites. No animator.
/// - 200..=206: the dynamic 字幕模板 shelf — all, 口播重点, 综艺动效,
///   标题片头, 人名条·章节, Vlog·情感, favourites. Each carries an animator.
fn template_cards(studio: &Studio, group: i32) -> Vec<TextPresetData> {
    use presets::TemplateCategory as Category;
    let art_groups = [
        "",
        "综艺爆款",
        "描边大字",
        "渐变质感",
        "发光霓虹",
        "甜美可爱",
        "极简高级",
    ];
    let subtitle_groups = [
        "",
        "口播重点",
        "综艺动效",
        "标题片头",
        "人名条·章节",
        "Vlog·情感",
    ];
    let wanted_category = match group {
        1 => Some(Category::Title),
        2 => Some(Category::Nameplate),
        3 => Some(Category::Emphasis),
        4 => Some(Category::Chapter),
        _ => None,
    };
    let favourites_only = group == 6 || group == 107 || group == 206;
    let subgroup = match group {
        101..=106 => art_groups.get((group - 100) as usize).copied(),
        201..=205 => subtitle_groups.get((group - 200) as usize).copied(),
        _ => None,
    };
    let in_shelf = |preset: &presets::TextPreset| -> bool {
        let category = preset.category;
        let animated = preset.style.animator.is_some();
        match group {
            100..=107 => {
                category == Some(Category::ArtText)
                    && !animated
                    && subgroup.is_none_or(|name| preset.group.as_deref() == Some(name))
            }
            200..=206 => {
                category == Some(Category::Subtitle)
                    && animated
                    && subgroup.is_none_or(|name| preset.group.as_deref() == Some(name))
            }
            _ => {
                let legacy = matches!(
                    category,
                    Some(
                        Category::Title
                            | Category::Nameplate
                            | Category::Emphasis
                            | Category::Chapter
                    )
                );
                legacy && wanted_category.is_none_or(|wanted| category == Some(wanted))
            }
        }
    };
    studio
        .text_presets
        .iter()
        .filter(|preset| in_shelf(preset))
        .filter(|preset| !favourites_only || studio.has_template(&preset.id))
        .map(|preset| {
            let mut card = super::keyframes::preset_card(preset, studio.has_template(&preset.id));
            // Every template card shows the look as it will be painted:
            // its own words in its own style, on the dark card ground.
            if let Ok(path) = studio.host.titles.preset_card(
                &preset.id,
                &preset.style,
                TEMPLATE_CARD.0,
                TEMPLATE_CARD.1,
                TEMPLATE_CARD_GROUND,
            ) && let Ok(image) = slint::Image::load_from_path(&path)
            {
                card.preview = image;
                card.previewed = true;
            }
            // A dynamic 字幕模板 plays its entrance on the card. Typewriter
            // steps through painted frames; the other kinds move the still
            // in the interface, driven by the animator kind `motion` names.
            if card.animated && card.motion == "typewriter" {
                let frames: Vec<slint::Image> = studio
                    .host
                    .titles
                    .preset_frames(
                        &preset.id,
                        &preset.style,
                        TEMPLATE_CARD.0,
                        TEMPLATE_CARD.1,
                        TEMPLATE_CARD_GROUND,
                    )
                    .ok()
                    .into_iter()
                    .flatten()
                    .filter_map(|path| slint::Image::load_from_path(&path).ok())
                    .collect();
                card.frames = std::rc::Rc::new(slint::VecModel::from(frames)).into();
            }
            card
        })
        .collect()
}

/// A template card's still: 16:9, twice the default 384×216 tile so the
/// preview stays sharp when the shelf's size slider enlarges the cards.
const TEMPLATE_CARD: (u32, u32) = (768, 432);
/// The dark neutral ground a template card is painted on.
const TEMPLATE_CARD_GROUND: &str = "#1c1c1e";

fn refresh_templates(studio: &Studio, app: &App) {
    let ui = app.global::<TemplateShelf>();
    let cards = template_cards(studio, ui.get_group());
    ui.set_entries(std::rc::Rc::new(VecModel::from(cards)).into());
}

#[cfg(test)]
mod tests {
    use super::*;
    fn file(path: &str) -> SavedAsset {
        SavedAsset {
            name: "原片".into(),
            group: "人物".into(),
            source: Source::File(path.into()),
            style_only: false,
        }
    }
    #[test]
    fn search_rename_group_and_relink_preserve_source() {
        let existing = std::env::current_exe().unwrap();
        let mut items = vec![file("lost"), file("other")];
        assert_eq!(stored(&items, Path::new("lost")), Some(0));
        assert!(revise(&mut items, 0, "", "采访", "lost").is_err());
        assert!(revise(&mut items, 0, "片头", "采访", "invalid").is_err());
        assert_eq!(items[0], file("lost"));
        revise(
            &mut items,
            0,
            " 片头 A ",
            " 采访 ",
            existing.to_str().unwrap(),
        )
        .unwrap();
        assert_eq!(groups(&items), vec!["人物", "采访"]);
        assert_eq!(filtered(&items, "a", Some("采访")), vec![0]);
        assert!(filtered(&items, "a", Some("人物")).is_empty());
        assert!(revise(&mut items, 1, "重复", "采访", existing.to_str().unwrap()).is_err());
        items.remove(0);
        assert!(existing.is_file());
        assert_eq!(groups(&items), vec!["人物"]);
    }
    #[test]
    fn template_favorites_keep_their_reference_and_can_be_renamed() {
        let asset = SavedAsset {
            name: "双行主标题".into(),
            group: "我的模板".into(),
            source: Source::Template("concat.zh.title-double".into()),
            style_only: false,
        };
        assert_eq!(
            template_entry(std::slice::from_ref(&asset), "concat.zh.title-double"),
            Some(0)
        );
        assert_eq!(
            template_entry(std::slice::from_ref(&asset), "concat.zh.name-news"),
            None
        );
        let json = serde_json::to_string(&asset).unwrap();
        let reopened: SavedAsset = serde_json::from_str(&json).unwrap();
        assert_eq!(reopened, asset);
        let mut items = vec![reopened];
        revise(&mut items, 0, " 片头模板 ", " 片头 ", "").unwrap();
        assert_eq!(items[0].name, "片头模板");
        assert_eq!(items[0].group, "片头");
        assert_eq!(
            items[0].source,
            Source::Template("concat.zh.title-double".into())
        );
    }

    #[test]
    fn style_preserves_r6_and_omits_private_words() {
        let title = Title {
            content: "私人台词".into(),
            shadow_style: Some(super::super::inspector::default_shadow()),
            glow: Some(super::super::inspector::default_glow()),
            shadow: true,
            stroke_width: 0.03,
            ..Default::default()
        };
        let style = save_text(&title, true);
        assert!(!serde_json::to_string(&style).unwrap().contains("私人台词"));
        let Source::Text(t) = &style.source else {
            panic!()
        };
        assert!(t.to_title().shadow);
        assert_eq!(t.to_title().shadow_style, title.shadow_style);
        assert_eq!(t.to_title().glow, title.glow);
        let mut legacy = serde_json::to_value(save_text(&title, false)).unwrap();
        legacy.as_object_mut().unwrap().remove("style_only");
        let old: SavedAsset = serde_json::from_value(legacy).unwrap();
        assert!(!old.style_only);
        assert_eq!(old, save_text(&title, false));
    }
    #[test]
    fn personal_shelf_round_trip() {
        let root = std::env::temp_dir().join(format!(
            "concat-shelf-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let dirs = concat_host::AppDirs {
            config: root.join("config"),
            data: root.join("data"),
        };
        let mut prefs = crate::prefs::Preferences::default();
        let title = model::Title {
            content: "片头 你好".into(),
            italic: true,
            ..Default::default()
        };
        prefs.personal_assets = vec![
            file("中文/缺失.mp4"),
            SavedAsset {
                name: "章节".into(),
                group: "标题".into(),
                source: Source::Text(Box::new(TitleLook::from_title(&title))),
                style_only: false,
            },
        ];
        assert!(prefs.save_checked(&dirs));
        let mut reopened = crate::prefs::Preferences::load(&dirs);
        assert_eq!(prefs.personal_assets, reopened.personal_assets);
        let Source::Text(style) = &reopened.personal_assets[1].source else {
            panic!()
        };
        assert_eq!(style.to_title().content, title.content);
        assert!(style.to_title().italic);
        reopened.personal_assets.remove(0);
        assert!(reopened.save_checked(&dirs));
        assert_eq!(
            crate::prefs::Preferences::load(&dirs).personal_assets.len(),
            1
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}
