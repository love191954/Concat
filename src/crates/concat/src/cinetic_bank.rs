// SPDX-License-Identifier: AGPL-3.0-or-later
//! Cinetic scenes: run a Python/Skia script through the external Cinetic
//! runtime, show a still preview in the panel, and render a full MP4 that is
//! placed above the playhead like a Lottie overlay.
use crate::{
    doc_view, host,
    studio::Studio,
    ui::{App, CineticBank},
};
use concat_core::Blend;
use concat_doc::{
    commands::{Command, ItemPatch},
    model::{self, ItemId, LaneId, MediaId},
};
use concat_host::{
    cinetic::{self, OutputKind, Runtime},
    media::MediaSummary,
};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

pub(crate) use concat_host::cinetic::stem;

/// Put Cinetic's low-activity spans onto the timeline as markers, skipping
/// labels that are already there so running the review twice stays tidy.
fn add_review_markers(studio: &mut Studio, bundle: &cinetic::ReviewBundle) -> usize {
    let existing: Vec<String> = doc_view::sequence(studio.committed())
        .map(|sequence| {
            sequence
                .markers
                .iter()
                .filter_map(|entry| entry.known())
                .map(|marker| marker.name.clone())
                .collect()
        })
        .unwrap_or_default();
    let mut added = 0;
    let mut spans = bundle.pace.quiet_runs.clone();
    if spans.is_empty() {
        spans = bundle.review.low_motion_runs.clone();
    }
    for span in spans.iter().take(8) {
        if !(span.start.is_finite() && span.end.is_finite() && span.end > span.start) {
            continue;
        }
        let name = format!(
            "Cinetic 低活动 {:.1}s（{:.1}–{:.1}s）",
            span.end - span.start,
            span.start,
            span.end
        );
        if existing.iter().any(|label| label == &name) {
            continue;
        }
        let color = model::Color::rgb(255, 159, 10);
        if studio
            .apply(Command::AddMarker {
                at: doc_view::tick(span.start.max(0.0)),
                name,
                color: Some(color),
            })
            .is_some()
        {
            added += 1;
        }
    }
    if bundle.review.error_count > 0 {
        let name = format!("Cinetic 成片体检：{} 项问题", bundle.review.error_count);
        if !existing.iter().any(|label| label == &name)
            && studio
                .apply(Command::AddMarker {
                    at: doc_view::tick(0.0),
                    name,
                    color: Some(model::Color::rgb(255, 69, 58)),
                })
                .is_some()
        {
            added += 1;
        }
    }
    added
}

