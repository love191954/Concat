// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! The Copilot panel: the in-editor assistant. Chat runs on a worker thread
//! against any OpenAI-compatible model; each tool call comes back to the
//! event loop and runs on the Studio's own session, the same path live mode
//! uses, so every edit is one undoable step and the window refreshes at once.

use std::{cell::RefCell, path::PathBuf, rc::Rc, sync::mpsc, time::Duration};

use concat_doc::{
    Document, Tick,
    commands::{Command, CutSpan},
    model::{Content, ItemId, Model},
};
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::{
    doc_view, host,
    studio::Studio,
    ui::{App, Copilot, CopilotMessage},
};

type Doc = Document<Model>;

#[derive(Default)]
struct State {
    /// Conversation in OpenAI chat format (system message first once sent).
    history: Vec<serde_json::Value>,
    /// What the panel shows.
    shown: Vec<CopilotMessage>,
    /// Whether the last Copilot action can still be taken back.
    can_undo: bool,
    /// Latest send; older turns are dropped when they come back.
    generation: u64,
    /// Where 「批准执行 / 拒绝」 answers the waiting tool call.
    pending_tx: Option<mpsc::Sender<bool>>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct Stored {
    #[serde(default)]
    base_url: String,
    #[serde(default)]
    api_key: String,
    #[serde(default)]
    model: String,
}

fn config_path() -> Option<PathBuf> {
    concat_host::AppDirs::locate()
        .ok()
        .map(|dirs| dirs.config.join("copilot.json"))
}

fn history_path() -> Option<PathBuf> {
    concat_host::AppDirs::locate()
        .ok()
        .map(|dirs| dirs.config.join("copilot-history.json"))
}

/// Persists the OpenAI-format conversation so reopening the panel keeps
/// context. Tool-call messages are part of `history` and must be saved
/// together; the human-readable `shown` list is rebuilt on load.
fn save_history(history: &[serde_json::Value]) {
    let Some(path) = history_path() else { return };
    let Ok(text) = serde_json::to_string(history) else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

fn load_history() -> Vec<serde_json::Value> {
    let Some(path) = history_path() else {
        return Vec::new();
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<serde_json::Value>>(&text).unwrap_or_default()
}

/// Rebuilds the visible transcript from persisted chat messages. Assistant
/// turns that only requested tool calls have no text and are skipped; tool
/// progress lines are ephemeral and not restored.
fn shown_from_history(history: &[serde_json::Value]) -> Vec<CopilotMessage> {
    history
        .iter()
        .filter_map(|message| {
            let role = message.get("role")?.as_str()?;
            if role != "user" && role != "assistant" {
                return None;
            }
            let text = message.get("content")?.as_str()?.trim();
            if text.is_empty() {
                return None;
            }
            Some(CopilotMessage {
                role: if role == "user" { "user" } else { "assistant" }.into(),
                text: text.to_owned().into(),
            })
        })
        .collect()
}

fn load_config(ui: &Copilot) {
    let env = concat_host::copilot::Config::from_env();
    let stored: Option<Stored> = config_path()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| serde_json::from_str(&text).ok());
    let (base, model, key) = match stored {
        Some(stored) => (
            if stored.base_url.trim().is_empty() {
                env.base_url
            } else {
                stored.base_url
            },
            if stored.model.trim().is_empty() {
                env.model
            } else {
                stored.model
            },
            if stored.api_key.is_empty() {
                env.api_key
            } else {
                stored.api_key
            },
        ),
        None => (env.base_url, env.model, env.api_key),
    };
    ui.set_base_url(base.into());
    ui.set_model(model.into());
    ui.set_api_key(key.into());
}

/// The Copilot settings as they stand: what the panel saved, with the
/// environment's for whatever it left empty. For the features that reach
/// for the model without the panel being open, such as translating
/// captions.
pub fn stored_config() -> concat_host::copilot::Config {
    let env = concat_host::copilot::Config::from_env();
    let stored: Option<Stored> = config_path()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| serde_json::from_str(&text).ok());
    let Some(stored) = stored else {
        return env;
    };
    concat_host::copilot::Config {
        base_url: if stored.base_url.trim().is_empty() {
            env.base_url
        } else {
            stored.base_url
        },
        api_key: if stored.api_key.is_empty() {
            env.api_key
        } else {
            stored.api_key
        },
        model: if stored.model.trim().is_empty() {
            env.model
        } else {
            stored.model
        },
    }
}

fn save_config(ui: &Copilot) -> Result<(), String> {
    let path = config_path().ok_or_else(|| "找不到配置目录".to_owned())?;
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let stored = Stored {
        base_url: ui.get_base_url().to_string(),
        api_key: ui.get_api_key().to_string(),
        model: ui.get_model().to_string(),
    };
    let text = serde_json::to_string_pretty(&stored).map_err(|error| error.to_string())?;
    std::fs::write(&path, text).map_err(|error| format!("保存设置失败：{error}"))
}

fn publish(ui: &Copilot, state: &State) {
    let items: Vec<CopilotMessage> = state.shown.clone();
    ui.set_messages(ModelRc::from(Rc::new(VecModel::from(items))));
    ui.set_can_undo(state.can_undo);
}

fn push_message(app: &App, role: &str, text: &str) {
    STATE.with_borrow_mut(|state| {
        state.shown.push(CopilotMessage {
            role: role.into(),
            text: text.into(),
        });
    });
    let ui = app.global::<Copilot>();
    STATE.with_borrow(|state| publish(&ui, state));
}

/// Posts a short progress line into the conversation from any thread.
fn note_message(text: &str) {
    let text = short(text, 240);
    let _ = slint::invoke_from_event_loop(move || {
        host::Shell::with(|_, app| push_message(&app, "tool", &text));
    });
}

fn short(text: &str, max: usize) -> String {
    let clean: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.chars().count() > max {
        clean.chars().take(max).collect::<String>() + "…"
    } else {
        clean
    }
}

fn is_mutating(name: &str) -> bool {
    matches!(
        name,
        "apply_edit"
            | "undo"
            | "redo"
            | "auto_cut_silence"
            | "auto_sfx"
            | "split_by_scenes"
            | "duck_audio"
            | "polish_captions"
            | "auto_reframe"
            | "set_clip_matte"
            | "cut_on_beats"
            | "clip_roll"
            | "clip_slip"
            | "clip_slide"
            | "clip_rate_stretch"
            | "cinetic_render"
    )
}

fn tool_label(name: &str) -> &'static str {
    match name {
        "apply_edit" => "应用编辑命令",
        "undo" => "撤销上一步",
        "redo" => "重做",
        "auto_cut_silence" => "按响度自动剪静音",
        "auto_sfx" => "自动配音效（SFX Kit）",
        "split_by_scenes" => "按镜头切分片段",
        "duck_audio" => "音频闪避（压低背景音乐）",
        "polish_captions" => "字幕智能纠错",
        "auto_reframe" => "自动重构竖屏/方形画面",
        "set_clip_matte" => "设置轨道遮罩",
        "cut_on_beats" => "按音乐节拍自动卡点切分",
        "clip_roll" => "滚动编辑剪接点",
        "clip_slip" => "滑移片段内容",
        "clip_slide" => "滑移片段位置",
        "clip_rate_stretch" => "变速拉伸片段时长",
        "cinetic_render" => "渲染并叠加 Cinetic 动效",
        "cinetic_scenes" => "查看 Cinetic 场景库",
        "cinetic_review" => "Cinetic 成片审片",
        _ => "修改工程",
    }
}

