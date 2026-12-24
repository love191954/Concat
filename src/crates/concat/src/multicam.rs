// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! Multicam groups.
//!
//! The director desk (`tools/multicam`) writes a `multicam.json` beside the
//! project it generates. It lists the angles (file, media id and sync
//! offset) and, per timeline, the lane that holds the cut shots and the
//! lanes that hold the original angle sources. This module reads that
//! sidecar and serves the 多机位 page: switch the selected cut shot to
//! another angle (`replaceClipMedia` with the angle's source start) and
//! fold the angle lanes in or out (`setTrackFlag` visible).

use crate::{
    doc_view, host,
    ui::{App, Multicam},
};
use concat_doc::commands::Command;
use concat_doc::model::{Content, ItemId, LaneId, MediaId};
use serde::Deserialize;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};

/// The angle lanes folded away in the timeline right now. `tracks::rows`
/// leaves them out of the panel; the clips stay in the document and still
/// take part in saving.
static FOLDED: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

pub(crate) fn is_folded(id: &LaneId) -> bool {
    FOLDED
        .lock()
        .map(|set| set.contains(&id.to_string()))
        .unwrap_or(false)
}

fn clear_folded() {
    if let Ok(mut set) = FOLDED.lock() {
        set.clear();
    }
}

fn fold_lanes(lanes: &[String]) {
    if let Ok(mut set) = FOLDED.lock() {
        set.clear();
        for id in lanes {
            set.insert(id.clone());
        }
    }
}

#[derive(Clone, Default, Deserialize)]
struct Angle {
    #[serde(default)]
    name: String,
    #[serde(default)]
    offset: f64,
    #[serde(default, rename = "mediaId")]
    media_id: String,
}

#[derive(Clone, Default, Deserialize)]
struct Tab {
    #[serde(default, rename = "timelineId")]
    timeline_id: String,
    #[serde(default)]
    name: String,
    #[serde(default, rename = "shotLane")]
    shot_lane: String,
    #[serde(default, rename = "angleLanes")]
    angle_lanes: Vec<String>,
    /// True (or absent) while the angle lanes are folded away.
    #[serde(default)]
    folded: Option<bool>,
}

#[derive(Clone, Default, Deserialize)]
struct Meta {
    #[serde(default)]
    angles: Vec<Angle>,
    #[serde(default)]
    tabs: Vec<Tab>,
}

type Cached = Option<(String, u64, u64, Option<Meta>)>;

static CACHE: Mutex<Cached> = Mutex::new(None);

fn meta(studio: &crate::studio::Studio) -> Option<Meta> {
    let dir = studio.session.as_ref().map(|s| PathBuf::from(s.path()))?;
    let file = dir.join("multicam.json");
    let stat = std::fs::metadata(&file).ok()?;
    let len = stat.len();
    let stamp = stat
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let key = file.to_string_lossy().into_owned();
    if let Ok(cache) = CACHE.lock() {
        if let Some((path, seen_stamp, seen_len, data)) = cache.as_ref() {
            if path == &key && *seen_stamp == stamp && *seen_len == len {
                return data.clone();
            }
        }
    }
    let data = std::fs::read_to_string(&file)
        .ok()
        .and_then(|text| serde_json::from_str::<Meta>(&text).ok());
    if let Ok(mut cache) = CACHE.lock() {
        *cache = Some((key, stamp, len, data.clone()));
    }
    data
}

fn reset(ui: &Multicam) {
    clear_folded();
    if ui.get_active() {
        ui.set_active(false);
    }
    if !ui.get_group().is_empty() {
        ui.set_group("".into());
    }
    if ui.get_angles().row_count() > 0 {
        ui.set_angles(ModelRc::new(VecModel::<SharedString>::default()));
    }
    if ui.get_angle() != -1 {
        ui.set_angle(-1);
    }
    if ui.get_expanded() {
        ui.set_expanded(false);
    }
}

/// Only change a property when it differs, so scrubbing (which republishes
/// the lanes every frame) does not rebuild the angle buttons needlessly.
fn set_angles(ui: &Multicam, labels: &[SharedString]) {
    let current = ui.get_angles();
    let same = current.row_count() == labels.len()
        && labels
            .iter()
            .enumerate()
            .all(|(i, label)| current.row_data(i).as_deref() == Some(label.as_str()));
    if !same {
        ui.set_angles(ModelRc::new(VecModel::from(labels.to_vec())));
    }
}

