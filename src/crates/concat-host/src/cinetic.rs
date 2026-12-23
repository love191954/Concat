// SPDX-License-Identifier: AGPL-3.0-or-later
//! Code-driven motion scenes rendered by Cinetic Studio.
//!
//! Cinetic is an external Python/Skia renderer: a scene is a Python script
//! that writes either one PNG frame (`--frame N`) or a whole MP4 to
//! `--output`. This module only locates the runtime, discovers scene
//! manifests, runs the script as a child process and caches the result under
//! the open project. It does not interpret the motion itself - the same
//! doctrine as `templates` and `packs`.

use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, VecDeque},
    env, fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{mpsc, Arc, Mutex, OnceLock},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
#[cfg(windows)]
use std::os::windows::process::CommandExt;

/// What a Cinetic invocation produces.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputKind {
    /// One PNG still at a frame number.
    Still,
    /// A complete MP4 clip.
    Video,
}

impl OutputKind {
    fn tag(self) -> u8 {
        match self {
            Self::Still => 1,
            Self::Video => 2,
        }
    }
}

/// Where the Cinetic runtime lives on this machine.
///
/// Detection prefers the `CONCAT_CINETIC_ROOT`, `CONCAT_CINETIC_PYTHON` and
/// `CONCAT_CINETIC_FFMPEG` environment overrides, then the D-drive install
/// used while developing this integration. The FFmpeg folder is optional but
/// important: the full build with libx264 lives at `D:\ffmpeg\bin`, whereas a
/// toolchain build elsewhere may lack the H.264 encoder Cinetic needs.
#[derive(Clone, Debug)]
pub struct Runtime {
    /// Cinetic repository root (contains `examples/`, `skills/`).
    pub root: PathBuf,
    /// Python interpreter inside the Cinetic virtual environment.
    pub python: PathBuf,
    /// Folder holding an FFmpeg build with libx264, prepended to `PATH`.
    pub ffmpeg_dir: Option<PathBuf>,
}

impl Runtime {
    /// Locate the Cinetic checkout, virtualenv Python and FFmpeg build.
    pub fn detect() -> Result<Self, String> {
        let root = if let Some(path) = env::var_os("CONCAT_CINETIC_ROOT") {
            let path = PathBuf::from(path);
            if !path.is_dir() {
                return Err(format!(
                    "CONCAT_CINETIC_ROOT 指向的目录不存在：{}",
                    path.display()
                ));
            }
            path
        } else {
            [r"D:\Cinetic", r"C:\Cinetic"]
                .into_iter()
                .map(PathBuf::from)
                .find(|path| path.is_dir())
                .ok_or_else(|| {
                    "未找到 Cinetic：请把仓库克隆到 D:\\Cinetic，或设置 CONCAT_CINETIC_ROOT".to_owned()
                })?
        };
        let python = if let Some(path) = env::var_os("CONCAT_CINETIC_PYTHON") {
            let path = PathBuf::from(path);
            if !path.is_file() {
                return Err(format!(
                    "CONCAT_CINETIC_PYTHON 指向的程序不存在：{}",
                    path.display()
                ));
            }
            path
        } else {
            [
                root.join(".venv").join("Scripts").join("python.exe"),
                root.join(".venv").join("bin").join("python"),
                root.join("venv").join("Scripts").join("python.exe"),
            ]
            .into_iter()
            .find(|path| path.is_file())
            .ok_or_else(|| {
                format!(
                    "Cinetic 虚拟环境不存在：{} 下没有 .venv/Scripts/python.exe",
                    root.display()
                )
            })?
        };
        let ffmpeg_dir = env::var_os("CONCAT_CINETIC_FFMPEG")
            .map(PathBuf::from)
            .and_then(ffmpeg_dir_from)
            .or_else(|| ffmpeg_dir_from(PathBuf::from(r"D:\ffmpeg\bin")));
        Ok(Self {
            root,
            python,
            ffmpeg_dir,
        })
    }

    /// `PATH` for the child process: full FFmpeg and the virtualenv first.
    pub fn path_env(&self) -> std::ffi::OsString {
        let mut paths = Vec::new();
        if let Some(dir) = &self.ffmpeg_dir {
            paths.push(dir.clone());
        }
        if let Some(dir) = self.python.parent() {
            paths.push(dir.to_path_buf());
        }
        if let Some(existing) = env::var_os("PATH") {
            paths.extend(env::split_paths(&existing));
        }
        env::join_paths(paths).unwrap_or_else(|_| env::var_os("PATH").unwrap_or_default())
    }
}

