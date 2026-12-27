// SPDX-License-Identifier: AGPL-3.0-or-later
//! Render built-in compositions away from the UI. Project files supply data only.
use crate::{
    doc_view, host,
    studio::Studio,
    ui::{App, MotionBank},
};
use concat_doc::{
    commands::Command,
    model::{LaneId, MediaId},
};
use concat_host::media::{self, MediaSummary};
use slint::ComponentHandle;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command as Process, Stdio},
};

#[derive(serde::Serialize, serde::Deserialize)]
struct Settings {
    kind: i32,
    title: String,
    sub: String,
    font: i32,
    color: i32,
    speed: i32,
    #[serde(default = "default_spring")]
    spring: i32,
    seconds: i32,
    width: u32,
    height: u32,
    fps: String,
}

fn default_spring() -> i32 {
    1
}

impl Settings {
    fn validate(&self) -> Result<(), String> {
        if !(0..12).contains(&self.kind)
            || !(0..3).contains(&self.font)
            || !(0..4).contains(&self.color)
            || !(0..3).contains(&self.speed)
            || !(0..4).contains(&self.spring)
            || !(2..=12).contains(&self.seconds)
            || self.seconds % 2 != 0
        {
            return Err("模板参数不正确".into());
        }
        if self.title.trim().is_empty()
            || self.title.chars().count() > 60
            || self.sub.chars().count() > 140
        {
            return Err("请输入 1–60 字主标题，副标题最多 140 字".into());
        }
        if self.kind == 3 && !self.title.bytes().any(|b| b.is_ascii_digit()) {
            return Err("请在标题中输入数字，例如 98.6%".into());
        }
        if self.kind == 4 {
            let rows: Vec<_> = self.sub.split([',', '，', ';', '；']).collect();
            if rows.len() > 5
                || !rows.iter().all(|row| {
                    row.split_once([':', '：']).is_some_and(|(k, v)| {
                        !k.trim().is_empty()
                            && v.trim()
                                .parse::<f64>()
                                .is_ok_and(|v| v.is_finite() && v >= 0.)
                    })
                })
            {
                return Err("请输入 1–5 组非负数，例如 一月:35,二月:62".into());
            }
        }
        if self.kind == 10 {
            let rows: Vec<_> = self.sub.split([',', '，', ';', '；']).collect();
            if rows.is_empty()
                || rows.len() > 3
                || !rows.iter().all(|row| {
                    row.split_once([':', '：']).is_some_and(|(k, v)| {
                        !k.trim().is_empty()
                            && v.trim()
                                .trim_end_matches('%')
                                .parse::<f64>()
                                .is_ok_and(|v| v.is_finite())
                    })
                })
            {
                return Err("请输入 1–3 组「指标:数值」，例如 转化率:38%".into());
            }
        }
        Ok(())
    }
}