/// Asks the user to approve one edit from the assistant: the confirmation
/// card appears in the panel and this worker thread waits for 「批准执行」
/// or 「拒绝」 (or the window closing).
fn confirm_on_ui(name: &str, arguments: &serde_json::Value) -> bool {
    let title = format!("AI 请求执行：{}（{name}）", tool_label(name));
    let detail = short(&arguments.to_string(), 360);
    let (tx, rx) = mpsc::channel();
    let sent = slint::invoke_from_event_loop(move || {
        host::Shell::with(|_, app| {
            STATE.with_borrow_mut(|state| state.pending_tx = Some(tx));
            let ui = app.global::<Copilot>();
            ui.set_pending(true);
            ui.set_pending_title(title.into());
            ui.set_pending_detail(detail.into());
        });
    });
    if sent.is_err() {
        return false;
    }
    rx.recv_timeout(Duration::from_secs(600))
        .unwrap_or_default()
}

fn set_live_reply(text: String) {
    let _ = slint::invoke_from_event_loop(move || {
        host::Shell::with(|_, app| {
            app.global::<Copilot>().set_live_reply(text.into());
        });
    });
}

/// Sends the request to the event loop and runs one tool on the Studio's
/// own session there; edits refresh the window and arm 「撤销上一步」.
fn run_tool(name: &str, arguments: &serde_json::Value) -> Result<serde_json::Value, String> {
    if name == "cinetic_render" {
        return cinetic_render(arguments);
    }
    if name == "cinetic_review" {
        return cinetic_review(arguments);
    }
    let name = name.to_owned();
    let arguments = arguments.clone();
    let (tx, rx) = mpsc::channel();
    let sent = slint::invoke_from_event_loop(move || {
        let mut outcome: Option<Result<serde_json::Value, String>> = None;
        host::Shell::with(|shell, app| {
            let mut studio = shell.studio.borrow_mut();
            let result = execute_tool(&mut studio, &name, &arguments);
            if result.is_ok() && is_mutating(&name) {
                studio.publish(&app, &shell.models);
                STATE.with_borrow_mut(|state| state.can_undo = true);
                app.global::<Copilot>().set_can_undo(true);
            }
            outcome = Some(result);
        });
        let _ = tx.send(outcome);
    });
    if sent.is_err() {
        return Err("窗口已关闭".to_owned());
    }
    match rx.recv_timeout(Duration::from_secs(180)) {
        Ok(Some(result)) => result,
        Ok(None) => Err("窗口没有响应".to_owned()),
        Err(_) => Err("工具执行超时".to_owned()),
    }
}