fn ffmpeg_dir_from(path: PathBuf) -> Option<PathBuf> {
    if path.is_dir() {
        Some(path)
    } else if path.is_file() {
        path.parent().map(Path::to_path_buf)
    } else {
        None
    }
}

/// A `cinetic.json` beside a script folder.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct Manifest {
    /// Display name; defaults to the folder name.
    pub name: String,
    /// Scene script, relative to the manifest folder unless absolute.
    pub script: String,
    /// Extra arguments passed before `--frame` / `--output`.
    pub args: Vec<String>,
    /// Frame used for the still preview in the browser.
    pub preview_frame: u32,
    /// One-line explanation shown under the scene selector.
    pub description: String,
}

impl Default for Manifest {
    fn default() -> Self {
        Self {
            name: String::new(),
            script: String::new(),
            args: Vec::new(),
            preview_frame: 120,
            description: String::new(),
        }
    }
}

/// One runnable scene discovered under a Cinetic checkout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scene {
    /// Stable id (the manifest folder name, or `jump.ink`).
    pub id: String,
    /// Display name.
    pub name: String,
    /// Absolute path to the Python script.
    pub script: PathBuf,
    /// Extra script arguments.
    pub args: Vec<String>,
    /// Frame to draw for the preview still.
    pub preview_frame: u32,
    /// Short description.
    pub description: String,
}

/// Parse `folder/cinetic.json` into a scene.
pub fn scene_from_manifest(folder: &Path) -> Result<Scene, String> {
    let manifest_path = folder.join("cinetic.json");
    let text = fs::read_to_string(&manifest_path)
        .map_err(|e| format!("读取 {} 失败：{e}", manifest_path.display()))?;
    let manifest: Manifest = serde_json::from_str(&text)
        .map_err(|e| format!("解析 {} 失败：{e}", manifest_path.display()))?;
    let raw_script = PathBuf::from(manifest.script.trim());
    if manifest.script.trim().is_empty() {
        return Err(format!("{} 没有填写 script", manifest_path.display()));
    }
    let script = if raw_script.is_absolute() {
        raw_script
    } else {
        folder.join(raw_script)
    };
    let script = script.canonicalize().map_err(|e| {
        format!(
            "{} 指向的脚本不存在：{}（{e}）",
            manifest_path.display(),
            script.display()
        )
    })?;
    let id = folder
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("scene")
        .to_owned();
    let name = if manifest.name.trim().is_empty() {
        id.clone()
    } else {
        manifest.name.trim().to_owned()
    };
    Ok(Scene {
        id,
        name,
        script,
        args: manifest.args,
        preview_frame: manifest.preview_frame,
        description: manifest.description,
    })
}

/// Scenes available under a Cinetic checkout.
///
/// Folders under `examples/` and `scenes/` that contain a `cinetic.json` are
/// listed, plus the bundled `examples/jump/ink.py` demo when it is present.
pub fn scenes(runtime: &Runtime) -> Vec<Scene> {
    let mut found = Vec::new();
    for group in ["examples", "scenes"] {
        let Ok(entries) = fs::read_dir(runtime.root.join(group)) else {
            continue;
        };
        for entry in entries.flatten() {
            let folder = entry.path();
            if !folder.is_dir() || !folder.join("cinetic.json").is_file() {
                continue;
            }
            match scene_from_manifest(&folder) {
                Ok(scene) => found.push(scene),
                Err(error) => log::warn!("cinetic: {error}"),
            }
        }
    }
    let jump = runtime.root.join("examples").join("jump").join("ink.py");
    if jump.is_file() && let Ok(script) = jump.canonicalize() && !found.iter().any(|scene| scene.script == script) {
        found.push(Scene {
            id: "jump.ink".to_owned(),
            name: "Jump · 水墨飞溅".to_owned(),
            script,
            args: vec!["--ink".to_owned(), "Cobalt".to_owned()],
            preview_frame: 270,
            description:
                "Cinetic 官方示例：5 秒 1080p60 水墨文字动效；参数改成 --ink Lagoon / Coral 可换配色"
                    .to_owned(),
        });
    }
    found.sort_by(|a, b| a.name.cmp(&b.name));
    found
}