fn restore(studio: &Studio, app: &App) -> Option<()> {
    let doc = studio.committed();
    let item = doc_view::item_by(doc, studio.selection.first()?)?;
    let path = Path::new(&doc_view::media_of(doc, item)?.path);
    if path.file_name()? != "overlay.mov" {
        return None;
    }
    let src = path.with_file_name("motion.json");
    if fs::metadata(&src).ok()?.len() > 16384 {
        return None;
    }
    let s: Settings = serde_json::from_slice(&fs::read(src).ok()?).ok()?;
    s.validate().ok()?;
    let ui = app.global::<MotionBank>();
    ui.set_preset(s.kind);
    ui.set_palette(s.color);
    ui.set_face(s.font);
    ui.set_pace(s.speed);
    ui.set_spring(s.spring);
    ui.set_length_index(s.seconds / 2 - 1);
    ui.set_headline(s.title.into());
    ui.set_detail(s.sub.into());
    Some(())
}

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn render(root: &Path, s: &Settings) -> Result<MediaSummary, String> {
    let data = serde_json::to_vec(s).map_err(|e| e.to_string())?;
    let key = format!("v2-{:016x}", media::fnv1a(&data));
    let target = root.join("motion").join(&key);
    let file = target.join("overlay.mov");
    let probe = || media::probe(&file.to_string_lossy());
    if file.is_file()
        && fs::read(target.join("motion.json")).ok().as_ref() == Some(&data)
        && let Ok(info) = probe()
        && info.video.is_some()
    {
        return Ok(info);
    }
    let io = |e: std::io::Error| format!("动态包装：{e}");
    let exe = std::env::current_exe().map_err(io)?;
    let dir = exe.parent().ok_or("找不到安装目录")?.join("motion");
    let node = dir.join("node.exe");
    if !node.is_file() {
        return Err("请安装完整的 Windows 个人版 0.6 或更高版本".into());
    }
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let tmp = std::env::temp_dir().join(format!("concat-motion-{}-{nonce}", std::process::id()));
    fs::create_dir(&tmp).map_err(io)?;
    let scratch = Scratch(tmp);
    fs::write(scratch.0.join("motion.json"), &data).map_err(io)?;
    let mut cmd = Process::new(node);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let out = cmd
        .current_dir(&dir)
        .arg(dir.join("motion.mjs"))
        .arg(&scratch.0)
        .stdin(Stdio::null())
        .env_remove("NODE_OPTIONS")
        .env_remove("NODE_PATH")
        .env_remove("HYPERFRAMES_BROWSER_PATH")
        .output()
        .map_err(io)?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        log::warn!("motion: {err} {}", String::from_utf8_lossy(&out.stdout));
        return Err("包装渲染失败，请检查 Edge 或 Chrome 和剩余磁盘空间，详情见日志".into());
    }
    fs::create_dir_all(&target).map_err(io)?;
    let part = target.join(format!("{nonce}.part"));
    fs::copy(scratch.0.join("overlay.mov"), &part).map_err(io)?;
    fs::write(target.join("motion.json"), data).map_err(io)?;
    fs::rename(part, &file).map_err(io)?;
    probe()
}

fn place(studio: &mut Studio, info: MediaSummary, name: &str, insert: bool, at: f64) {
    let found = doc_view::media_at_path(studio.committed(), &info.path).map(|(id, _)| id);
    let Some(media) = found.or_else(|| {
        let mut media = info.to_new_media();
        media.name = format!("包装 · {name}.mov");
        studio
            .apply(Command::AddMedia { media })?
            .typed::<MediaId>()
    }) else {
        studio.notify("素材导入失败", true);
        return;
    };
    if !insert {
        studio.close_source();
        studio.preview_media(&media.to_string(), -1);
        studio.source_toggle();
        return;
    }
    studio.close_source();
    if let Some(lane) = studio
        .apply(Command::AddTrack { bottom: false })
        .and_then(|id| id.typed::<LaneId>())
        && let Some(id) = studio.apply_making(Command::AddClip {
            media,
            lane,
            start: doc_view::tick(at),
            ripple: false,
        })
    {
        studio.selection = vec![id];
        studio.notify("已添加透明包装图层", false);
    } else {
        studio.notify("包装已在素材库，请手动拖入时间线", true);
    }
}

