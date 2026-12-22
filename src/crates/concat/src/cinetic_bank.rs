// SPDX-License-Identifier: AGPL-3.0-or-later
//! Cinetic scenes: run a Python/Skia script through the external Cinetic
//! runtime, show a still preview in the panel, and render a full MP4 that is
//! placed above the playhead like a Lottie overlay.
use crate::{
    doc_view, host,
    studio::Studio,
    ui::{App, CineticBank},
};
use concat_doc::{
    commands::Command,
    model::{LaneId, MediaId},
};
use concat_host::{
    cinetic::{self, OutputKind, Runtime},
    media::{self, MediaSummary},
};
use slint::ComponentHandle;
use std::path::{Path, PathBuf};

fn stem(file: &str) -> String {
    Path::new(file)
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("Cinetic")
        .to_owned()
}

fn place(studio: &mut Studio, info: MediaSummary, name: &str, at: f64) {
    let found = doc_view::media_at_path(studio.committed(), &info.path).map(|(id, _)| id);
    let Some(media) = found.or_else(|| {
        let mut media = info.to_new_media();
        media.name = format!("Cinetic · {name}.mp4");
        studio
            .apply(Command::AddMedia { media })?
            .typed::<MediaId>()
    }) else {
        studio.notify("Cinetic 素材导入失败", true);
        return;
    };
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
        studio.notify("已添加 Cinetic 动效图层", false);
    } else {
        studio.notify("Cinetic 成片已在素材库，请手动拖入时间线", true);
    }
}

fn initial_prefill(app: &App) {
    let ui = app.global::<CineticBank>();
    match Runtime::detect() {
        Ok(runtime) => {
            if ui.get_file().trim().is_empty() {
                let jump = runtime.root.join("examples").join("jump").join("ink.py");
                if jump.is_file() {
                    ui.set_file(jump.to_string_lossy().to_string().into());
                    ui.set_args("--ink Cobalt".into());
                    ui.set_frame("270".into());
                }
            }
            ui.set_status(format!("已找到 Cinetic：{}", runtime.root.display()).into());
        }
        Err(error) => {
            ui.set_status(format!("未检测到 Cinetic：{error}").into());
        }
    }
}

pub(super) fn bind(app: &App) {
    initial_prefill(app);

    app.global::<CineticBank>().on_pick(|| {
        host::pick_files_then(
            "选择 Cinetic 场景脚本".to_owned(),
            Some(("Cinetic 脚本".to_owned(), &["py"])),
            |studio, app, models, paths| {
                if let Some(path) = paths.first() {
                    let ui = app.global::<CineticBank>();
                    ui.set_file(path.to_string_lossy().to_string().into());
                    ui.set_has_preview(false);
                    ui.set_status("".into());
                }
                studio.publish(app, models);
            },
        );
    });

    app.global::<CineticBank>().on_still(|| {
        host::Shell::with(|shell, app| {
            let ui = app.global::<CineticBank>();
            if ui.get_busy() {
                return;
            }
            let mut studio = shell.studio.borrow_mut();
            let Some(root) = studio.session.as_ref().map(|s| PathBuf::from(s.path())) else {
                studio.notify("请先打开工程", true);
                studio.publish(&app, &shell.models);
                return;
            };
            let file = ui.get_file().trim().to_owned();
            let script = PathBuf::from(&file);
            if file.is_empty() || !script.is_file() {
                studio.notify("请选择存在的 Cinetic 脚本（.py）", true);
                studio.publish(&app, &shell.models);
                return;
            }
            let frame_raw = ui.get_frame().trim().to_owned();
            let frame = match frame_raw.parse::<u32>() {
                Ok(value) if value <= 100_000 => value,
                _ => {
                    studio.notify("预览帧号需为 0–100000 的整数", true);
                    studio.publish(&app, &shell.models);
                    return;
                }
            };
            let args = cinetic::parse_args(&ui.get_args());
            let epoch = host::project_epoch();
            ui.set_busy(true);
            ui.set_status("正在渲染 Cinetic 单帧…".into());
            host::spawn_long(
                move || -> Result<PathBuf, String> {
                    let runtime = Runtime::detect()?;
                    cinetic::render_cached(
                        &runtime,
                        &root,
                        &script,
                        &args,
                        OutputKind::Still,
                        Some(frame),
                    )
                },
                move |studio, app, models, result| {
                    let ui = app.global::<CineticBank>();
                    ui.set_busy(false);
                    if epoch != host::project_epoch() {
                        return;
                    }
                    match result {
                        Ok(path) => match slint::Image::load_from_path(&path) {
                            Ok(image) => {
                                ui.set_preview(image);
                                ui.set_has_preview(true);
                                ui.set_status(format!("预览已更新：{}", path.display()).into());
                            }
                            Err(error) => {
                                ui.set_status(format!("预览图已生成，但加载失败：{error}").into());
                                studio.notify("Cinetic 预览图加载失败", true);
                            }
                        },
                        Err(error) => {
                            ui.set_status(format!("渲染失败：{error}").into());
                            studio.notify(&error, true);
                        }
                    }
                    studio.publish(app, models);
                },
            );
        });
    });

    app.global::<CineticBank>().on_render(|| {
        host::Shell::with(|shell, app| {
            let ui = app.global::<CineticBank>();
            if ui.get_busy() {
                return;
            }
            let mut studio = shell.studio.borrow_mut();
            let Some(root) = studio.session.as_ref().map(|s| PathBuf::from(s.path())) else {
                studio.notify("请先打开工程", true);
                studio.publish(&app, &shell.models);
                return;
            };
            let file = ui.get_file().trim().to_owned();
            let script = PathBuf::from(&file);
            if file.is_empty() || !script.is_file() {
                studio.notify("请选择存在的 Cinetic 脚本（.py）", true);
                studio.publish(&app, &shell.models);
                return;
            }
            let args = cinetic::parse_args(&ui.get_args());
            let at = f64::from(studio.playhead.max(0.0));
            let epoch = host::project_epoch();
            let name = stem(&file);
            ui.set_busy(true);
            ui.set_status("正在渲染 Cinetic 整片（首次可能需数分钟）…".into());
            host::spawn_long(
                move || -> Result<(PathBuf, MediaSummary), String> {
                    let runtime = Runtime::detect()?;
                    let path = cinetic::render_cached(
                        &runtime,
                        &root,
                        &script,
                        &args,
                        OutputKind::Video,
                        None,
                    )?;
                    let info = media::probe(&path.to_string_lossy())
                        .map_err(|error| format!("Cinetic 成片已生成，但媒体探测失败：{error}"))?;
                    Ok((path, info))
                },
                move |studio, app, models, result| {
                    let ui = app.global::<CineticBank>();
                    ui.set_busy(false);
                    if epoch != host::project_epoch() {
                        return;
                    }
                    match result {
                        Ok((path, info)) => {
                            place(studio, info, &name, at);
                            ui.set_status(format!("成片已就绪：{}", path.display()).into());
                        }
                        Err(error) => {
                            ui.set_status(format!("渲染失败：{error}").into());
                            studio.notify(&error, true);
                        }
                    }
                    studio.publish(app, models);
                },
            );
        });
    });
}