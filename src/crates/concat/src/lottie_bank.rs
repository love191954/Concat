// SPDX-License-Identifier: AGPL-3.0-or-later
//! Lottie import: renders a `.json` / `.lottie` animation to a transparent
//! MOV overlay through the bundled HyperFrames runtime (the same path the
//! built-in motion templates use) and places it above the playhead.
use crate::{
    doc_view, host,
    studio::Studio,
    ui::{App, LottieBank},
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

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Settings {
    file: String,
    width: u32,
    height: u32,
    fps: String,
    seconds: Option<f64>,
}

impl Settings {
    fn validate(&self) -> Result<(), String> {
        let path = Path::new(self.file.trim());
        if !path.is_file() {
            return Err("请选择存在的 Lottie 文件（.json 或 .lottie）".into());
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        if ext != "json" && ext != "lottie" {
            return Err("只支持 .json 与 .lottie 文件".into());
        }
        if !(16..=8192).contains(&self.width) || !(16..=8192).contains(&self.height) {
            return Err("画幅尺寸不正确".into());
        }
        let ok_fps = match self.fps.split_once('/') {
            Some((num, den)) => {
                num.parse::<u32>().is_ok_and(|n| n > 0) && den.parse::<u32>().is_ok_and(|d| d > 0)
            }
            None => self.fps.parse::<u32>().is_ok_and(|n| n > 0),
        };
        if !ok_fps {
            return Err("帧率不正确".into());
        }
        Ok(())
    }
}

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn render(root: &Path, s: &Settings) -> Result<MediaSummary, String> {
    let bytes = fs::read(s.file.trim()).map_err(|e| format!("读取 Lottie 文件失败：{e}"))?;
    if bytes.len() > 20 * 1024 * 1024 {
        return Err("Lottie 文件超过 20 MB，暂不支持".into());
    }
    let data = serde_json::to_vec(s).map_err(|e| e.to_string())?;
    let mut seed = data.clone();
    seed.extend_from_slice(&bytes);
    let key = format!("v1-{:016x}", media::fnv1a(&seed));
    let target = root.join("lottie").join(&key);
    let file = target.join("overlay.mov");
    let probe = || media::probe(&file.to_string_lossy());
    if file.is_file()
        && fs::read(target.join("lottie.json")).ok().as_ref() == Some(&data)
        && let Ok(info) = probe()
        && info.video.is_some()
    {
        return Ok(info);
    }
    let io = |e: std::io::Error| format!("Lottie 渲染：{e}");
    let exe = std::env::current_exe().map_err(io)?;
    let dir = exe.parent().ok_or("找不到安装目录")?.join("motion");
    let node = dir.join("node.exe");
    if !node.is_file() {
        return Err("请安装完整的 Windows 个人版（需要内置 motion 运行时）".into());
    }
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let tmp = std::env::temp_dir().join(format!("concat-lottie-{}-{nonce}", std::process::id()));
    fs::create_dir(&tmp).map_err(io)?;
    let scratch = Scratch(tmp);
    fs::write(scratch.0.join("lottie.json"), &data).map_err(io)?;
    let mut cmd = Process::new(node);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let out = cmd
        .current_dir(&dir)
        .arg(dir.join("lottie.mjs"))
        .arg(&scratch.0)
        .stdin(Stdio::null())
        .env_remove("NODE_OPTIONS")
        .env_remove("NODE_PATH")
        .env_remove("HYPERFRAMES_BROWSER_PATH")
        .output()
        .map_err(io)?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        log::warn!("lottie: {err} {}", String::from_utf8_lossy(&out.stdout));
        return Err(
            "Lottie 渲染失败，请检查文件是否有效、Edge/Chrome 与剩余磁盘空间，详情见日志".into(),
        );
    }
    fs::create_dir_all(&target).map_err(io)?;
    let part = target.join(format!("{nonce}.part"));
    fs::copy(scratch.0.join("overlay.mov"), &part).map_err(io)?;
    fs::write(target.join("lottie.json"), data).map_err(io)?;
    fs::rename(part, &file).map_err(io)?;
    probe()
}

fn place(studio: &mut Studio, info: MediaSummary, name: &str, insert: bool, at: f64) {
    let found = doc_view::media_at_path(studio.committed(), &info.path).map(|(id, _)| id);
    let Some(media) = found.or_else(|| {
        let mut media = info.to_new_media();
        media.name = format!("Lottie · {name}.mov");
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
        studio.notify("已添加 Lottie 透明动画图层", false);
    } else {
        studio.notify("Lottie 动画已在素材库，请手动拖入时间线", true);
    }
}

fn stem(file: &str) -> String {
    Path::new(file)
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("动画")
        .to_owned()
}

pub(super) fn bind(app: &App) {
    app.global::<LottieBank>().on_pick(|| {
        host::pick_files_then(
            "选择 Lottie 动画".to_owned(),
            Some(("Lottie 动画".to_owned(), &["json", "lottie"])),
            |studio, app, models, paths| {
                if let Some(path) = paths.first() {
                    app.global::<LottieBank>()
                        .set_file(path.to_string_lossy().to_string().into());
                }
                studio.publish(app, models);
            },
        );
    });
    app.global::<LottieBank>().on_render(move |insert| {
        host::Shell::with(|shell, app| {
            let ui = app.global::<LottieBank>();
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
            let file = ui.get_file().to_string();
            let seconds_raw = ui.get_seconds().trim().to_owned();
            let seconds = if seconds_raw.is_empty() {
                None
            } else {
                match seconds_raw.parse::<f64>() {
                    Ok(value) if (0.2..=30.0).contains(&value) => Some(value),
                    _ => {
                        studio.notify("时长需为 0.2–30 秒之间的数字，或留空使用动画原长", true);
                        studio.publish(&app, &shell.models);
                        return;
                    }
                }
            };
            let s = Settings {
                file: file.clone(),
                width,
                height,
                fps,
                seconds,
            };
            if let Err(e) = s.validate() {
                studio.notify(&e, true);
                studio.publish(&app, &shell.models);
                return;
            }
            let at = f64::from(studio.playhead.max(0.0));
            let epoch = host::project_epoch();
            let name = stem(&file);
            ui.set_busy(true);
            host::spawn_long(
                move || render(&root, &s),
                move |studio, app, models, result| {
                    app.global::<LottieBank>().set_busy(false);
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
        });
    });
}

#[cfg(test)]
mod tests {
    use super::Settings;
    use std::path::PathBuf;

    fn temp_file(name: &str, content: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("concat-lottie-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join(name);
        std::fs::write(&path, content).expect("write");
        path
    }

    #[test]
    fn accepts_existing_json_and_lottie_files() {
        for name in ["anim.json", "anim.lottie"] {
            let path = temp_file(name, "{}");
            let s = Settings {
                file: path.to_string_lossy().into_owned(),
                width: 1920,
                height: 1080,
                fps: "30000/1001".to_owned(),
                seconds: None,
            };
            assert!(s.validate().is_ok(), "{name}: {:?}", s.validate());
            let _ = std::fs::remove_file(path);
        }
    }

    #[test]
    fn refuses_missing_or_unsupported_files_and_bad_format() {
        let missing = Settings {
            file: "Z:\\nope\\anim.json".to_owned(),
            width: 1920,
            height: 1080,
            fps: "30".to_owned(),
            seconds: None,
        };
        assert!(missing.validate().unwrap_err().contains("存在"));
        let path = temp_file("anim.txt", "{}");
        let wrong = Settings {
            file: path.to_string_lossy().into_owned(),
            width: 1920,
            height: 1080,
            fps: "30".to_owned(),
            seconds: None,
        };
        assert!(wrong.validate().unwrap_err().contains("只支持"));
        // The parallel success case deletes anim.json when it finishes.
        let json = temp_file("invalid-settings.json", "{}");
        let mut bad_fps = wrong.clone();
        bad_fps.file = json.to_string_lossy().into_owned();
        bad_fps.fps = "30/0".to_owned();
        assert!(bad_fps.validate().unwrap_err().contains("帧率"));
        let mut bad_size = wrong.clone();
        bad_size.file = bad_fps.file.clone();
        bad_size.fps = "30".to_owned();
        bad_size.width = 4;
        assert!(bad_size.validate().unwrap_err().contains("画幅"));
        let _ = std::fs::remove_file(json);
        let _ = std::fs::remove_file(path);
    }
}