fn execute_tool(
    studio: &mut Studio,
    name: &str,
    arguments: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    match name {
        "project_summary" => project_summary(studio),
        "apply_edit" => apply_edit(studio, arguments),
        "undo" => {
            studio.undo();
            Ok(serde_json::json!({ "ok": true }))
        }
        "redo" => {
            studio.redo();
            Ok(serde_json::json!({ "ok": true }))
        }
        "auto_cut_silence" => auto_cut_silence(studio, arguments),
        "auto_sfx" => auto_sfx_tool(studio, arguments),
        "scene_detect" => scene_detect(studio, arguments),
        "split_by_scenes" => split_by_scenes(studio, arguments),
        "duck_audio" => duck_audio(studio, arguments),
        "polish_captions" => polish_captions(studio, arguments),
        "auto_reframe" => auto_reframe(studio, arguments),
        "set_clip_matte" => set_clip_matte(studio, arguments),
        "cut_on_beats" => cut_on_beats(studio, arguments),
        "clip_roll" => clip_trim_tool(studio, arguments, "roll"),
        "clip_slip" => clip_trim_tool(studio, arguments, "slip"),
        "clip_slide" => clip_trim_tool(studio, arguments, "slide"),
        "clip_rate_stretch" => clip_trim_tool(studio, arguments, "stretch"),
        "color_scope_read" => color_scope_read(studio, arguments),
        "audio_loudness" => audio_loudness(studio, arguments),
        "cinetic_scenes" => cinetic_scenes(),
        other => Err(format!("未知工具：{other}")),
    }
}

fn auto_sfx_tool(
    studio: &mut Studio,
    arguments: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    use concat_host::autosfx::Style;
    let style_word = arguments
        .get("style")
        .and_then(|value| value.as_str())
        .unwrap_or("standard");
    let style = Style::parse(style_word).ok_or_else(|| {
        format!("不支持的 style：{style_word}（可选 subtle / standard / energetic）")
    })?;
    let max_count = arguments
        .get("maxCount")
        .and_then(|value| value.as_u64())
        .map(|n| (n as usize).clamp(1, 80));
    let summary = studio.auto_sfx(Some(style), max_count)?;
    Ok(serde_json::json!({
        "ok": true,
        "summary": summary,
        "style": style.word(),
    }))
}

fn cinetic_scenes() -> Result<serde_json::Value, String> {
    use concat_host::cinetic;
    let runtime = cinetic::Runtime::detect()?;
    let scenes = cinetic::scenes(&runtime);
    let list: Vec<serde_json::Value> = scenes
        .into_iter()
        .map(|scene| {
            serde_json::json!({
                "id": scene.id,
                "name": scene.name,
                "script": scene.script.display().to_string(),
                "args": cinetic::format_args(&scene.args),
                "previewFrame": scene.preview_frame,
                "description": scene.description,
            })
        })
        .collect();
    Ok(serde_json::json!({
        "root": runtime.root.display().to_string(),
        "python": runtime.python.display().to_string(),
        "ffmpeg": runtime.ffmpeg_dir.as_ref().map(|dir| dir.display().to_string()),
        "scenes": list,
    }))
}

/// Reviews an exported movie on this worker thread with Cinetic v3's pacing
/// and export-health tools; read-only, reports stay under the project's
/// `cinetic-review` cache.
fn cinetic_review(arguments: &serde_json::Value) -> Result<serde_json::Value, String> {
    use concat_host::cinetic::{self, Runtime};
    let movie = arguments
        .get("movie")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .ok_or("缺少成片路径 movie")?;
    let movie = PathBuf::from(movie)
        .canonicalize()
        .map_err(|e| format!("无法读取成片 {movie}：{e}"))?;
    let ext = movie
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if !matches!(ext.as_str(), "mp4" | "mov" | "mkv" | "webm") {
        return Err(format!("不支持的成片类型 .{ext}（支持 mp4/mov/mkv/webm）"));
    }
    let (tx, rx) = mpsc::channel();
    slint::invoke_from_event_loop(move || {
        host::Shell::with(|shell, _| {
            let studio = shell.studio.borrow();
            let root = studio.session.as_ref().map(|s| PathBuf::from(s.path()));
            let _ = tx.send(root);
        });
    })
    .map_err(|_| "窗口已关闭".to_owned())?;
    let root = rx
        .recv_timeout(Duration::from_secs(10))
        .map_err(|_| "窗口没有响应".to_owned())?
        .ok_or("当前没有打开的工程")?;
    let runtime = Runtime::detect()?;
    let fps = arguments
        .get("fps")
        .and_then(|value| value.as_f64())
        .filter(|value| value.is_finite() && *value > 0.0);
    let size = match (
        arguments.get("width").and_then(|value| value.as_u64()),
        arguments.get("height").and_then(|value| value.as_u64()),
    ) {
        (Some(width), Some(height)) if width > 0 && height > 0 => {
            Some((width as u32, height as u32))
        }
        _ => None,
    };
    let bundle = cinetic::review_bundle(&runtime, &root, &movie, fps, size)?;
    let summary = format!("{}；{}", bundle.pace.summary, bundle.review.summary);
    Ok(serde_json::json!({
        "summary": summary,
        "source": bundle.review.source,
        "reportDir": bundle.review.report_dir,
        "pace": bundle.pace,
        "review": bundle.review,
    }))
}

