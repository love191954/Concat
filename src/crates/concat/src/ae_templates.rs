// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! Baked third-party AE template library ("AE 模板库").
//!
//! Templates come from the AE plug-ins installed on this machine — AtomX,
//! FxMonster and friends — converted once, offline, by `tools/aebake`: the
//! plug-in's title project is rendered with its text layers hidden to a
//! transparent decoration movie, and the main title's font size, colour and
//! position are kept as a style. What lands here is a plain folder under
//! `<config>/ae-templates/<id>/` (`template.json`, `decor.mov`, preview).
//!
//! Applying a template never launches After Effects: it drops the baked
//! decoration movie on a new overlay lane above the playhead and adds a
//! native, editable Concat title in the recorded style on top of it.

use crate::{
    doc_view, host,
    studio::Studio,
    ui::{AeTemplates, App},
};
use concat_doc::{
    commands::Command,
    model::{Color, LaneId, MediaId, TextAlign, TextCase, Title},
};
use concat_host::{AppDirs, media};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::{
    path::PathBuf,
    sync::{LazyLock, Mutex},
};

fn default_decor() -> String {
    "decor.mov".into()
}
fn default_font() -> String {
    "Microsoft YaHei".into()
}
fn default_size() -> f64 {
    0.075
}
fn default_weight() -> f64 {
    700.0
}
fn default_color() -> String {
    "#ffffff".into()
}
fn default_stroke() -> String {
    "#000000".into()
}
fn default_shadow() -> bool {
    true
}

/// One baked template's `template.json`.
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Meta {
    id: String,
    name: String,
    provider: String,
    #[serde(default)]
    group: String,
    seconds: f64,
    #[serde(default = "default_decor")]
    decor: String,
    #[serde(default)]
    preview: Option<String>,
    #[serde(default = "default_font")]
    font_family: String,
    #[serde(default = "default_size")]
    font_size: f64,
    #[serde(default = "default_weight")]
    font_weight: f64,
    #[serde(default)]
    italic: bool,
    #[serde(default = "default_color")]
    color: String,
    #[serde(default)]
    offset_y: f64,
    #[serde(default)]
    tracking: f64,
    #[serde(default = "default_shadow")]
    shadow: bool,
    #[serde(default)]
    stroke_width: f64,
    #[serde(default = "default_stroke")]
    stroke_color: String,
    #[serde(default)]
    sample: Option<String>,
}

#[derive(Clone, Debug)]
struct Entry {
    dir: PathBuf,
    meta: Meta,
}

impl Entry {
    fn label(&self) -> String {
        let group = if self.meta.group.trim().is_empty() {
            String::new()
        } else {
            format!(" / {}", self.meta.group)
        };
        format!(
            "{} · {}{} · {:.1} 秒",
            self.meta.provider, self.meta.name, group, self.meta.seconds
        )
    }

    fn details(&self) -> String {
        format!(
            "来源：{} · 装饰动画 {:.1} 秒（透明 MOV）· 原生可编辑字幕：{} · 字重 {:.0}",
            self.meta.provider, self.meta.seconds, self.meta.font_family, self.meta.font_weight
        )
    }
}

/// The library found by the last scan; index into this for the page's list.
static LIB: LazyLock<Mutex<Vec<Entry>>> = LazyLock::new(|| Mutex::new(Vec::new()));

fn library_root() -> Option<PathBuf> {
    let dirs = AppDirs::locate().ok()?;
    Some(dirs.config.join("ae-templates"))
}

fn scan() -> Vec<Entry> {
    let mut out = Vec::new();
    let Some(root) = library_root() else {
        return out;
    };
    let Ok(entries) = std::fs::read_dir(&root) else {
        return out;
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(dir.join("template.json")) else {
            continue;
        };
        let Ok(meta) = serde_json::from_str::<Meta>(&text) else {
            continue;
        };
        if !(meta.seconds.is_finite() && meta.seconds > 0.0) || !dir.join(&meta.decor).is_file() {
            continue;
        }
        let _ = &meta.id;
        out.push(Entry { dir, meta });
    }
    out.sort_by(|a, b| {
        a.meta
            .provider
            .cmp(&b.meta.provider)
            .then_with(|| a.meta.group.cmp(&b.meta.group))
            .then_with(|| a.meta.name.cmp(&b.meta.name))
    });
    out
}