/// Split a small command-line string into arguments, honouring quotes.
///
/// This is what the panel's single argument field uses: `--ink "Coral Reef"`
/// becomes two arguments, empty input becomes an empty list.
pub fn parse_args(input: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut started = false;
    let mut quote: Option<char> = None;
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else if ch == '\\' && q == '"' && chars.peek() == Some(&'"') {
                current.push(chars.next().unwrap_or('\\'));
            } else {
                current.push(ch);
            }
            continue;
        }
        match ch {
            '"' | '\'' => {
                quote = Some(ch);
                started = true;
            }
            c if c.is_whitespace() => {
                if started {
                    args.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            c => {
                current.push(c);
                started = true;
            }
        }
    }
    if started {
        args.push(current);
    }
    args
}

/// Format arguments back into one field string, quoting tokens with spaces.
pub fn format_args(args: &[String]) -> String {
    args.iter()
        .map(|arg| {
            let needs_quotes = arg.is_empty()
                || arg.chars().any(char::is_whitespace)
                || arg.contains('"')
                || arg.contains('\'');
            if needs_quotes {
                format!("\"{}\"", arg.replace('"', "\\\""))
            } else {
                arg.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Stops a script and everything it started.
///
/// A Cinetic scene shells out to FFmpeg for its encode, so killing only the
/// Python process used to leave that child running against a scratch folder
/// nobody cleans up.
fn kill_tree(child: &mut Child) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let pid = child.id().to_string();
        let _ = Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid])
            .creation_flags(0x0800_0000)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Render a Cinetic script to `output`, reporting stdout lines as they come.
///
/// The script contract is deliberately tiny: it receives any extra `args`,
/// then `--frame N` for a still (none for video), then `--output PATH`.
pub fn run_script(
    runtime: &Runtime,
    script: &Path,
    args: &[String],
    kind: OutputKind,
    frame: Option<u32>,
    output: &Path,
) -> Result<(), String> {
    run_script_with(runtime, script, args, kind, frame, output, |_| {})
}

/// [`run_script`] while forwarding each non-empty stdout line to `on_progress`.
pub fn run_script_with(
    runtime: &Runtime,
    script: &Path,
    args: &[String],
    kind: OutputKind,
    frame: Option<u32>,
    output: &Path,
    on_progress: impl FnMut(&str),
) -> Result<(), String> {
    run_script_cancellable(runtime, script, args, kind, frame, output, on_progress, &|| false)
}

/// [`run_script_with`] that stops the script as soon as `cancelled` says so.
///
/// The child used to be waited on with a blocking `wait()` after stdout ran
/// dry, so a project closed or switched mid-render left the render running
/// to the end and held its whole stderr in memory (audit 2026-12-23,
/// batch 2). Now stdout arrives through a channel, stderr keeps only its
/// last lines, and the child is polled so a cancel lands at once.
pub fn run_script_cancellable(
    runtime: &Runtime,
    script: &Path,
    args: &[String],
    kind: OutputKind,
    frame: Option<u32>,
    output: &Path,
    mut on_progress: impl FnMut(&str),
    cancelled: &dyn Fn() -> bool,
) -> Result<(), String> {
    let script = script.canonicalize().map_err(|e| {
        format!(
            "找不到 Cinetic 脚本 {}：{e}",
            script.display()
        )
    })?;
    if kind == OutputKind::Still && frame.is_none() {
        return Err("渲染 Cinetic 单帧需要指定帧号".to_owned());
    }
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("创建输出目录 {} 失败：{e}", parent.display()))?;
    }
    if output.exists() {
        fs::remove_file(output)
            .map_err(|e| format!("清理旧输出 {} 失败：{e}", output.display()))?;
    }
    let mut cmd = Command::new(&runtime.python);
    cmd.arg(&script).args(args);
    if kind == OutputKind::Still {
        cmd.arg("--frame").arg(frame.unwrap_or(0).to_string());
    }
    cmd.arg("--output").arg(output);
    if let Some(dir) = script.parent() {
        cmd.current_dir(dir);
    }
    let temp = scratch_temp_dir();
    let _ = fs::create_dir_all(&temp);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("PATH", runtime.path_env())
        .env("TEMP", &temp)
        .env("TMP", &temp)
        .env("TMPDIR", &temp)
        .env("PYTHONUTF8", "1")
        .env("PYTHONIOENCODING", "utf-8")
        .env("PYTHONUNBUFFERED", "1");
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    let mut child = cmd.spawn().map_err(|e| {
        format!(
            "启动 Cinetic 渲染失败（{}）：{e}",
            runtime.python.display()
        )
    })?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    // stdout lines travel through a channel so the loop below owns the
    // child and can cancel it; stderr keeps its last lines only.
    let (sender, receiver) = mpsc::channel::<String>();
    let stdout_reader = stdout.map(|stream| {
        let sender = sender.clone();
        thread::spawn(move || {
            for line in BufReader::new(stream).lines().map_while(Result::ok) {
                let line = line.trim_end().to_owned();
                if line.trim().is_empty() {
                    continue;
                }
                if sender.send(line).is_err() {
                    break;
                }
            }
        })
    });
    drop(sender);
    let stderr_reader = stderr.map(|stream| {
        thread::spawn(move || {
            let mut last: VecDeque<String> = VecDeque::new();
            for line in BufReader::new(stream).lines().map_while(Result::ok) {
                if last.len() >= 40 {
                    last.pop_front();
                }
                last.push_back(line);
            }
            last
        })
    });
    let mut recent: VecDeque<String> = VecDeque::new();
    let status = loop {
        while let Ok(line) = receiver.try_recv() {
            on_progress(&line);
            if recent.len() >= 40 {
                recent.pop_front();
            }
            recent.push_back(line);
        }
        if cancelled() {
            kill_tree(&mut child);
            // A half-written output must never look like a finished render.
            let _ = fs::remove_file(output);
            return Err("Cinetic 渲染已取消".to_owned());
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => thread::sleep(Duration::from_millis(120)),
            Err(error) => {
                kill_tree(&mut child);
                let _ = fs::remove_file(output);
                return Err(format!("等待 Cinetic 渲染结束失败：{error}"));
            }
        }
    };
    // The pipe closes with the child, so this ends on its own; the timeout
    // only guards a grandchild that still holds it.
    while let Ok(line) = receiver.recv_timeout(Duration::from_millis(300)) {
        on_progress(&line);
        if recent.len() >= 40 {
            recent.pop_front();
        }
        recent.push_back(line);
    }
    if let Some(reader) = stdout_reader {
        let _ = reader.join();
    }
    let stderr = stderr_reader
        .map(|reader| reader.join().unwrap_or_default())
        .unwrap_or_default()
        .into_iter()
        .collect::<Vec<_>>()
        .join("\n");
    if !status.success() {
        let stdout = recent.into_iter().collect::<Vec<_>>().join("\n");
        log::warn!(
            "cinetic: {} 退出失败：{}",
            script.display(),
            if stderr.trim().is_empty() { &stdout } else { &stderr }
        );
        let detail = tail(&stderr, 12).or_else(|| tail(&stdout, 12));
        return Err(match detail {
            Some(detail) => format!("Cinetic 渲染失败：{detail}"),
            None => format!(
                "Cinetic 渲染失败（退出码 {}）",
                status.code().unwrap_or(-1)
            ),
        });
    }
    if !output.is_file() {
        return Err(format!(
            "Cinetic 脚本已结束，但没有生成输出文件：{}",
            output.display()
        ));
    }
    Ok(())
}