fn cinetic_arg_list(arguments: &serde_json::Value) -> Vec<String> {
    match arguments.get("args") {
        Some(serde_json::Value::String(text)) => concat_host::cinetic::parse_args(text),
        Some(serde_json::Value::Array(items)) => items
            .iter()
            .filter_map(|item| item.as_str().map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    }
}

/// Renders a Cinetic scene on this worker thread (never the event loop) and
/// then places the finished clip through the Studio's own command path.
fn cinetic_render(arguments: &serde_json::Value) -> Result<serde_json::Value, String> {
    use concat_host::cinetic::{self, Job, Runtime};
    let runtime = Runtime::detect()?;
    // What the request names is resolved here, once: a scene's script, its
    // arguments and the clip's name are the same whatever asked for them,
    // and a script a request names must stay inside the Cinetic checkout
    // (audit 2026-12-23, batch 3).
    let job = Job {
        scene_id: arguments
            .get("sceneId")
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned),
        script: arguments
            .get("script")
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(PathBuf::from),
        args: arguments
            .get("args")
            .is_some_and(|value| !value.is_null())
            .then(|| cinetic_arg_list(arguments)),
        name: arguments
            .get("name")
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned),
        ..Job::default()
    };
    let plan = cinetic::plan(&runtime, &job)?;

    let (tx, rx) = mpsc::channel();
    slint::invoke_from_event_loop(move || {
        host::Shell::with(|shell, _| {
            let studio = shell.studio.borrow();
            let root = studio.session.as_ref().map(|s| PathBuf::from(s.path()));
            let playhead = studio.playhead;
            let _ = tx.send((root, playhead, host::project_epoch()));
        });
    })
    .map_err(|_| "窗口已关闭".to_owned())?;
    let (root, playhead, epoch) = rx
        .recv_timeout(Duration::from_secs(10))
        .map_err(|_| "窗口没有响应".to_owned())?;
    let root = root.ok_or("当前没有打开的工程")?;
    let at = arguments
        .get("at")
        .and_then(|value| value.as_f64())
        .filter(|value| value.is_finite() && *value >= 0.0)
        .unwrap_or(f64::from(playhead.max(0.0)));
    let blend_name = arguments
        .get("blend")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .unwrap_or("screen");
    // A name nobody knows is the default rather than an error: the model
    // asking for "overlay" still gets a clip that screens over the footage.
    let blend = cinetic::blend_from_name(blend_name).unwrap_or(cinetic::DEFAULT_BLEND);

    note_message(&format!("🎬 Cinetic 开始渲染：{}", plan.script.display()));
    // A project opened or closed since the render started is another one:
    // stop the render instead of paying for a clip nobody will place.
    let rendered = cinetic::render_plan_clip(&runtime, &root, &plan, |_| {}, &|| {
        epoch != host::project_epoch()
    })?;
    let (path, info) = (rendered.path, rendered.summary);

    let (tx, rx) = mpsc::channel();
    let clip_name = plan.name.clone();
    slint::invoke_from_event_loop(move || {
        let mut outcome: Result<bool, String> = Err("窗口已关闭".to_owned());
        host::Shell::with(|shell, app| {
            // The render ran for the project that was open when it started.
            // A project opened or closed since is another one: the clip must
            // not land in it (audit 2026-12-23, finding 3).
            if epoch != host::project_epoch() {
                outcome = Err("渲染期间工程已切换，Cinetic 成片没有添加到时间线".to_owned());
                return;
            }
            let mut studio = shell.studio.borrow_mut();
            let placed = crate::cinetic_bank::place(&mut studio, info, &clip_name, at, blend);
            if placed {
                studio.publish(&app, &shell.models);
                STATE.with_borrow_mut(|state| state.can_undo = true);
                app.global::<Copilot>().set_can_undo(true);
            }
            outcome = Ok(placed);
        });
        let _ = tx.send(outcome);
    })
    .map_err(|_| "窗口已关闭".to_owned())?;
    let placed = rx
        .recv_timeout(Duration::from_secs(30))
        .map_err(|_| "窗口没有响应".to_owned())??;
    if !placed {
        return Err("Cinetic 成片已生成，但添加到时间线失败".to_owned());
    }
    Ok(serde_json::json!({
        "ok": true,
        "path": path.display().to_string(),
        "name": plan.name,
        "at": at,
        "blend": blend.name(),
    }))
}

fn duck_audio(
    studio: &mut Studio,
    arguments: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    let clip = parse_clip_id(arguments)?;
    studio.flush_commit();
    let before = studio
        .session
        .as_ref()
        .ok_or("当前没有打开的工程")?
        .document()
        .clone();
    studio.duck_audio(clip);
    let changed = !Doc::ptr_eq(
        &before,
        &studio
            .session
            .as_ref()
            .ok_or("当前没有打开的工程")?
            .document(),
    );
    Ok(serde_json::json!({ "ok": true, "changed": changed }))
}

fn polish_captions(
    studio: &mut Studio,
    arguments: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    let clip = parse_clip_id(arguments)?;
    studio.flush_commit();
    let before = studio
        .session
        .as_ref()
        .ok_or("当前没有打开的工程")?
        .document()
        .clone();
    studio.polish_captions(clip);
    let changed = !Doc::ptr_eq(
        &before,
        &studio
            .session
            .as_ref()
            .ok_or("当前没有打开的工程")?
            .document(),
    );
    Ok(serde_json::json!({ "ok": true, "changed": changed }))
}

fn auto_reframe(
    studio: &mut Studio,
    arguments: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    use crate::studio::auto_edit::ReframeAspect;
    let aspect = match arguments
        .get("aspect")
        .and_then(|value| value.as_str())
        .unwrap_or("vertical")
    {
        "vertical" | "9:16" | "portrait" => ReframeAspect::Vertical,
        "square" | "1:1" => ReframeAspect::Square,
        other => {
            return Err(format!(
                "不支持的画面比例：{other}，请用 vertical 或 square"
            ));
        }
    };
    let clip = parse_clip_id(arguments)?;
    studio.flush_commit();
    let before = studio
        .session
        .as_ref()
        .ok_or("当前没有打开的工程")?
        .document()
        .clone();
    studio.auto_reframe(aspect, clip);
    let changed = !Doc::ptr_eq(
        &before,
        &studio
            .session
            .as_ref()
            .ok_or("当前没有打开的工程")?
            .document(),
    );
    Ok(serde_json::json!({ "ok": true, "changed": changed }))
}