pub(super) fn bind(app: &App) {
    app.global::<MotionBank>().on_restore(|| {
        host::Shell::with(|shell, app| {
            let mut studio = shell.studio.borrow_mut();
            if restore(&studio, &app).is_none() {
                studio.notify("请在时间线上选中本版生成的包装片段", true);
            }
            studio.publish(&app, &shell.models);
        })
    });
    app.global::<MotionBank>().on_generate(|insert| {
        host::Shell::with(|shell, app| {
            let ui = app.global::<MotionBank>();
            if ui.get_busy() {
                return;
            }
            let mut studio = shell.studio.borrow_mut();
            let Some(root) = studio.session.as_ref().map(|s| PathBuf::from(s.path())) else {
                studio.notify("请先打开工程", true);
                studio.publish(&app, &shell.models);
                return;
            };
            let (width, height) = doc_view::frame_size(studio.committed());
            let rate = doc_view::frame_rate(studio.committed());
            let fps = if rate.den() == 1 {
                rate.num().to_string()
            } else {
                format!("{}/{}", rate.num(), rate.den())
            };
            let s = Settings {
                kind: ui.get_preset(),
                title: ui.get_headline().to_string(),
                sub: ui.get_detail().to_string(),
                font: ui.get_face(),
                color: ui.get_palette(),
                speed: ui.get_pace(),
                spring: ui.get_spring(),
                seconds: 2 + 2 * ui.get_length_index(),
                width,
                height,
                fps,
            };
            if let Err(e) = s.validate() {
                studio.notify(&e, true);
                studio.publish(&app, &shell.models);
                return;
            }
            let at = f64::from(studio.playhead.max(0.0));
            let epoch = host::project_epoch();
            let name = s.title.clone();
            ui.set_busy(true);
            host::spawn_long(
                move || render(&root, &s),
                move |studio, app, models, result| {
                    app.global::<MotionBank>().set_busy(false);
                    if epoch != host::project_epoch() {
                        return;
                    }
                    match result {
                        Ok(info) => place(studio, info, &name, insert, at),
                        Err(e) => studio.notify(&e, true),
                    }
                    studio.publish(app, models);
                },
            );
        })
    });
}

#[cfg(test)]
mod tests {
    use super::Settings;

    fn sample(kind: i32, title: &str, sub: &str) -> Settings {
        Settings {
            kind,
            title: title.to_owned(),
            sub: sub.to_owned(),
            font: 0,
            color: 0,
            speed: 1,
            spring: 1,
            seconds: 4,
            width: 1920,
            height: 1080,
            fps: "30".to_owned(),
        }
    }

    #[test]
    fn every_new_template_accepts_its_example() {
        let examples = [
            (6, "把灵感剪成作品", "用镜头记录每一个高光"),
            (7, "@Concat 剪辑", "点个关注，更新不迷路"),
            (8, "今日看点", "城市更新 · 一线观察"),
            (9, "把灵感剪成作品", "—— 每一位创作者"),
            (10, "年度关键数据", "转化率:38%,复购率:62%,好评率:99%"),
            (11, "限时 5 折", "今晚 8 点开抢"),
        ];
        for (kind, title, sub) in examples {
            assert!(
                sample(kind, title, sub).validate().is_ok(),
                "kind {kind} should accept {title:?} / {sub:?}"
            );
        }
    }

    #[test]
    fn out_of_range_and_malformed_templates_are_refused() {
        assert!(sample(12, "标题", "副标题").validate().is_err());
        assert!(sample(6, " ", "副标题").validate().is_err());
        assert!(sample(10, "数据", "A:1,B:2,C:3,D:4").validate().is_err());
        assert!(sample(10, "数据", "转化率:高").validate().is_err());
    }

    #[test]
    fn stats_accept_percent_values_with_up_to_three_rows() {
        assert!(
            sample(10, "数据", "转化率:38%,复购率:62%")
                .validate()
                .is_ok()
        );
        assert!(
            sample(10, "数据", "转化率:38%,复购率:62%,好评率:99%")
                .validate()
                .is_ok()
        );
        assert!(sample(10, "数据", "完播:0.42").validate().is_ok());
    }

    #[test]
    fn spring_presets_validate_and_older_projects_default_to_standard() {
        for spring in 0..4 {
            let mut s = sample(6, "把灵感剪成作品", "用镜头记录每一个高光");
            s.spring = spring;
            assert!(s.validate().is_ok(), "spring {spring} should be accepted");
        }
        let mut bad = sample(6, "把灵感剪成作品", "用镜头记录每一个高光");
        bad.spring = 4;
        assert!(bad.validate().is_err());

        let old = r#"{"kind":6,"title":"旧工程","sub":"沿用标准弹簧","font":0,"color":0,"speed":1,"seconds":4,"width":1920,"height":1080,"fps":"30"}"#;
        let parsed: Settings = serde_json::from_str(old).expect("old motion.json should load");
        assert_eq!(parsed.spring, 1);
        assert!(parsed.validate().is_ok());
    }
}
