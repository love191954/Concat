// SPDX-License-Identifier: AGPL-3.0-or-later
//! The helper proposes source ranges. Only the GUI owns the edit session.
use crate::{
    doc_view as view, host,
    ui::{App, Rough},
};
use concat_doc::{
    Document,
    commands::{self, ClipMove, Command, Edge},
    model::{ItemId, MediaId, MediaKind, Model},
};
use serde_json::json;
use slint::{ComponentHandle, SharedString};
use std::{
    cell::RefCell,
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{self, Stdio},
    time::SystemTime,
};
type Doc = Document<Model>;
type Result<T> = std::result::Result<T, String>;

#[derive(Clone, serde::Deserialize, serde::Serialize)]
struct Shot {
    id: String,
    name: String,
    start: f64,
    length: f64,
    hash: String,
    note: String,
}
#[derive(serde::Deserialize)]
struct Plan {
    shots: Vec<Shot>,
    replace: i32,
    info: String,
}

#[derive(Default)]
struct State {
    epoch: u64,
    job: Option<PathBuf>,
    pending: Option<(Doc, Plan, Vec<Stamp>, String)>,
    applied: Option<(Doc, Vec<Shot>)>,
    prior: Option<Vec<Shot>>,
}
thread_local! { static STATE:RefCell<State>=RefCell::default(); }
type Stamp = (PathBuf, u64, SystemTime);
fn stamp(p: PathBuf) -> Result<Stamp> {
    let m = fs::metadata(&p).map_err(|_| format!("找不到素材 {}", p.display()))?;
    Ok((p, m.len(), m.modified().map_err(|e| e.to_string())?))
}

fn step(doc: &mut Doc, ops: &mut Vec<Command>, cmd: Command) -> Result<commands::Applied> {
    let (next, result) = commands::made(doc, &cmd).map_err(|e| format!("无法应用剪辑 {e:?}"))?;
    *doc = next;
    ops.push(cmd);
    Ok(result)
}

fn batch(original: &Doc, shots: &[Shot], replace: i32) -> Result<Command> {
    if shots.is_empty() || shots.len() > 120 || replace < -1 || (replace >= 0 && shots.len() != 1) {
        return Err("镜头数量异常".into());
    }
    let mut d = original.clone();
    let mut ops = vec![];
    if replace < 0 {
        step(&mut d, &mut ops, Command::AddTimeline)?;
        let sequence = view::showing(&d).ok_or("无法新建时间线")?;
        if Some(sequence) == view::showing(original) {
            return Err("未切换时间线".into());
        }
        let name = format!("AI 粗剪 {}", sequence);
        step(&mut d, &mut ops, Command::RenameTimeline { sequence, name })?;
    }
    let lane = crate::studio::tracks::main_lane(&d).ok_or("找不到轨道")?;
    let mut dst = 0.;
    let mut expected = None;
    if replace >= 0 {
        let (id, item) = view::on_lane(&d, lane)
            .nth(replace as usize)
            .ok_or("镜头不存在")?;
        dst = view::start_s(item);
        expected = Some(view::len_s(item));
        step(
            &mut d,
            &mut ops,
            Command::RemoveClips {
                items: vec![id],
                ripple: false,
            },
        )?;
    }
    let fps = view::rate(&d);
    for shot in shots {
        let media = view::parse::<MediaId>(&shot.id).ok_or("无效素材")?;
        let m = view::media(&d, media)
            .filter(|m| m.kind == MediaKind::Video)
            .ok_or("素材已移除")?;
        let full = m.length.map(view::len_secs).ok_or("时长未知")?;
        if !shot.start.is_finite()
            || !shot.length.is_finite()
            || shot.start < 0.
            || shot.length < 0.04
            || shot.start + shot.length > full + 1e-6
            || expected.is_some_and(|v| (v - shot.length).abs() > 1e-6)
        {
            return Err("原片时间码或替换时长无效".into());
        }
        let len = expected
            .unwrap_or_else(|| (shot.length * fps).round().min((full * fps + 1e-6).floor()) / fps);
        let at = (shot.start * fps)
            .round()
            .min(((full - len) * fps + 1e-6).floor())
            .max(0.)
            / fps;
        let start = if replace >= 0 {
            view::duration(&d)
        } else {
            view::tick(dst)
        };
        let item = step(
            &mut d,
            &mut ops,
            Command::AddClip {
                media,
                lane,
                start,
                ripple: false,
            },
        )?
        .created
        .and_then(|x| x.typed::<ItemId>())
        .ok_or("放置失败")?;
        if full > at + len + 1e-8 {
            step(
                &mut d,
                &mut ops,
                Command::TrimClip {
                    item,
                    edge: Edge::Tail,
                    delta: view::dur(at + len - full),
                    ripple: false,
                },
            )?;
        }
        if at > 0. {
            step(
                &mut d,
                &mut ops,
                Command::TrimClip {
                    item,
                    edge: Edge::Head,
                    delta: view::dur(at),
                    ripple: true,
                },
            )?;
        }
        if replace >= 0 {
            step(
                &mut d,
                &mut ops,
                Command::MoveClips {
                    moves: vec![ClipMove {
                        item,
                        start: view::tick(dst),
                        lane: None,
                    }],
                },
            )?;
        }
        let clip = view::item(&d, item).ok_or("未能生成镜头")?;
        if clip.lane != lane
            || (view::start_s(clip) - dst).abs() > 1e-6
            || (view::in_point_s(clip) - at).abs() > 1e-6
            || (view::len_s(clip) - len).abs() > 1e-6
        {
            return Err("切点不符，已停止写入".into());
        }
        dst = view::end_s(clip);
    }
    let command = Command::Batch { commands: ops };
    let (trial, _) =
        commands::made(original, &command).map_err(|e| format!("批量校验失败 {e:?}"))?;
    if view::showing(&trial) != view::showing(&d) || layout(&trial) != layout(&d) {
        return Err("预演不一致".into());
    }
    Ok(command)
}
fn layout(d: &Doc) -> Vec<(ItemId, Option<MediaId>, f64, f64, f64)> {
    view::items(d)
        .into_iter()
        .map(|(id, c)| {
            (
                id,
                view::media_id(c),
                view::start_s(c),
                view::len_s(c),
                view::in_point_s(c),
            )
        })
        .collect()
}