fn set_clip_matte(
    studio: &mut Studio,
    arguments: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    use concat_doc::model::MatteMode;
    let target =
        parse_clip_id(arguments)?.ok_or("set_clip_matte 需要 clipId（被遮罩的目标片段）")?;
    let source_id = arguments
        .get("matteClipId")
        .and_then(|value| value.as_str())
        .filter(|id| !id.trim().is_empty())
        .ok_or("set_clip_matte 需要 matteClipId（作为遮罩的画面片段）")?;
    let source = source_id
        .parse::<ItemId>()
        .map_err(|_| format!("没有这个片段：{source_id}"))?;
    let mode = match arguments
        .get("mode")
        .and_then(|value| value.as_str())
        .unwrap_or("luma")
    {
        "luma" => MatteMode::Luma,
        "lumaInverted" | "luma_inverted" | "inverted" => MatteMode::LumaInverted,
        "alpha" => MatteMode::Alpha,
        "alphaInverted" | "alpha_inverted" => MatteMode::AlphaInverted,
        other => return Err(format!("不支持的遮罩模式：{other}")),
    };
    studio.flush_commit();
    let before = studio
        .session
        .as_ref()
        .ok_or("当前没有打开的工程")?
        .document()
        .clone();
    let previous = std::mem::replace(
        &mut studio.selection,
        vec![target.to_string(), source.to_string()],
    );
    studio.set_matte_from_selection(target, mode);
    studio.selection = previous;
    let changed = !Doc::ptr_eq(
        &before,
        &studio
            .session
            .as_ref()
            .ok_or("当前没有打开的工程")?
            .document(),
    );
    Ok(serde_json::json!({ "ok": true, "changed": changed }))
}

fn clip_trim_tool(
    studio: &mut Studio,
    arguments: &serde_json::Value,
    base: &str,
) -> Result<serde_json::Value, String> {
    let direction = match arguments
        .get("direction")
        .and_then(|value| value.as_str())
        .unwrap_or("forward")
    {
        "forward" | "later" | "longer" | "right" => "forward",
        "back" | "earlier" | "shorter" | "left" => "back",
        other => return Err(format!("不支持的方向：{other}，请用 forward 或 back")),
    };
    let frames = arguments
        .get("frames")
        .and_then(|value| value.as_u64())
        .unwrap_or(1)
        .clamp(1, 240);
    let clip = parse_clip_id(arguments)?;
    studio.flush_commit();
    let before = studio
        .session
        .as_ref()
        .ok_or("当前没有打开的工程")?
        .document()
        .clone();
    let action = format!("{base}-{direction}");
    for _ in 0..frames {
        studio.trim_step(&action, clip);
    }
    let changed = !Doc::ptr_eq(
        &before,
        &studio
            .session
            .as_ref()
            .ok_or("当前没有打开的工程")?
            .document(),
    );
    if !changed {
        return Err(match base {
            "roll" => "滚动编辑没有生效：需要片段与相邻片段紧贴，并且有时间线空间".to_owned(),
            "slip" => "滑移没有生效：片段没有可移动的源素材余量".to_owned(),
            "slide" => "滑移位置没有生效：片段被相邻片段或边界挡住".to_owned(),
            _ => "变速拉伸没有生效：仅支持线性变速的视频/音频片段".to_owned(),
        });
    }
    Ok(serde_json::json!({ "ok": true, "changed": true, "frames": frames }))
}

fn color_scope_read(
    studio: &mut Studio,
    arguments: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    let time = arguments
        .get("time")
        .and_then(|value| value.as_f64())
        .filter(|time| time.is_finite() && *time >= 0.0);
    let report = studio.read_scopes(time)?;
    serde_json::to_value(report).map_err(|error| format!("无法序列化示波器读数：{error}"))
}

fn audio_loudness(
    studio: &mut Studio,
    arguments: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    let clip = parse_clip_id(arguments)?;
    let audio = studio.read_loudness(clip)?;
    serde_json::to_value(audio).map_err(|error| format!("无法序列化响度读数：{error}"))
}

fn parse_clip_id(arguments: &serde_json::Value) -> Result<Option<ItemId>, String> {
    arguments
        .get("clipId")
        .and_then(|value| value.as_str())
        .filter(|id| !id.trim().is_empty())
        .map(|id| {
            id.parse::<ItemId>()
                .map_err(|_| format!("没有这个片段：{id}"))
        })
        .transpose()
}

fn scene_options(arguments: &serde_json::Value) -> concat_host::scene::Options {
    let mut options = concat_host::scene::Options::default();
    if let Some(threshold) = arguments.get("threshold").and_then(|value| value.as_f64()) {
        options.threshold = threshold as f32;
    }
    if let Some(min_scene) = arguments.get("minScene").and_then(|value| value.as_f64()) {
        options.min_scene = min_scene;
    }
    options
}