fn locked_lib() -> Vec<Entry> {
    LIB.lock().map(|lib| lib.clone()).unwrap_or_default()
}

fn refresh(app: &App) {
    let list = scan();
    let labels: Vec<SharedString> = list.iter().map(|e| SharedString::from(e.label())).collect();
    if let Ok(mut lib) = LIB.lock() {
        *lib = list;
    }
    let count = labels.len();
    let ui = app.global::<AeTemplates>();
    ui.set_labels(ModelRc::new(VecModel::from(labels)));
    if count == 0 {
        ui.set_selected(-1);
        ui.set_details("".into());
        ui.set_has_preview(false);
        ui.set_preview(slint::Image::default());
        ui.set_status("".into());
        return;
    }
    ui.set_status("".into());
    let keep = ui.get_selected().clamp(0, count as i32 - 1);
    ui.set_selected(keep);
    choose(app, keep);
}

fn choose(app: &App, index: i32) {
    let lib = locked_lib();
    let ui = app.global::<AeTemplates>();
    let Some(entry) = (index >= 0).then(|| lib.get(index as usize)).flatten() else {
        ui.set_details("".into());
        ui.set_has_preview(false);
        return;
    };
    if ui.get_selected() != index {
        ui.set_selected(index);
    }
    ui.set_details(entry.details().into());
    let preview = entry
        .meta
        .preview
        .as_ref()
        .map(|name| entry.dir.join(name))
        .filter(|path| path.is_file());
    match preview.map(|path| slint::Image::load_from_path(&path)) {
        Some(Ok(image)) => {
            ui.set_preview(image);
            ui.set_has_preview(true);
        }
        _ => {
            ui.set_has_preview(false);
            ui.set_preview(slint::Image::default());
        }
    }
    if ui.get_caption().trim().is_empty() {
        let sample = entry
            .meta
            .sample
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "字幕示例".into());
        ui.set_caption(sample.into());
    }
}

fn place(studio: &mut Studio, entry: &Entry, caption: &str) -> Result<(), String> {
    let meta = &entry.meta;
    let decor = entry.dir.join(&meta.decor);
    let info =
        media::probe(&decor.to_string_lossy()).map_err(|e| format!("读取模板装饰动画失败：{e}"))?;
    let found = doc_view::media_at_path(studio.committed(), &info.path).map(|(id, _)| id);
    let Some(media_id) = found.or_else(|| {
        let mut new_media = info.to_new_media();
        new_media.name = format!("AE模板 · {}.mov", meta.name);
        studio
            .apply(Command::AddMedia { media: new_media })?
            .typed::<MediaId>()
    }) else {
        return Err("素材导入失败".into());
    };

    let at = f64::from(studio.playhead.max(0.0));
    let seconds = meta.seconds.clamp(0.2, 120.0);
    let start = doc_view::tick(at);
    let len = doc_view::len(seconds);

    // The baked decoration on its own lane above the picture.
    let Some(lane) = studio
        .apply(Command::AddTrack { bottom: false })
        .and_then(|id| id.typed::<LaneId>())
    else {
        return Err("无法新增叠加轨".into());
    };
    if studio
        .apply_making(Command::AddClip {
            media: media_id,
            lane,
            start,
            ripple: false,
        })
        .is_none()
    {
        return Err("无法放置装饰动画".into());
    }

    // The native, editable title in the template's style, on its own lane
    // above the decoration so the words always draw over the decoration.
    let Some(title_lane) = studio
        .apply(Command::AddTrack { bottom: false })
        .and_then(|id| id.typed::<LaneId>())
    else {
        return Err("无法新增字幕轨".into());
    };
    let mut title = Title::default();
    title.content = caption.trim().to_owned();
    title.font_family = if meta.font_family.trim().is_empty() {
        default_font()
    } else {
        meta.font_family.trim().to_owned()
    };
    title.font_size = meta.font_size.clamp(0.005, 1.0);
    title.font_weight = meta.font_weight.clamp(100.0, 900.0);
    title.italic = meta.italic;
    title.color = doc_view::parse_hex(&meta.color).unwrap_or(Color::WHITE);
    title.tracking = meta.tracking;
    title.shadow = meta.shadow;
    title.stroke_width = meta.stroke_width.max(0.0);
    title.stroke_color = doc_view::parse_hex(&meta.stroke_color).unwrap_or(Color::BLACK);
    title.align = TextAlign::Center;
    title.case = TextCase::Original;
    title.max_width = 0.86;
    let Some(id) = studio.apply_making(Command::AddTextClip {
        start,
        len: Some(len),
        lane: Some(title_lane),
        above: false,
        offset_y: Some(meta.offset_y),
        title: Some(title),
    }) else {
        return Err("无法放置字幕文字".into());
    };
    studio.selection = vec![id];
    Ok(())
}