/// Import a rendered Cinetic clip and place it on a new top track at `at`,
/// with the chosen blend mode so dark-background motion graphics can screen
/// over the footage beneath instead of replacing it.
pub(crate) fn place(
    studio: &mut Studio,
    info: MediaSummary,
    name: &str,
    at: f64,
    blend: Blend,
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
        if let Some(item) = doc_view::parse::<ItemId>(&id) {
            let _ = studio.apply(Command::UpdateClip {
                item,
                patch: ItemPatch {
                    blend: Some(doc_view::doc_blend(blend)),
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
    ui.set_status(format!("已选择场景：{}（{}）", scene.name, runtime.root.display()).into());
}

fn refresh_scenes(app: &App, select_first: bool) {
    let ui = app.global::<CineticBank>();
    match Runtime::detect() {
        Ok(runtime) => {
            let scenes = cinetic::scenes(&runtime);
            let labels: Vec<slint::SharedString> = scenes
                .iter()
                .map(|scene| scene_label(scene).into())
                .collect();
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
                    // The person picked this file, so it may lie anywhere;
                    // see `Runtime::contains`.
                    let plan = cinetic::plan(
                        &runtime,
                        &cinetic::Job {
                            script: Some(script),
                            args: Some(args),
                            kind: OutputKind::Still,
                            frame: Some(frame),
                            allow_outside_root: true,
                            ..cinetic::Job::default()
                        },
                    )?;
                    cinetic::render_plan(&runtime, &root, &plan, |_| {}, &|| {
                        epoch != host::project_epoch()
                    })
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
            let blend = cinetic::blend_from_index(ui.get_blend());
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
                        // The person picked this file, so it may lie anywhere;
                        // see `Runtime::contains`.
                        let plan = cinetic::plan(
                            &runtime,
                            &cinetic::Job {
                                script: Some(script),
                                args: Some(args),
                                allow_outside_root: true,
                                ..cinetic::Job::default()
                            },
                        )?;
                        let ticker = done_for_worker.clone();
                        let mut first = true;
                        let mut last = Instant::now();
                        let rendered = cinetic::render_plan_clip(
                            &runtime,
                            &root,
                            &plan,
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
                        Ok((rendered.path, rendered.summary))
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

    app.global::<CineticBank>().on_pick_review(|| {
        host::pick_files_then(
            "选择要审片的成片".to_owned(),
            Some(("成片视频".to_owned(), &["mp4", "mov", "mkv", "webm"])),
            |studio, app, models, paths| {
                if let Some(path) = paths.first() {
                    let ui = app.global::<CineticBank>();
                    ui.set_review_file(path.to_string_lossy().to_string().into());
                    ui.set_review_summary("".into());
                    ui.set_status("".into());
                }
                studio.publish(app, models);
            },
        );
    });

    app.global::<CineticBank>().on_review(|| {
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
            let file = ui.get_review_file().trim().to_owned();
            let media = PathBuf::from(&file);
            if file.is_empty() || !media.is_file() {
                studio.notify("请选择存在的成片文件（mp4 / mov）", true);
                studio.publish(&app, &shell.models);
                return;
            }
            let rate = doc_view::frame_rate(studio.committed());
            let fps = (rate.den() > 0)
                .then(|| rate.num() as f64 / rate.den() as f64)
                .filter(|value| value.is_finite() && *value > 0.0);
            let size = Some(doc_view::frame_size(studio.committed()));
            let epoch = host::project_epoch();
            ui.set_busy(true);
            ui.set_review_summary("".into());
            ui.set_status("正在运行 Cinetic v3 tempo + review 审片…".into());
            host::spawn_long(
                move || -> Result<cinetic::ReviewBundle, String> {
                    let runtime = Runtime::detect()?;
                    cinetic::review_bundle(&runtime, &root, &media, fps, size)
                },
                move |studio, app, models, result| {
                    let ui = app.global::<CineticBank>();
                    ui.set_busy(false);
                    if epoch != host::project_epoch() {
                        return;
                    }
                    match result {
                        Ok(bundle) => {
                            let added = add_review_markers(studio, &bundle);
                            let summary = format!(
                                "{}；{}（新增 {added} 个时间线标记）",
                                bundle.pace.summary, bundle.review.summary
                            );
                            ui.set_review_summary(summary.into());
                            ui.set_status(
                                format!("Cinetic v3 审片完成；报告：{}", bundle.review.report_dir)
                                    .into(),
                            );
                            studio.notify("Cinetic 审片完成，低活动段已标到时间线", false);
                        }
                        Err(error) => {
                            ui.set_review_summary(error.clone().into());
                            ui.set_status(format!("审片失败：{error}").into());
                            studio.notify(&error, true);
                        }
                    }
                    studio.publish(app, models);
                },
            );
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scene(name: &str, id: &str, description: &str) -> cinetic::Scene {
        cinetic::Scene {
            id: id.to_owned(),
            name: name.to_owned(),
            script: PathBuf::from(r"D:\Cinetic\examples\jump\ink.py"),
            args: vec!["--ink".to_owned(), "Cobalt".to_owned()],
            preview_frame: 270,
            description: description.to_owned(),
        }
    }

    /// The panel's two lines of text for a scene: what the selector shows,
    /// and what stands under it when the manifest says nothing.
    #[test]
    fn a_scene_is_labelled_by_its_name_and_id() {
        assert_eq!(
            scene_label(&scene("Jump", "jump.ink", "5 秒水墨动效")),
            "Jump · jump.ink"
        );
        assert_eq!(
            scene_details(&scene("Jump", "jump.ink", "5 秒水墨动效")),
            "5 秒水墨动效"
        );
        assert_eq!(scene_details(&scene("Jump", "jump.ink", "   ")), "Jump");
        assert_eq!(scene_details(&scene("Jump", "jump.ink", "")), "Jump");
    }

    /// The panel's blend picker and the names the Copilot and the API send
    /// are one table: the index a person picks is the mode those names mean.
    #[test]
    fn the_panels_blend_picker_is_the_shared_table() {
        for (index, mode) in Blend::ALL.into_iter().enumerate() {
            assert_eq!(cinetic::blend_from_index(index as i32), mode);
            assert_eq!(cinetic::blend_from_name(mode.name()), Some(mode));
        }
        // The picker's own default: a dark-background overlay screens over
        // the footage rather than covering it.
        assert_eq!(cinetic::DEFAULT_BLEND, Blend::Screen);
        assert_eq!(cinetic::blend_from_index(2), Blend::Screen);
    }

    /// A clip is named after the script it came from, whatever the panel's
    /// field holds.
    #[test]
    fn a_clip_is_named_after_the_script_the_panel_holds() {
        assert_eq!(stem(r"D:\Cinetic\examples\jump\ink.py"), "ink");
        assert_eq!(stem("ink.py"), "ink");
        assert_eq!(stem(""), "Cinetic");
    }
}