fn scene_detect(
    studio: &mut Studio,
    arguments: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    let clip = parse_clip_id(arguments)?;
    studio.flush_commit();
    let session = studio.session.as_ref().ok_or("当前没有打开的工程")?;
    let doc = session.document();
    let report = concat_host::scene::analyze(&doc, clip, scene_options(arguments))?;
    let cuts: Vec<serde_json::Value> = report
        .cuts
        .iter()
        .map(|cut| {
            serde_json::json!({
                "time": cut.time,
                "source": cut.source,
                "score": cut.score,
            })
        })
        .collect();
    Ok(serde_json::json!({
        "clipId": report.clip.to_string(),
        "clipStart": report.clip_start,
        "clipEnd": report.clip_end,
        "threshold": report.threshold,
        "cuts": cuts,
        "note": report.note,
    }))
}

fn split_by_scenes(
    studio: &mut Studio,
    arguments: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    let clip = parse_clip_id(arguments)?;
    studio.flush_commit();
    let session = studio.session.as_ref().ok_or("当前没有打开的工程")?;
    let doc = session.document();
    let report = concat_host::scene::analyze(&doc, clip, scene_options(arguments))?;
    if report.cuts.is_empty() {
        return Ok(serde_json::json!({
            "ok": true,
            "cuts": 0,
            "note": report.note,
        }));
    }
    let cuts = apply_scene_splits(studio, &report)?;
    Ok(serde_json::json!({
        "ok": true,
        "cuts": cuts,
    }))
}

/// Applies a scene-detect report as one undoable batch of splits. Shared by
/// the Copilot tool and the 「按镜头切分」 panel button.
pub(crate) fn apply_scene_splits(
    studio: &mut Studio,
    report: &concat_host::scene::Report,
) -> Result<usize, String> {
    if report.cuts.is_empty() {
        return Ok(0);
    }
    let clip_id = report.clip.to_string();
    // Split from the last cut backwards, so the original clip id still
    // covers every earlier cut point as later pieces are peeled off.
    let mut times: Vec<f64> = report.cuts.iter().map(|cut| cut.time).collect();
    times.sort_by(|a, b| b.total_cmp(a));
    let commands: Vec<serde_json::Value> = times
        .iter()
        .map(|time| {
            serde_json::json!({
                "op": "splitClips",
                "clipIds": [clip_id.clone()],
                "time": time,
            })
        })
        .collect();
    let batch = serde_json::json!({ "op": "batch", "commands": commands });
    apply_edit(studio, &serde_json::json!({ "command": batch }))?;
    Ok(times.len())
}

fn cut_on_beats(
    studio: &mut Studio,
    arguments: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    let clip = parse_clip_id(arguments)?;
    studio.flush_commit();
    let before = studio
        .session
        .as_ref()
        .ok_or("当前没有打开的工程")?
        .document()
        .clone();
    let previous = studio.selection.clone();
    if let Some(id) = clip {
        studio.selection = vec![id.to_string()];
    }
    studio.cut_on_beats();
    studio.selection = previous;
    let changed = !Doc::ptr_eq(
        &before,
        &studio
            .session
            .as_ref()
            .ok_or("当前没有打开的工程")?
            .document(),
    );
    Ok(serde_json::json!({ "ok": true, "changed": changed }))
}

fn project_summary(studio: &mut Studio) -> Result<serde_json::Value, String> {
    studio.flush_commit();
    let session = studio.session.as_ref().ok_or("当前没有打开的工程")?;
    let doc = session.document();
    let mut clips = Vec::new();
    if let Some(sequence) = doc_view::showing(&doc) {
        for lane in doc_view::lanes_of(&doc, sequence) {
            for (id, item) in doc_view::on_lane(&doc, lane) {
                let mut entry = serde_json::json!({
                    "id": id.to_string(),
                    "kind": format!("{:?}", doc_view::kind(&doc, item)),
                    "lane": lane.to_string(),
                    "start": doc_view::start_s(item),
                    "duration": doc_view::len_s(item),
                    "end": doc_view::end_s(item),
                });
                if let Content::Media(cut) = &item.content
                    && let Some(media) = doc.media.get(cut.media)
                {
                    entry["media"] = serde_json::json!(media.path);
                    entry["mediaId"] = serde_json::json!(cut.media.to_string());
                }
                clips.push(entry);
            }
        }
    }
    let (width, height) = doc_view::frame_size(&doc);
    Ok(serde_json::json!({
        "name": session.name(),
        "duration": doc_view::secs(doc_view::duration(&doc)),
        "fps": doc_view::rate(&doc),
        "width": width,
        "height": height,
        "playhead": studio.playhead,
        "selection": studio.selection,
        "clips": clips,
    }))
}

fn apply_edit(
    studio: &mut Studio,
    arguments: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    let raw = arguments
        .get("command")
        .ok_or_else(|| "apply_edit 缺少 command 参数".to_owned())?;
    let wire: concat_api::wire::Command = serde_json::from_value(raw.clone())
        .map_err(|error| format!("编辑命令格式不对：{error}"))?;
    let command = {
        let document = studio.committed();
        concat_api::wire::to_doc(document, &wire)
    }
    .map_err(|error| format!("编辑命令无法使用：{error}"))?;
    if studio.session.is_none() {
        return Err("当前没有打开的工程".to_owned());
    }
    studio.close_source();
    match studio.apply_remote(command) {
        Ok(created) => Ok(serde_json::json!({
            "ok": true,
            "createdId": created.map(|id| id.to_string()),
        })),
        Err(why) => Err(why),
    }
}