fn tail(text: &str, lines: usize) -> Option<String> {
    let nonempty: Vec<&str> = text
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.trim().is_empty())
        .collect();
    if nonempty.is_empty() {
        return None;
    }
    let start = nonempty.len().saturating_sub(lines);
    Some(nonempty[start..].join("\n"))
}

fn scratch_temp_dir() -> PathBuf {
    let base = env::var_os("CONCAT_CINETIC_TEMP")
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(r"D:\Temp")).filter(|path| path.is_dir()))
        .unwrap_or_else(env::temp_dir);
    base.join("concat-cinetic")
}

/// Stable cache key for a script invocation.
pub fn cache_key(
    script: &Path,
    args: &[String],
    kind: OutputKind,
    frame: Option<u32>,
) -> Result<String, String> {
    let bytes = fs::read(script)
        .map_err(|e| format!("读取 Cinetic 脚本 {} 失败：{e}", script.display()))?;
    let mut seed = Vec::new();
    seed.extend_from_slice(script.to_string_lossy().as_bytes());
    seed.push(0);
    seed.extend_from_slice(&bytes);
    seed.push(0);
    seed.push(kind.tag());
    seed.extend_from_slice(&frame.unwrap_or(0).to_le_bytes());
    for arg in args {
        seed.extend_from_slice(arg.as_bytes());
        seed.push(0);
    }
    Ok(format!("v1-{:016x}", crate::media::fnv1a(&seed)))
}

