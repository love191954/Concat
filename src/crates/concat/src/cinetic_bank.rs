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
    commands::{Command, ItemPatch},
    model::{ItemId, LaneId, MediaId},
};
use concat_host::{
    cinetic::{self, OutputKind, Runtime},
    media::{self, MediaSummary},
};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

pub(crate) fn stem(file: &str) -> String {
    Path::new(file)
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("Cinetic")
        .to_owned()
}

/// Import a rendered Cinetic clip and place it on a new top track at `at`,
/// with the chosen blend mode so dark-background motion graphics can screen
/// over the footage beneath instead of replacing it.
pub(crate) fn place(
    studio: &mut Studio,
    info: MediaSummary,
    name: &str,
    at: f64,
    blend_index: i32,
) -> bool {
    let found = doc_view::media_at_path(studio.committed(), &info.path).map(|(id, _)| id);
    let Some(media) = found.or_else(|| {
        let mut media = info.to_new_media();
        media.name = format!("Cinetic · {name}.mp4");
        studio
            .apply(Command::AddMedia { media })?
            .typed::<MediaId>()
    }) else {
        studio.notify("Cinetic 素材导入失败", true);
        return false;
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
        let mode = concat_core::Blend::ALL
            .get(blend_index.max(0) as usize)
            .copied()
            .unwrap_or_default();
        if let Some(item) = doc_view::parse::<ItemId>(&id) {
            let _ = studio.apply(Command::UpdateClip {
                item,
                patch: ItemPatch {
                    blend: Some(doc_view::doc_blend(mode)),
                    ..ItemPatch::default()
                },
            });
        }
        studio.selection = vec![id];
        studio.notify("已添加 Cinetic 动效图层", false);
        true
    } else {
        studio.notify("Cinetic 成片已在素材库，请手动拖入时间线", true);
        false
    }
}

fn scene_label(scene: &cinetic::Scene) -> String {
    format!("{} · {}", scene.name, scene.id)
}

fn scene_details(scene: &cinetic::Scene) -> String {
    if scene.description.trim().is_empty() {
        scene.name.clone()
    } else {
        scene.description.clone()
    }
}

fn load_scene(app: &App, runtime: &Runtime, scenes: &[cinetic::Scene], index: usize) {
    let Some(scene) = scenes.get(index) else {
        return;
    };
    let ui = app.global::<CineticBank>();
    ui.set_selected(index as i32);
    ui.set_file(scene.script.to_string_lossy().to_string().into());
    ui.set_args(cinetic::format_args(&scene.args).into());
    ui.set_frame(scene.preview_frame.to_string().into());
    ui.set_details(scene_details(scene).into());
    ui.set_has_preview(false);
    ui.set_status(
        format!("已选择场景：{}（{}）", scene.name, runtime.root.display()).into(),
    );
}

fn refresh_scenes(app: &App, select_first: bool) {
    let ui = app.global::<CineticBank>();
    match Runtime::detect() {
        Ok(runtime) => {
            let scenes = cinetic::scenes(&runtime);
            let labels: Vec<slint::SharedString> =
                scenes.iter().map(|scene| scene_label(scene).into()).collect();
            ui.set_scenes(ModelRc::new(VecModel::from(labels)));
            if scenes.is_empty() {
                ui.set_selected(-1);
                ui.set_details("".into());
                ui.set_status(
                    format!(
                        "已找到 Cinetic：{}（未发现场景清单，可直接选择 .py 脚本）",
                        runtime.root.display()
                    )
                    .into(),
                );
                return;
            }
            let current = ui.get_selected();
            let file_empty = ui.get_file().trim().is_empty();
            if select_first || (file_empty && current < 0) {
                load_scene(app, &runtime, &scenes, 0);
            } else if current >= 0 && (current as usize) < scenes.len() {
                let scene = &scenes[current as usize];
                ui.set_details(scene_details(scene).into());
                ui.set_status(
                    format!(
                        "已找到 Cinetic：{} · {} 个场景",
                        runtime.root.display(),
                        scenes.len()
                    )
                    .into(),
                );
            } else {
                ui.set_selected(-1);
                ui.set_details("".into());
                ui.set_status(
                    format!(
                        "已找到 Cinetic：{} · {} 个场景（当前为手动脚本）",
                        runtime.root.display(),
                        scenes.len()
                    )
                    .into(),
                );
            }
        }
        Err(error) => {
            ui.set_scenes(ModelRc::new(VecModel::from(
                Vec::<slint::SharedString>::new(),
            )));
            ui.set_selected(-1);
            ui.set_details("".into());
            ui.set_status(format!("未检测到 Cinetic：{error}").into());
        }
    }
}