fn auto_cut_silence(
    studio: &mut Studio,
    arguments: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    let clip = arguments
        .get("clipId")
        .and_then(|value| value.as_str())
        .filter(|id| !id.trim().is_empty())
        .map(|id| {
            id.parse::<ItemId>()
                .map_err(|_| format!("没有这个片段：{id}"))
        })
        .transpose()?;
    studio.flush_commit();
    let session = studio.session.as_ref().ok_or("当前没有打开的工程")?;
    let doc = session.document();
    let project = session.path().to_owned();
    let mut options = concat_host::autocut::Options::default();
    if let Some(db) = arguments
        .get("thresholdDb")
        .and_then(|value| value.as_f64())
    {
        options.threshold_db = db;
    }
    let report = concat_host::autocut::analyze(&doc, Some(project.as_str()), clip, options)?;
    if report.suggestions.is_empty() {
        return Ok(serde_json::json!({
            "ok": true,
            "cuts": 0,
            "savings": 0.0,
            "note": report.note,
        }));
    }
    let count = report.suggestions.len();
    let spans: Vec<CutSpan> = report
        .suggestions
        .iter()
        .map(|suggestion| -> Result<CutSpan, String> {
            let from = Tick::from_display_seconds(suggestion.cut_start)
                .ok_or_else(|| "切段时间超出范围".to_owned())?;
            let to = Tick::from_display_seconds(suggestion.cut_end)
                .ok_or_else(|| "切段时间超出范围".to_owned())?;
            Ok(CutSpan { from, to })
        })
        .collect::<Result<_, _>>()?;
    studio.close_source();
    let _ = studio.apply_remote(Command::RoughCut {
        item: report.clip,
        spans,
    });
    let after = studio
        .session
        .as_ref()
        .ok_or("当前没有打开的工程")?
        .document();
    if Doc::ptr_eq(&doc, &after) {
        return Err("未能剪除静音：片段需为恒定速度，且静音不能贴着片段首尾".to_owned());
    }
    Ok(serde_json::json!({
        "ok": true,
        "cuts": count,
        "savings": report.savings,
    }))
}

/// Keeps the conversation within a window: drops whole oldest turns (from
/// one user message to the next) so tool calls never lose their results.
fn trim_history(history: &mut Vec<serde_json::Value>) {
    const KEEP: usize = 40;
    while history.len() > KEEP {
        let next_turn = history
            .iter()
            .enumerate()
            .skip(2)
            .find(|(_, message)| message.get("role").and_then(|role| role.as_str()) == Some("user"))
            .map(|(index, _)| index);
        match next_turn {
            Some(index) if index > 1 => {
                history.drain(1..index);
            }
            _ => break,
        }
    }
}