/// Render a still or video through the project cache and return the file.
///
/// Results live in `<project>/cinetic/<key>/`; a second request with the
/// same script, arguments, kind and frame reuses the existing render.
pub fn render_cached(
    runtime: &Runtime,
    project_root: &Path,
    script: &Path,
    args: &[String],
    kind: OutputKind,
    frame: Option<u32>,
) -> Result<PathBuf, String> {
    render_cached_with(runtime, project_root, script, args, kind, frame, |_| {})
}

/// File name of a cached full render. Every script/args combination has
/// its own cache key, so the file name is unique as well as its folder:
/// relinking a moved project matches by basename and must not see two
/// different animations both called `render.mp4`.
pub fn video_filename(key: &str) -> String {
    format!("cinetic-{key}.mp4")
}

/// A finished render already sitting in the cache, under its own name or
/// the pre-0.18.1 one.
fn cached_file(file: &Path, folder: &Path, kind: OutputKind) -> Option<PathBuf> {
    let filled = |path: &Path| {
        path.is_file() && fs::metadata(path).map(|m| m.len() > 0).unwrap_or(false)
    };
    if filled(file) {
        return Some(file.to_path_buf());
    }
    // Projects rendered before 0.18.1 have their video at `<key>/render.mp4`.
    // Reading it by its old name keeps their saved paths valid; a fresh
    // render always writes the unique name above.
    if kind == OutputKind::Video {
        let legacy = folder.join("render.mp4");
        if filled(&legacy) {
            return Some(legacy);
        }
    }
    None
}

/// The lock guarding one cache key.
///
/// Two requests for the same scene used to run the script twice and race on
/// the final rename, so the second caller could rename a file the first had
/// already moved (audit 2026-12-23, batch 2).
fn key_lock(key: &str) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = OnceLock::new();
    let locks = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = locks.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if guard.len() > 64 {
        // Only the keys being rendered right now are still referenced.
        guard.retain(|_, lock| Arc::strong_count(lock) > 1);
    }
    guard
        .entry(key.to_owned())
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

/// [`render_cached`] while forwarding render progress lines.
pub fn render_cached_with(
    runtime: &Runtime,
    project_root: &Path,
    script: &Path,
    args: &[String],
    kind: OutputKind,
    frame: Option<u32>,
    on_progress: impl FnMut(&str),
) -> Result<PathBuf, String> {
    render_cached_cancellable(
        runtime, project_root, script, args, kind, frame, on_progress, &|| false,
    )
}