fn invoke<T: serde::de::DeserializeOwned>(input: serde_json::Value) -> Result<T> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let dir = exe.parent().ok_or("缺少程序目录")?;
    let mut cmd = process::Command::new(dir.join("speech-zh/python/python.exe"));
    cmd.args(["-I", "-X", "utf8"])
        .arg(dir.join("ai-editor/planner.py"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let mut child = cmd.spawn().map_err(|e| format!("请检查本地分析组件 {e}"))?;
    let sent = child
        .stdin
        .take()
        .ok_or("无法发送指令")?
        .write_all(input.to_string().as_bytes());
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    sent.map_err(|e| e.to_string())?;
    let value: serde_json::Value =
        serde_json::from_slice(&out.stdout).map_err(|_| "分析失败，请检查本机模型设置")?;
    if let Some(e) = value["error"].as_str() {
        return Err(e.to_string());
    }
    serde_json::from_value(value).map_err(|e| e.to_string())
}

pub(super) fn reset(app: &App) {
    STATE.with_borrow_mut(|s| {
        let epoch = host::project_epoch();
        if s.epoch != epoch {
            if let Some(p) = &s.job {
                let _ = fs::write(p.join("cancel"), "");
            }
            *s = State {
                epoch,
                ..Default::default()
            };
            let ui = app.global::<Rough>();
            ui.set_lines(Default::default());
            ui.set_status("".into());
            ui.set_prompt("".into());
            ui.set_busy(false);
            ui.set_ready(false);
            ui.set_paused(false);
            ui.set_moving(false);
            ui.set_undoable(false);
        }
    })
}

fn proposal(app: &App, s: &mut State, d: Doc, root: &Path) -> Result<()> {
    let ui = app.global::<Rough>();
    let prompt = ui.get_prompt().to_string();
    if prompt.trim().is_empty() {
        return Err("请输入剪辑要求".into());
    }
    let old = s
        .applied
        .as_ref()
        .filter(|(base, _)| Doc::ptr_eq(base, &d))
        .map(|(_, shots)| shots);
    let mut media = vec![];
    let mut files = vec![];
    for (id, m) in view::bin(&d) {
        if m.kind != MediaKind::Video {
            continue;
        }
        let path = root.join(&m.path);
        let duration = m.length.map(view::len_secs).ok_or("视频缺少时长")?;
        files.push(stamp(path.clone())?);
        media.push(json!({"id":id.to_string(),"name":m.name,"duration":duration,"path":path,"audio":m.has_sound}));
    }
    if media.is_empty() {
        return Err("请先导入视频".into());
    }
    let job = std::env::temp_dir().join(format!(
        "concat-ai-{}-{}",
        process::id(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    fs::create_dir(&job).map_err(|e| e.to_string())?;
    let input = json!({"old":old,"job":job,"prompt":prompt,"mode":ui.get_mode(),"vision":ui.get_vision(),"media":media});
    s.job = Some(job.clone());
    s.pending = None;
    ui.set_lines(Default::default());
    ui.set_ready(false);
    ui.set_busy(true);
    ui.set_paused(false);
    ui.set_status("本地分析中… 暂停和取消在步骤间生效".into());
    host::spawn_long_in_project(
        move || {
            let result = invoke::<Plan>(input);
            let cancelled = job.join("cancel").exists();
            for file in ["cancel", "pause"] {
                let _ = fs::remove_file(job.join(file));
            }
            let _ = fs::remove_dir(job);
            if cancelled {
                Err("已取消".into())
            } else {
                result
            }
        },
        move |studio, app, _, result| {
            STATE.with_borrow_mut(|s| {
                let ui = app.global::<Rough>();
                ui.set_busy(false);
                ui.set_paused(false);
                if s.job.take().is_none() {
                    ui.set_status("已取消".into());
                    return;
                }
                let plan = match result {
                    Ok(p) => p,
                    Err(e) => {
                        ui.set_status(e.into());
                        return;
                    }
                };
                if !studio
                    .session
                    .as_ref()
                    .is_some_and(|session| Doc::ptr_eq(&session.document(), &d))
                {
                    ui.set_status("工程已变化，请重新规划".into());
                    return;
                }
                let title = if plan.replace >= 0 {
                    let Some(prev) = s
                        .applied
                        .as_ref()
                        .and_then(|(_, a)| a.get(plan.replace as usize))
                    else {
                        ui.set_status("原镜头已变化".into());
                        return;
                    };
                    format!("仅替换第 {} 镜 · {} →", plan.replace + 1, prev.name)
                } else {
                    format!(
                        "新建粗剪 · 预计 {:.2} 秒",
                        plan.shots.iter().map(|x| x.length).sum::<f64>()
                    )
                };
                ui.set_status(format!("{}\n{}", title, plan.info).into());
                let lines: Vec<SharedString> = plan
                    .shots
                    .iter()
                    .map(|x| {
                        format!(
                            "{}  {:.2}–{:.2} 秒\n{}",
                            x.name,
                            x.start,
                            x.start + x.length,
                            x.note
                        )
                        .into()
                    })
                    .collect();
                ui.set_lines(slint::ModelRc::new(slint::VecModel::from(lines)));
                ui.set_ready(true);
                s.pending = Some((d, plan, files, prompt));
            })
        },
    );
    Ok(())
}

fn probe(config: serde_json::Value) {
    host::spawn_long_in_project(
        move || invoke::<serde_json::Value>(json!({"probe":true,"config":config})),
        |_, app, _, result| {
            let ui = app.global::<Rough>();
            if ui.get_busy() || ui.get_ready() {
                return;
            }
            match result {
                Ok(v) => {
                    ui.set_status(v["status"].as_str().unwrap_or("本机检测失败").into());
                    ui.set_mode(v["mode"].as_i64().unwrap_or(0) as i32);
                    ui.set_vision(v["vision"].as_bool().unwrap_or(false));
                }
                Err(e) => ui.set_status(e.into()),
            }
        },
    );
}

fn configure() {
    host::after_dialog(
        || {
            let mut files = json!({});
            for (key, title, ext) in [
                ("server", "选择可信的本机 llama-server.exe", "exe"),
                ("llm", "选择指令模型 GGUF", "gguf"),
                ("vision", "选择视觉模型 GGUF（可取消跳过）", "gguf"),
                ("projector", "选择配套 mmproj GGUF", "gguf"),
            ] {
                let path = rfd::FileDialog::new()
                    .set_title(title)
                    .add_filter(ext, &[ext])
                    .pick_file();
                if key == "vision" && path.is_none() {
                    break;
                }
                let path = path?;
                files[key] = json!(path);
            }
            Some(files)
        },
        |_, _, _, files| probe(files),
    );
}

fn transfer(pack: bool) {
    let epoch = host::project_epoch();
    host::after_dialog(
        move || {
            let title = if pack {
                "选择本地或移动硬盘目录 · 含全部素材与分镜"
            } else {
                "选择自己打包的 AI- 开头文件夹"
            };
            let folder = crate::platform::pick_folder(title, "")?;
            let dest = if pack {
                None
            } else {
                Some(crate::platform::pick_folder("选择接收新工程的目录", "")?)
            };
            Some((folder, dest))
        },
        move |studio, app, _, (folder, dest)| {
            if epoch != host::project_epoch() {
                return;
            }
            let ui = app.global::<Rough>();
            let Some(session) = &studio.session else {
                return;
            };
            if ui.get_busy() || ui.get_moving() {
                return;
            }
            let doc = session.document();
            let frame = session.frame();
            let root = session.path().to_string();
            ui.set_moving(true);
            ui.set_status("正在处理迁移副本，请等待完成再移除磁盘".into());
            host::spawn_long_in_project(
                move || -> Result<String> {
                    use concat_host::templates;
                    let name = format!(
                        "AI-{}",
                        SystemTime::now()
                            .duration_since(SystemTime::UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_millis()
                    );
                    if let Some(dest) = dest {
                        invoke::<serde_json::Value>(json!({"action":"verify","folder":folder}))?;
                        let raw =
                            fs::read(folder.join("template.concat")).map_err(|e| e.to_string())?;
                        let packed = concat_doc::file::read(&raw)
                            .map_err(|e| e.to_string())?
                            .document;
                        for path in view::bin(&packed)
                            .map(|(_, m)| &m.path)
                            .chain(packed.fonts.iter().map(|f| &f.path))
                        {
                            let file = path.strip_prefix("assets/").ok_or("不是完整迁移包")?;
                            if file.is_empty()
                                || file.contains(['/', '\\', ':'])
                                || file == ".."
                                || !folder.join(path).is_file()
                            {
                                return Err("素材路径异常".into());
                            }
                        }
                        if dest.join(&name).exists() {
                            return Err("目标已存在".into());
                        }
                        let project = templates::instantiate(
                            folder.to_str().ok_or("路径不可用")?,
                            dest.to_str().ok_or("路径不可用")?,
                            &name,
                            vec![],
                        )?;
                        invoke::<serde_json::Value>(
                            json!({"action":"finish","folder":folder,"project":project.path}),
                        )?;
                        Ok(format!("校验并重连完成，请打开新工程 {}", project.path))
                    } else {
                        if view::bin(&doc).any(|(_, m)| m.placeholder) {
                            return Err("请先填充占位素材".into());
                        }
                        if folder.join("templates").join(&name).exists() {
                            return Err("目标已存在".into());
                        }
                        let info = templates::save(&folder, &doc, &frame, &root, &name)?;
                        invoke::<serde_json::Value>(
                            json!({"action":"seal","folder":info.path,"project":root}),
                        )?;
                        Ok(format!("已打包，请复制整个目录 {}", info.path))
                    }
                },
                |_, app, _, res| {
                    let ui = app.global::<Rough>();
                    ui.set_moving(false);
                    ui.set_status(res.unwrap_or_else(|e| format!("迁移未完成 {e}")).into());
                },
            );
        },
    );
}

pub(super) fn bind(app: &App) {
    let ui = app.global::<Rough>();
    ui.on_preview(|idx| {
        host::Shell::with(|shell, app| {
            let mut st = shell.studio.borrow_mut();
            let shot =
                STATE.with_borrow(|s| s.pending.as_ref()?.1.shots.get(idx as usize).cloned());
            if let Some(shot) = shot {
                st.preview_media(&shot.id, -1);
                st.source_seek(shot.start);
                st.publish(&app, &shell.models);
            }
        })
    });
    ui.on_run(|action| {
        host::Shell::with(|shell, app| {
            let ui = app.global::<Rough>();
            let mut st = shell.studio.borrow_mut();
            if action == "bar" {
                if ui.get_open() {
                    app.global::<crate::ui::SpeechCut>().set_open(false);
                }
                return;
            }
            let result = STATE.with_borrow_mut(|s| -> Result<()> {
                if ui.get_busy() {
                    if let Some(p) = s.job.clone() {
                        if action == "cancel" {
                            fs::write(p.join("cancel"), "").map_err(|e| e.to_string())?;
                            s.job = None;
                            ui.set_status("正在取消…".into());
                        } else if action == "pause" {
                            let flag = p.join("pause");
                            if ui.get_paused() {
                                fs::remove_file(flag)
                            } else {
                                fs::write(flag, "")
                            }
                            .map_err(|e| e.to_string())?;
                            ui.set_paused(!ui.get_paused());
                        }
                    }
                    return Ok(());
                }
                if ui.get_moving() {
                    return Ok(());
                }
                if action == "probe" {
                    probe(json!(null));
                    return Ok(());
                }
                if action == "config" {
                    configure();
                    return Ok(());
                }
                if st.playing || st.export.open {
                    return Err("请先停止播放并关闭导出窗口".into());
                }
                st.flush_commit();
                let session = st.session.as_ref().ok_or("请先打开工程")?;
                let doc = session.document();
                if action == "pack" || action == "import" {
                    transfer(action == "pack");
                    return Ok(());
                }
                if action == "plan" {
                    return proposal(&app, s, doc, Path::new(session.path()));
                }
                let stale = "工程已变化，请重新生成方案";
                if action == "undo" {
                    if !s
                        .applied
                        .as_ref()
                        .is_some_and(|(base, _)| Doc::ptr_eq(base, &doc))
                    {
                        return Err(stale.into());
                    }
                    st.close_source();
                    st.undo();
                    let after = st.session.as_ref().ok_or(stale)?.document();
                    if Doc::ptr_eq(&doc, &after) {
                        return Err("无法撤销".into());
                    }
                    s.applied = s.prior.take().map(|old| (after, old));
                    ui.set_status("已撤销上一批剪辑".into());
                    ui.set_undoable(false);
                } else if action == "apply" {
                    let (base, plan, files, prompt) = s.pending.as_ref().ok_or(stale)?;
                    if !Doc::ptr_eq(base, &doc) || ui.get_prompt().as_str() != prompt {
                        return Err("指令或工程已变化，请重新生成方案".into());
                    }
                    for f in files {
                        if &stamp(f.0.clone())? != f {
                            return Err("文件已变化，请重新分析".into());
                        }
                    }
                    let mut shots = plan.shots.clone();
                    let mut prior = None;
                    if plan.replace >= 0 {
                        let lane = crate::studio::tracks::main_lane(&doc).ok_or(stale)?;
                        if st.lane_locked(lane) {
                            return Err("目标轨道已锁定".into());
                        }
                        let (_, prev) = s
                            .applied
                            .as_ref()
                            .filter(|(d, _)| Doc::ptr_eq(d, &doc))
                            .ok_or(stale)?;
                        prior = Some(prev.clone());
                        shots = prev.clone();
                        *shots.get_mut(plan.replace as usize).ok_or(stale)? =
                            plan.shots.first().ok_or(stale)?.clone();
                    }
                    let command = batch(&doc, &plan.shots, plan.replace)?;
                    st.close_source();
                    st.apply(command);
                    let after = st.session.as_ref().ok_or(stale)?.document();
                    if Doc::ptr_eq(&doc, &after) {
                        return Err("未能写入".into());
                    }
                    let items = view::items(&after);
                    let mut warnings = vec![];
                    let mut seen = std::collections::HashSet::new();
                    let mut end = 0.;
                    for ((_, item), shot) in items.iter().zip(&mut shots) {
                        shot.length = view::len_s(item);
                        let at = view::start_s(item);
                        if (at - end).abs() > 1e-5 {
                            warnings.push(format!("{at:.2}s 空隙或重叠"))
                        }
                        if !seen.insert(&shot.hash) {
                            warnings.push(format!("{at:.2}s 重复素材"))
                        }
                        if !view::media_of(&after, item).is_some_and(|m| m.has_sound) {
                            warnings.push(format!("{at:.2}s 无音轨"))
                        }
                        end = view::end_s(item);
                    }
                    ui.set_status(
                        format!(
                            "已写入 {} 镜 · {:.2} 秒\n{}\n请播放检查切点与原声",
                            items.len(),
                            end,
                            warnings.join(" · ")
                        )
                        .into(),
                    );
                    s.applied = Some((after, shots));
                    s.prior = prior;
                    ui.set_undoable(true);
                    ui.set_prompt("".into());
                }
                s.pending = None;
                ui.set_lines(Default::default());
                ui.set_ready(false);
                Ok(())
            });
            if let Err(e) = result {
                ui.set_status(e.into())
            }
            st.publish(&app, &shell.models);
        })
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn isolated_rough_cut_and_single_swap() {
        let mut b = view::bench::Bench::new();
        let mut shots: Vec<_> = (0..4)
            .map(|i| {
                let id = b.add_media(&format!("{i}.mp4"), MediaKind::Video, 14.);
                Shot {
                    id: id.to_string(),
                    name: i.to_string(),
                    start: 2.,
                    length: 10.,
                    hash: String::new(),
                    note: String::new(),
                }
            })
            .collect();
        let doc = &b.document;
        let (cut, _) = commands::made(doc, &batch(doc, &shots[..3], -1).unwrap()).unwrap();
        assert_ne!(view::showing(doc), view::showing(&cut));
        assert_eq!(layout(&cut).len(), 3);
        assert_eq!(view::secs(view::duration(&cut)), 30.);
        let (changed, _) = commands::made(&cut, &batch(&cut, &shots[3..], 1).unwrap()).unwrap();
        let a = layout(&cut);
        let b = layout(&changed);
        assert_eq!((a[0], a[2]), (b[0], b[2]));
        assert_ne!(a[1].1, b[1].1);
        assert_eq!(b[1].2, 10.);
        assert_eq!(b[1].4, 2.);
        shots[3].length = 9.;
        assert!(batch(&cut, &shots[3..], 1).is_err());
        shots[1].start = 30.;
        assert!(batch(doc, &shots, -1).is_err());
        assert!(layout(doc).is_empty());
    }
}

// Run with CONCAT_AI_FIXTURE set to a new directory produced by benchmark.py.
#[cfg(test)]
#[test]
#[ignore = "requires four local MP4 files and a measured planner result"]
fn saved_fixture_round_trip() {
    use concat_host::{media, projects, session::Session};
    let root = std::env::var("CONCAT_AI_FIXTURE").unwrap();
    let folder = Path::new(&root);
    let mut plans: Vec<Plan> =
        serde_json::from_slice(&fs::read(folder.join("result.json")).unwrap()).unwrap();
    let name = format!("AI-test-{}", process::id());
    assert!(!folder.join(&name).exists());
    let info = projects::create(&root, &name, 320, 180, 25, 1, [0, 0, 0, 255]).unwrap();
    let mut session = Session::open_info(&info).unwrap();
    for i in 0..4 {
        let name = format!("test-{i}.mp4");
        let media = media::probe(folder.join(&name).to_str().unwrap())
            .unwrap()
            .to_new_media();
        let id = session
            .apply(&Command::AddMedia { media })
            .unwrap()
            .applied
            .created
            .unwrap()
            .typed::<MediaId>()
            .unwrap();
        for shot in plans
            .iter_mut()
            .flat_map(|p| p.shots.iter_mut())
            .filter(|s| s.name == name)
        {
            shot.id = id.to_string();
        }
    }
    let original = session.document();
    let cut = batch(&original, &plans[0].shots, -1).unwrap();
    session.apply(&cut).unwrap();
    let first = session.document();
    assert_eq!(layout(&first).len(), 3);
    let swap = batch(&first, &plans[2].shots, plans[2].replace).unwrap();
    session.apply(&swap).unwrap();
    let changed = layout(&session.document());
    let before = layout(&first);
    assert_eq!((changed[0], changed[2]), (before[0], before[2]));
    assert_ne!(changed[1].1, before[1].1);
    session.undo().unwrap();
    assert_eq!(layout(&session.document()), before);
    session.undo().unwrap();
    assert_eq!(view::showing(&session.document()), view::showing(&original));
    assert_eq!(layout(&session.document()), layout(&original));
    session.redo().unwrap();
    // Redo preserves the current tab. Return to the restored cut before saving.
    session
        .apply(&Command::SelectTimeline {
            sequence: view::showing(&first).unwrap(),
        })
        .unwrap();
    session.save(None).unwrap();
    drop(session);
    let mut reopened = Session::open_info(&projects::open(&info.path).unwrap()).unwrap();
    assert_eq!(layout(&reopened.document()), before);
    // Rebuild against the current mint after undo. A newly minted clip may have a new ID.
    let fresh = batch(&reopened.document(), &plans[2].shots, plans[2].replace).unwrap();
    reopened.apply(&fresh).unwrap();
    let actual = layout(&reopened.document());
    assert_eq!(actual.len(), 3);
    assert_eq!((actual[0], actual[2]), (before[0], before[2]));
    let (_, media, start, length, offset) = actual[1];
    assert_eq!(media, changed[1].1);
    assert_eq!((start, length, offset), (10.0, 10.0, 0.2));
    reopened.undo().unwrap();
    assert_eq!(layout(&reopened.document()), before);
    reopened.save(None).unwrap();
    println!("saved {}", info.path);
}