pub(super) fn bind(app: &App) {
    refresh_scenes(app, true);

    let weak = app.as_weak();
    app.global::<CineticBank>().on_refresh(move || {
        if let Some(app) = weak.upgrade() {
            refresh_scenes(&app, false);
        }
    });

    let weak = app.as_weak();
    app.global::<CineticBank>().on_choose(move |index| {
        let Some(app) = weak.upgrade() else {
            return;
        };
        match Runtime::detect() {
            Ok(runtime) => {
                let scenes = cinetic::scenes(&runtime);
                if index >= 0 && (index as usize) < scenes.len() {
                    load_scene(&app, &runtime, &scenes, index as usize);
                }
            }
            Err(error) => {
                app.global::<CineticBank>()
                    .set_status(format!("未检测到 Cinetic：{error}").into());
            }
        }
    });

    app.global::<CineticBank>().on_pick(|| {
        host::pick_files_then(
            "选择 Cinetic 场景脚本".to_owned(),
            Some(("Cinetic 脚本".to_owned(), &["py"])),
            |studio, app, models, paths| {
                if let Some(path) = paths.first() {
                    let ui = app.global::<CineticBank>();
                    ui.set_file(path.to_string_lossy().to_string().into());
                    ui.set_selected(-1);
                    ui.set_details("".into());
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
                    cinetic::render_cached_cancellable(
                        &runtime,
                        &root,
                        &script,
                        &args,
                        OutputKind::Still,
                        Some(frame),
                        |_| {},
                        &|| epoch != host::project_epoch(),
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
            let blend = ui.get_blend();
            let epoch = host::project_epoch();
            let name = stem(&file);
            ui.set_busy(true);
            ui.set_status("正在渲染 Cinetic 整片（首次可能需数分钟）…".into());
            let done = Arc::new(AtomicBool::new(false));
            let done_for_worker = done.clone();
            host::spawn_long(
                move || -> Result<(PathBuf, MediaSummary), String> {
                    let outcome = (|| -> Result<(PathBuf, MediaSummary), String> {
                        let runtime = Runtime::detect()?;
                        let ticker = done_for_worker.clone();
                        let mut first = true;
                        let mut last = Instant::now();
                        let path = cinetic::render_cached_cancellable(
                            &runtime,
                            &root,
                            &script,
                            &args,
                            OutputKind::Video,
                            None,
                            move |line| {
                                if ticker.load(Ordering::Relaxed) {
                                    return;
                                }
                                if !first && last.elapsed() < Duration::from_millis(400) {
                                    return;
                                }
                                first = false;
                                last = Instant::now();
                                let text: String = format!(
                                    "渲染中：{}",
                                    line.chars().take(90).collect::<String>()
                                );
                                let ticker = ticker.clone();
                                let _ = slint::invoke_from_event_loop(move || {
                                    if ticker.load(Ordering::Relaxed)
                                        || epoch != host::project_epoch()
                                    {
                                        return;
                                    }
                                    host::Shell::with(|_, app| {
                                        app.global::<CineticBank>().set_status(text.into());
                                    });
                                });
                            },
                            // The project was switched or closed: stop the
                            // render instead of finishing a clip for nothing.
                            &|| epoch != host::project_epoch(),
                        )?;
                        let info = media::probe(&path.to_string_lossy()).map_err(|error| {
                            format!("Cinetic 成片已生成，但媒体探测失败：{error}")
                        })?;
                        Ok((path, info))
                    })();
                    done_for_worker.store(true, Ordering::Relaxed);
                    outcome
                },
                move |studio, app, models, result| {
                    let ui = app.global::<CineticBank>();
                    ui.set_busy(false);
                    if epoch != host::project_epoch() {
                        return;
                    }
                    match result {
                        Ok((path, info)) => {
                            place(studio, info, &name, at, blend);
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