/// [`render_cached_with`] that stops the render as soon as `cancelled` says so.
pub fn render_cached_cancellable(
    runtime: &Runtime,
    project_root: &Path,
    script: &Path,
    args: &[String],
    kind: OutputKind,
    frame: Option<u32>,
    mut on_progress: impl FnMut(&str),
    cancelled: &dyn Fn() -> bool,
) -> Result<PathBuf, String> {
    let key = cache_key(script, args, kind, frame)?;
    let folder = project_root.join("cinetic").join(&key);
    let file = folder.join(match kind {
        OutputKind::Still => format!("frame-{}.png", frame.unwrap_or(0)),
        OutputKind::Video => video_filename(&key),
    });
    if let Some(hit) = cached_file(&file, &folder, kind) {
        return Ok(hit);
    }
    // The second caller of a key waits here and then finds the first
    // render's file instead of rendering the same scene again.
    let lock = key_lock(&key);
    let _guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(hit) = cached_file(&file, &folder, kind) {
        return Ok(hit);
    }
    fs::create_dir_all(&folder)
        .map_err(|e| format!("创建 Cinetic 缓存目录 {} 失败：{e}", folder.display()))?;
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let extension = match kind {
        OutputKind::Still => "png",
        OutputKind::Video => "mp4",
    };
    let part = folder.join(format!("part-{}-{nonce}.{extension}", std::process::id()));
    if let Err(error) = run_script_cancellable(
        runtime,
        script,
        args,
        kind,
        frame,
        &part,
        &mut on_progress,
        cancelled,
    ) {
        let _ = fs::remove_file(&part);
        return Err(error);
    }
    if file.exists() {
        let _ = fs::remove_file(&file);
    }
    if let Err(error) = fs::rename(&part, &file) {
        let _ = fs::remove_file(&part);
        return Err(format!("保存 Cinetic 渲染结果失败：{error}"));
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = env::temp_dir().join(format!(
            "concat-cinetic-test-{}-{name}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("scratch");
        dir
    }

    #[test]
    fn parses_quoted_arguments() {
        assert_eq!(parse_args("  --ink   Cobalt "), ["--ink", "Cobalt"]);
        assert_eq!(parse_args("--title \"hello world\" --x 'a b'"), ["--title", "hello world", "--x", "a b"]);
        assert!(parse_args("   ").is_empty());
    }

    #[test]
    fn format_args_round_trips_spaces_and_quotes() {
        let args = vec![
            "--ink".to_owned(),
            "Coral".to_owned(),
            "--output".to_owned(),
            r"D:\My Folder\clip.mp4".to_owned(),
            "--title".to_owned(),
            "say \"hi\"".to_owned(),
        ];
        let line = format_args(&args);
        assert!(line.contains("\"D:\\My Folder\\clip.mp4\""));
        assert_eq!(parse_args(&line), args);
    }

    #[test]
    fn manifest_resolves_relative_script() {
        let dir = scratch("manifest");
        fs::write(dir.join("scene.py"), "print('x')").expect("script");
        fs::write(
            dir.join("cinetic.json"),
            r#"{"name":"测试场景","script":"scene.py","args":["--ink","Coral"],"preview_frame":42}"#,
        )
        .expect("manifest");
        let scene = scene_from_manifest(&dir).expect("scene");
        assert_eq!(scene.name, "测试场景");
        assert_eq!(scene.args, ["--ink", "Coral"]);
        assert_eq!(scene.preview_frame, 42);
        assert!(scene.script.ends_with("scene.py"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn built_in_jump_scene_is_discovered() {
        let dir = scratch("scan");
        let examples = dir.join("examples").join("jump");
        fs::create_dir_all(&examples).expect("examples");
        fs::write(examples.join("ink.py"), "print('x')").expect("script");
        let runtime = Runtime {
            root: dir.clone(),
            python: PathBuf::from("python.exe"),
            ffmpeg_dir: None,
        };
        let scenes = scenes(&runtime);
        assert_eq!(scenes.len(), 1);
        assert_eq!(scenes[0].id, "jump.ink");
        assert_eq!(scenes[0].preview_frame, 270);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn cache_key_tracks_arguments_and_frame() {
        let dir = scratch("key");
        let script = dir.join("scene.py");
        fs::write(&script, "print('x')").expect("script");
        let video_a = cache_key(&script, &["--ink".to_owned(), "Cobalt".to_owned()], OutputKind::Video, None).unwrap();
        let video_b = cache_key(&script, &["--ink".to_owned(), "Coral".to_owned()], OutputKind::Video, None).unwrap();
        let still_a = cache_key(&script, &["--ink".to_owned(), "Cobalt".to_owned()], OutputKind::Still, Some(270)).unwrap();
        let still_b = cache_key(&script, &["--ink".to_owned(), "Cobalt".to_owned()], OutputKind::Still, Some(271)).unwrap();
        assert_ne!(video_a, video_b);
        assert_ne!(video_a, still_a);
        assert_ne!(still_a, still_b);
        let file_a = video_filename(&video_a);
        let file_b = video_filename(&video_b);
        assert_ne!(file_a, file_b, "two animations must not share a basename");
        assert_ne!(file_a, "render.mp4");
        assert!(file_a.ends_with(".mp4"));
        assert_eq!(
            still_a,
            cache_key(&script, &["--ink".to_owned(), "Cobalt".to_owned()], OutputKind::Still, Some(270)).unwrap()
        );
        let _ = fs::remove_dir_all(dir);
    }
}