/// Reads the multicam sidecar of the open project and tells the 多机位 page
/// what the showing timeline and the selection mean to it.
pub fn publish(studio: &crate::studio::Studio, app: &App) {
    let ui = app.global::<Multicam>();
    let doc = studio.doc();
    let Some(meta) = meta(studio) else {
        reset(&ui);
        return;
    };
    let Some(seq) = doc_view::showing(doc) else {
        reset(&ui);
        return;
    };
    let seq = seq.to_string();
    let Some(tab) = meta.tabs.iter().find(|t| t.timeline_id == seq) else {
        reset(&ui);
        return;
    };
    if !ui.get_active() {
        ui.set_active(true);
    }
    let group = format!("{} · {} 机位", tab.name, meta.angles.len());
    if ui.get_group().as_str() != group.as_str() {
        ui.set_group(group.into());
    }
    let labels: Vec<SharedString> = meta
        .angles
        .iter()
        .enumerate()
        .map(|(i, a)| format!("机位 {} · {}", i + 1, a.name).into())
        .collect();
    set_angles(&ui, &labels);
    // Collapsed unless the sidecar says otherwise: the angle lanes stay out
    // of the timeline rows while folded (`tracks::rows` asks `is_folded`).
    let folded = tab.folded.unwrap_or(true) && !tab.angle_lanes.is_empty();
    if folded {
        fold_lanes(&tab.angle_lanes);
    } else {
        clear_folded();
    }
    if ui.get_expanded() != !folded {
        ui.set_expanded(!folded);
    }
    let angle = if studio.selection.len() == 1 {
        doc_view::item_by(doc, &studio.selection[0])
            .and_then(|item| {
                if item.lane.to_string() != tab.shot_lane {
                    return None;
                }
                let Content::Media(cut) = &item.content else {
                    return None;
                };
                let media = cut.media.to_string();
                meta.angles
                    .iter()
                    .position(|a| a.media_id == media)
                    .map(|i| i as i32)
            })
            .unwrap_or(-1)
    } else {
        -1
    };
    if ui.get_angle() != angle {
        ui.set_angle(angle);
    }
}

fn switch_angle(studio: &mut crate::studio::Studio, app: &App, index: i32) {
    let ui = app.global::<Multicam>();
    let Some(meta) = meta(studio) else {
        ui.set_status("当前工程没有多机位组合".into());
        return;
    };
    let Some(k) = (index >= 0)
        .then_some(index as usize)
        .filter(|k| *k < meta.angles.len())
    else {
        ui.set_status("机位不存在".into());
        return;
    };
    let Some(seq) = doc_view::showing(studio.doc()) else {
        return;
    };
    let seq = seq.to_string();
    let Some(tab) = meta.tabs.iter().find(|t| t.timeline_id == seq).cloned() else {
        ui.set_status("这条时间线没有多机位组合".into());
        return;
    };
    if studio.selection.len() != 1 {
        ui.set_status("请先在时间线上选中一个切好的镜头".into());
        return;
    }
    let id_text = studio.selection[0].clone();
    let angle = meta.angles[k].clone();
    let (item_id, start_secs, current_media) = {
        let doc = studio.doc();
        let Some(item) = doc_view::item_by(doc, &id_text) else {
            ui.set_status("请先在时间线上选中一个切好的镜头".into());
            return;
        };
        if item.lane.to_string() != tab.shot_lane {
            ui.set_status("选中的不是「多机位组合」轨道上的镜头".into());
            return;
        }
        let Content::Media(cut) = &item.content else {
            ui.set_status("选中的不是镜头片段".into());
            return;
        };
        match doc_view::parse::<ItemId>(&id_text) {
            Some(id) => (id, doc_view::secs(item.start), cut.media.to_string()),
            None => return,
        }
    };
    if current_media == angle.media_id {
        ui.set_status(format!("这个镜头已经是 机位 {}", k + 1).into());
        return;
    }
    let Some(media_id) = doc_view::parse::<MediaId>(&angle.media_id) else {
        ui.set_status("找不到机位素材".into());
        return;
    };
    let file = {
        let doc = studio.doc();
        doc_view::media(doc, media_id).cloned()
    };
    let Some(file) = file else {
        ui.set_status("找不到机位素材".into());
        return;
    };
    let source = doc_view::tick((start_secs + angle.offset).max(0.0));
    let _ = studio.apply(Command::ReplaceClipMedia {
        item: item_id,
        file,
        enhanced: false,
        copy_start: doc_view::dur(0.0),
        source_start: Some(source),
    });
    let ok = doc_view::item_by(studio.doc(), &id_text).is_some_and(|item| {
        matches!(&item.content, Content::Media(cut) if cut.media.to_string() == angle.media_id)
    });
    ui.set_status(if ok {
        format!("已切换为 机位 {}", k + 1).into()
    } else {
        "切换失败（详见右下角提示）".into()
    });
}