pub(super) fn bind(app: &App) {
    let ui = app.global::<Copilot>();
    load_config(&ui);
    let restored = load_history();
    if !restored.is_empty() {
        let shown = shown_from_history(&restored);
        STATE.with_borrow_mut(|state| {
            state.history = restored;
            state.shown = shown;
        });
        STATE.with_borrow(|state| publish(&ui, state));
    }

    ui.on_send(move |text| {
        let prompt = text.trim().to_owned();
        if prompt.is_empty() {
            return;
        }
        host::Shell::with(|_, app| {
            let ui = app.global::<Copilot>();
            if ui.get_busy() {
                return;
            }
            let config = concat_host::copilot::Config {
                base_url: ui.get_base_url().to_string(),
                api_key: ui.get_api_key().to_string(),
                model: ui.get_model().to_string(),
            };
            if let Err(why) = config.check() {
                push_message(&app, "error", &why);
                ui.set_status("请先在「设置」里填写接口地址与模型名称".into());
                return;
            }
            let generation = STATE.with_borrow_mut(|state| {
                state.generation = state.generation.wrapping_add(1);
                if state.history.is_empty() {
                    state.history.push(serde_json::json!({
                        "role": "system",
                        "content": concat_host::copilot::system_prompt(),
                    }));
                }
                state.history.push(serde_json::json!({
                    "role": "user",
                    "content": prompt.as_str(),
                }));
                trim_history(&mut state.history);
                state.shown.push(CopilotMessage {
                    role: "user".into(),
                    text: prompt.clone().into(),
                });
                state.generation
            });
            STATE.with_borrow(|state| publish(&ui, state));
            ui.set_input("".into());
            ui.set_busy(true);
            ui.set_status("AI 正在思考…".into());

            let history = STATE.with_borrow(|state| state.history.clone());
            std::thread::spawn(move || {
                let mut history = history;
                let mut executor = |name: &str,
                                    arguments: &serde_json::Value|
                 -> Result<serde_json::Value, String> {
                    set_live_reply(String::new());
                    if is_mutating(name) && !confirm_on_ui(name, arguments) {
                        note_message(&format!("✋ 已拒绝 {name}：本轮未改动工程"));
                        return Err("用户拒绝了此操作".to_owned());
                    }
                    let result = run_tool(name, arguments);
                    match &result {
                        Ok(value) => note_message(&format!("⚙ 已执行 {name}：{value}")),
                        Err(why) => note_message(&format!("⚠ {name} 失败：{why}")),
                    }
                    result
                };
                let mut live = String::new();
                let mut sent = 0usize;
                let mut last_flush = std::time::Instant::now();
                let mut on_delta = |delta: &str| {
                    live.push_str(delta);
                    if live.len().saturating_sub(sent) >= 24
                        || last_flush.elapsed() >= Duration::from_millis(120)
                    {
                        sent = live.len();
                        last_flush = std::time::Instant::now();
                        set_live_reply(live.clone());
                    }
                };
                let outcome = concat_host::copilot::run_turn_streaming(
                    &config,
                    &mut history,
                    &mut executor,
                    &mut on_delta,
                );
                let _ = slint::invoke_from_event_loop(move || {
                    host::Shell::with(|_, app| {
                        let ui = app.global::<Copilot>();
                        ui.set_busy(false);
                        ui.set_live_reply("".into());
                        ui.set_pending(false);
                        let latest = STATE.with_borrow(|state| state.generation == generation);
                        if !latest {
                            return;
                        }
                        STATE.with_borrow_mut(|state| {
                            state.history = history;
                            match &outcome {
                                Ok(answer) => state.shown.push(CopilotMessage {
                                    role: "assistant".into(),
                                    text: answer.trim().into(),
                                }),
                                Err(why) => state.shown.push(CopilotMessage {
                                    role: "error".into(),
                                    text: why.clone().into(),
                                }),
                            }
                            save_history(&state.history);
                        });
                        ui.set_status(match &outcome {
                            Ok(_) => "完成".into(),
                            Err(_) => "出错，请查看对话中的提示".into(),
                        });
                        STATE.with_borrow(|state| publish(&ui, state));
                    });
                });
            });
        });
    });

    ui.on_configure(move |action| {
        host::Shell::with(|shell, app| {
            let ui = app.global::<Copilot>();
            match action.as_str() {
                "toggle-settings" => ui.set_show_settings(!ui.get_show_settings()),
                "save" => match save_config(&ui) {
                    Ok(()) => ui.set_status("设置已保存".into()),
                    Err(why) => ui.set_status(why.into()),
                },
                "clear" => {
                    STATE.with_borrow_mut(|state| {
                        state.generation = state.generation.wrapping_add(1);
                        state.history.clear();
                        state.shown.clear();
                        state.can_undo = false;
                        let _ = state.pending_tx.take();
                    });
                    if let Some(path) = history_path() {
                        let _ = std::fs::remove_file(path);
                    }
                    STATE.with_borrow(|state| publish(&ui, state));
                    ui.set_busy(false);
                    ui.set_pending(false);
                    ui.set_live_reply("".into());
                    ui.set_status("已清空对话".into());
                }
                "undo" => {
                    let mut studio = shell.studio.borrow_mut();
                    studio.undo();
                    studio.publish(&app, &shell.models);
                    ui.set_can_undo(false);
                    drop(studio);
                    STATE.with_borrow_mut(|state| {
                        state.can_undo = false;
                        state.shown.push(CopilotMessage {
                            role: "tool".into(),
                            text: "↶ 已撤销上一步 Copilot 编辑".into(),
                        });
                    });
                    STATE.with_borrow(|state| publish(&ui, state));
                    ui.set_status("已撤销上一步".into());
                }
                _ => {}
            }
        });
    });

    ui.on_confirm(move |approved| {
        host::Shell::with(|_, app| {
            let ui = app.global::<Copilot>();
            ui.set_pending(false);
            let tx = STATE.with_borrow_mut(|state| state.pending_tx.take());
            if let Some(tx) = tx {
                let _ = tx.send(approved);
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::{cinetic_arg_list, short, trim_history};

    /// The model may send a scene's arguments as one line or as a list; both
    /// reach the script as the same words, and anything that is neither is
    /// no arguments at all rather than an error.
    #[test]
    fn scene_arguments_are_read_as_a_line_or_as_a_list() {
        let json = |text: &str| serde_json::from_str::<serde_json::Value>(text).expect("json");
        assert_eq!(
            cinetic_arg_list(&json(r#"{"args":"--title \"开场 标题\" --loop"}"#)),
            ["--title", "开场 标题", "--loop"]
        );
        assert_eq!(
            cinetic_arg_list(&json(r#"{"args":["--loop",3,null,"--fps"]}"#)),
            ["--loop", "--fps"],
            "a list is taken as it is, minus what is not a string"
        );
        assert!(cinetic_arg_list(&json("{}")).is_empty());
        assert!(cinetic_arg_list(&json(r#"{"args":null}"#)).is_empty());
        assert!(cinetic_arg_list(&json(r#"{"args":7}"#)).is_empty());
    }

    #[test]
    fn trim_history_drops_whole_oldest_turns() {
        let mut history = vec![serde_json::json!({ "role": "system", "content": "s" })];
        for i in 0..30 {
            history.push(serde_json::json!({ "role": "user", "content": format!("q{i}") }));
            history.push(serde_json::json!({ "role": "assistant", "content": "a" }));
            history.push(serde_json::json!({
                "role": "assistant",
                "tool_calls": [{ "id": "c", "type": "function", "function": { "name": "undo", "arguments": "{}" } }]
            }));
            history
                .push(serde_json::json!({ "role": "tool", "tool_call_id": "c", "content": "{}" }));
        }
        trim_history(&mut history);
        assert!(history.len() <= 40, "{}", history.len());
        assert_eq!(history[0]["role"], "system");
        assert_eq!(history[1]["role"], "user", "must start on a whole turn");
        let last_tool = history
            .iter()
            .rev()
            .find(|message| message["role"] == "tool")
            .expect("tool message kept");
        assert!(history.iter().any(|message| {
            message["role"] == "assistant"
                && message["tool_calls"][0]["id"] == last_tool["tool_call_id"]
        }));
    }

    #[test]
    fn short_collapses_whitespace_and_caps() {
        assert_eq!(short("a\n b   c", 10), "a b c");
        assert_eq!(short("abcdef", 3), "abc…");
    }
}