pub(super) fn bind(app: &App) {
    app.global::<AeTemplates>().on_refresh(|| {
        host::Shell::with(|_shell, app| {
            refresh(&app);
        });
    });
    app.global::<AeTemplates>().on_choose(|index| {
        host::Shell::with(|_shell, app| {
            choose(&app, index);
        });
    });
    app.global::<AeTemplates>().on_apply(|| {
        host::Shell::with(|shell, app| {
            let ui = app.global::<AeTemplates>();
            let caption = ui.get_caption().to_string();
            let index = ui.get_selected();
            let lib = locked_lib();
            if caption.trim().is_empty() {
                ui.set_status("请先输入字幕文字".into());
                return;
            }
            let Some(entry) = (index >= 0)
                .then(|| lib.get(index as usize))
                .flatten()
                .cloned()
            else {
                ui.set_status("请先选择一个模板".into());
                return;
            };
            let mut studio = shell.studio.borrow_mut();
            if studio.session.is_none() {
                studio.notify("请先打开工程", true);
                ui.set_status("请先打开工程".into());
                studio.publish(&app, &shell.models);
                return;
            }
            match place(&mut studio, &entry, &caption) {
                Ok(()) => {
                    let msg = format!(
                        "已叠加 AE 模板「{}」：装饰动画 + 可编辑字幕",
                        entry.meta.name
                    );
                    ui.set_status(msg.clone().into());
                    studio.notify(&msg, false);
                }
                Err(e) => {
                    studio.notify(&e, true);
                    ui.set_status(e.into());
                }
            }
            studio.publish(&app, &shell.models);
        });
    });
    refresh(app);
}

#[cfg(test)]
mod tests {
    use super::Meta;

    #[test]
    fn parses_a_baked_template() {
        let text = r##"{
            "id":"atom-simple-01","name":"极简标题 01","provider":"AtomX","group":"Simple Titles",
            "seconds":4.0,"decor":"decor.mov","preview":"preview.png","fontFamily":"Microsoft YaHei",
            "fontSize":0.0567,"fontWeight":700,"color":"#ffffff","offsetY":0.02,"tracking":0.001,
            "shadow":true,"strokeWidth":0.0,"strokeColor":"#000000","sample":"字幕示例"
        }"##;
        let meta: Meta = serde_json::from_str(text).expect("baked template parses");
        assert_eq!(meta.id, "atom-simple-01");
        assert_eq!(meta.provider, "AtomX");
        assert!((meta.seconds - 4.0).abs() < 1e-9);
        assert_eq!(meta.font_family, "Microsoft YaHei");
        assert!((meta.font_size - 0.0567).abs() < 1e-9);
    }

    #[test]
    fn missing_optional_fields_take_defaults() {
        let text = r#"{"id":"x","name":"X","provider":"FxMonster","seconds":2.5}"#;
        let meta: Meta = serde_json::from_str(text).expect("defaults");
        assert_eq!(meta.decor, "decor.mov");
        assert_eq!(meta.font_family, "Microsoft YaHei");
        assert_eq!(meta.font_weight, 700.0);
        assert_eq!(meta.color, "#ffffff");
    }
}