fn toggle_expanded(studio: &mut crate::studio::Studio, app: &App) {
    let ui = app.global::<Multicam>();
    let Some(meta) = meta(studio) else {
        return;
    };
    let Some(seq) = doc_view::showing(studio.doc()) else {
        return;
    };
    let seq = seq.to_string();
    let Some(tab) = meta.tabs.iter().find(|t| t.timeline_id == seq).cloned() else {
        return;
    };
    if tab.angle_lanes.is_empty() {
        return;
    }
    let was_folded = tab.folded.unwrap_or(true);
    let to_folded = !was_folded;
    // Flip the sidecar so the fold survives closing and reopening the
    // project, then drop the meta cache (same-second writes keep mtime).
    if let Some(dir) = studio.session.as_ref().map(|s| PathBuf::from(s.path())) {
        let file = dir.join("multicam.json");
        if let Ok(text) = std::fs::read_to_string(&file) {
            let mut value: serde_json::Value = match serde_json::from_str(&text) {
                Ok(value) => value,
                Err(_) => return,
            };
            if let Some(tabs) = value.get_mut("tabs").and_then(|v| v.as_array_mut()) {
                for entry in tabs {
                    if entry.get("timelineId").and_then(|v| v.as_str())
                        == Some(tab.timeline_id.as_str())
                    {
                        entry["folded"] = serde_json::Value::Bool(to_folded);
                    }
                }
            }
            let _ = std::fs::write(&file, serde_json::to_string(&value).unwrap_or(text));
            if let Ok(mut cache) = CACHE.lock() {
                *cache = None;
            }
        }
    }
    if to_folded {
        fold_lanes(&tab.angle_lanes);
    } else {
        clear_folded();
    }
    ui.set_status(if to_folded {
        "已收起组合：只显示切好的镜头".into()
    } else {
        "已展开组合：机位原片显示在切镜轨下方".into()
    });
}

pub(super) fn bind(app: &App) {
    let ui = app.global::<Multicam>();
    ui.on_switch_angle(move |index| {
        host::Shell::with(|shell, app| {
            let mut studio = shell.studio.borrow_mut();
            switch_angle(&mut studio, &app, index);
            studio.publish(&app, &shell.models);
        });
    });
    ui.on_toggle_expanded(move || {
        host::Shell::with(|shell, app| {
            let mut studio = shell.studio.borrow_mut();
            toggle_expanded(&mut studio, &app);
            studio.publish(&app, &shell.models);
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folded_lanes() -> Vec<String> {
        let set = FOLDED.lock().expect("fold state");
        let mut ids: Vec<String> = set.iter().cloned().collect();
        ids.sort();
        ids
    }

    #[test]
    fn folding_replaces_what_was_folded_before() {
        let lane = "t7".parse::<LaneId>().expect("a lane id");
        let other = "t8".parse::<LaneId>().expect("a lane id");

        fold_lanes(&[lane.to_string()]);
        assert_eq!(folded_lanes(), [lane.to_string()]);
        assert!(is_folded(&lane));
        assert!(!is_folded(&other));

        // Only one timeline shows at a time: folding its group replaces the
        // lanes of the one before, so no lane stays hidden by accident.
        fold_lanes(&[other.to_string()]);
        assert_eq!(folded_lanes(), [other.to_string()]);
        assert!(!is_folded(&lane));
        assert!(is_folded(&other));

        clear_folded();
        assert!(folded_lanes().is_empty());
        assert!(!is_folded(&other));
    }

    #[test]
    fn a_sidecar_reads_the_names_the_director_desk_writes() {
        let meta: Meta = serde_json::from_str(
            r#"{
                "angles": [
                    {"name": "主机位", "offset": -0.5, "mediaId": "m3"},
                    {"name": "侧机位", "mediaId": "m4"}
                ],
                "tabs": [
                    {"timelineId": "tl1", "name": "正片", "shotLane": "t1",
                     "angleLanes": ["t2", "t3"], "folded": false},
                    {"timelineId": "tl2", "name": "备用", "shotLane": "t4", "angleLanes": []}
                ]
            }"#,
        )
        .expect("the sidecar");
        assert_eq!(meta.angles.len(), 2);
        assert_eq!(meta.angles[0].name, "主机位");
        assert_eq!(meta.angles[0].offset, -0.5);
        assert_eq!(meta.angles[0].media_id, "m3");
        // What the sidecar leaves out is the zero value, not an error.
        assert_eq!(meta.angles[1].offset, 0.0);
        assert_eq!(meta.tabs[0].timeline_id, "tl1");
        assert_eq!(meta.tabs[0].shot_lane, "t1");
        assert_eq!(meta.tabs[0].angle_lanes, ["t2", "t3"]);
        assert_eq!(meta.tabs[0].folded, Some(false));
        // Absent means folded away: the angle lanes stay out of the panel.
        assert_eq!(meta.tabs[1].folded, None);
        assert!(meta.tabs[1].angle_lanes.is_empty());
    }

    #[test]
    fn a_sidecar_without_angles_or_tabs_is_still_read() {
        let meta: Meta = serde_json::from_str("{}").expect("an empty sidecar");
        assert!(meta.angles.is_empty() && meta.tabs.is_empty());
        // Text that is not a sidecar at all is not one.
        assert!(serde_json::from_str::<Meta>("not json").is_err());
    }
}
