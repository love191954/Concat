// SPDX-License-Identifier: AGPL-3.0-or-later
//! Code-driven motion scenes rendered by Cinetic Studio.
//!
//! Cinetic is an external Python/Skia renderer: a scene is a Python script
//! that writes either one PNG frame (`--frame N`) or a whole MP4 to
//! `--output`. This module only locates the runtime, discovers scene
//! manifests, runs the script as a child process and caches the result under
//! the open project. It does not interpret the motion itself - the same
//! doctrine as `templates` and `packs`.

use concat_core::Blend;
use serde::{Deserialize, Serialize};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    env, fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex, OnceLock, mpsc},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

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
            root_candidates()
                .into_iter()
                .find(|path| path.is_dir())
                .ok_or_else(|| {
                    "未找到 Cinetic：请把仓库放到程序目录旁的 cinetic，或设置 CONCAT_CINETIC_ROOT"
                        .to_owned()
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
            python_candidates(&root)
                .into_iter()
                .find(|path| path.is_file())
                .ok_or_else(|| {
                    format!(
                        "Cinetic 虚拟环境不存在：{} 及其上级目录下没有 .venv/Scripts/python.exe",
                        root.display()
                    )
                })?
        };
        let ffmpeg_dir = env::var_os("CONCAT_CINETIC_FFMPEG")
            .map(PathBuf::from)
            .and_then(ffmpeg_dir_from)
            .or_else(|| ffmpeg_candidates().into_iter().find_map(ffmpeg_dir_from));
        Ok(Self {
            root,
            python,
            ffmpeg_dir,
        })
    }

    /// Whether `path` lies inside the Cinetic checkout.
    ///
    /// A script that arrives in a request - the Copilot's or the API's -
    /// must stay inside it: those run whatever Python they are handed, and
    /// a path from a request is not the person picking a file (audit
    /// 2026-12-23, finding 4). The panel's own file dialog may still point
    /// anywhere, since the person chose it.
    pub fn contains(&self, path: &Path) -> bool {
        match (path.canonicalize(), self.root.canonicalize()) {
            (Ok(path), Ok(root)) => path.starts_with(root),
            _ => false,
        }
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

/// A program's file name on this platform.
fn exe_name(stem: &str) -> String {
    if cfg!(windows) {
        format!("{stem}.exe")
    } else {
        stem.to_owned()
    }
}

/// Python interpreters to try for a Cinetic checkout. Cinetic v3 is often
/// installed as the `skills/cinetic-studio` folder of a film project, so the
/// virtualenv can live in the skill folder or in a parent project folder.
fn python_candidates(root: &Path) -> Vec<PathBuf> {
    let mut bases = vec![root.to_path_buf()];
    bases.push(root.join("skills").join("cinetic-studio"));
    if let Some(parent) = root.parent() {
        bases.push(parent.to_path_buf());
        if let Some(grandparent) = parent.parent() {
            bases.push(grandparent.to_path_buf());
        }
    }
    let mut candidates = Vec::new();
    for base in bases {
        candidates.push(base.join(".venv").join("Scripts").join("python.exe"));
        candidates.push(base.join(".venv").join("bin").join("python"));
        candidates.push(base.join("venv").join("Scripts").join("python.exe"));
        candidates.push(base.join("venv").join("bin").join("python"));
    }
    candidates
}

/// Where a Cinetic checkout may be, in the order they are tried: beside the
/// program - so a fresh install finds the copy that came with it - and then
/// the drive layouts this integration was developed against.
fn root_candidates() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(dir) = program_dir() {
        roots.push(dir.join("cinetic"));
        roots.push(dir.join("motion").join("cinetic"));
        if let Some(up) = dir.parent() {
            roots.push(up.join("cinetic"));
        }
    }
    roots.push(PathBuf::from(r"D:\Cinetic"));
    roots.push(PathBuf::from(r"C:\Cinetic"));
    roots
}

/// FFmpeg builds a Cinetic render may use, best first: the one beside the
/// program, the one this integration was developed against, and whatever
/// `PATH` holds. Cinetic shells out to FFmpeg for its encode, so the folder
/// of the first one found is what its `PATH` starts with.
fn ffmpeg_candidates() -> Vec<PathBuf> {
    let name = exe_name("ffmpeg");
    let mut found = Vec::new();
    if let Some(dir) = program_dir() {
        found.push(dir.join("motion").join(&name));
        found.push(dir.join(&name));
    }
    found.push(PathBuf::from(r"D:\ffmpeg\bin").join(&name));
    if let Some(paths) = env::var_os("PATH") {
        found.extend(env::split_paths(&paths).map(|dir| dir.join(&name)));
    }
    found
}

/// The folder the running program sits in.
fn program_dir() -> Option<PathBuf> {
    env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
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
///
/// The script a manifest names must be a relative path inside the scene's
/// own folder: an absolute path or one that climbs out with `..` would let
/// a manifest run any Python on the machine (audit 2026-12-23, finding 4).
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
    if raw_script.is_absolute() {
        return Err(format!(
            "{} 的 script 必须是场景目录内的相对路径",
            manifest_path.display()
        ));
    }
    let script = folder.join(raw_script);
    let script = script.canonicalize().map_err(|e| {
        format!(
            "{} 指向的脚本不存在：{}（{e}）",
            manifest_path.display(),
            script.display()
        )
    })?;
    let inside = folder
        .canonicalize()
        .is_ok_and(|folder| script.starts_with(folder));
    if !inside {
        return Err(format!(
            "{} 的 script 必须位于场景目录内：{}",
            manifest_path.display(),
            script.display()
        ));
    }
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
    let mut roots = vec![runtime.root.clone()];
    // If CONCAT_CINETIC_ROOT points at the v3 skill folder itself
    // (`.../skills/cinetic-studio`), its examples live beside `skills/`.
    if runtime.root.file_name().and_then(|name| name.to_str()) == Some("cinetic-studio")
        && let Some(repo) = runtime.root.parent().and_then(Path::parent)
    {
        roots.push(repo.to_path_buf());
    }
    for root in &roots {
        for group in ["examples", "scenes"] {
            let Ok(entries) = fs::read_dir(root.join(group)) else {
                continue;
            };
            for entry in entries.flatten() {
                let folder = entry.path();
                if !folder.is_dir() || !folder.join("cinetic.json").is_file() {
                    continue;
                }
                match scene_from_manifest(&folder) {
                    Ok(scene) => {
                        if !found
                            .iter()
                            .any(|existing: &Scene| existing.script == scene.script)
                        {
                            found.push(scene);
                        }
                    }
                    Err(error) => log::warn!("cinetic: {error}"),
                }
            }
        }
    }
    let jump = roots
        .iter()
        .map(|root| root.join("examples").join("jump").join("ink.py"))
        .find(|path| path.is_file());
    if let Some(jump) = jump
        && let Ok(script) = jump.canonicalize()
        && !found.iter().any(|scene| scene.script == script)
    {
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
    run_script_cancellable(
        runtime,
        script,
        args,
        kind,
        frame,
        output,
        on_progress,
        &|| false,
    )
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
    let script = script
        .canonicalize()
        .map_err(|e| format!("找不到 Cinetic 脚本 {}：{e}", script.display()))?;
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
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("启动 Cinetic 渲染失败（{}）：{e}", runtime.python.display()))?;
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
            if stderr.trim().is_empty() {
                &stdout
            } else {
                &stderr
            }
        );
        let detail = tail(&stderr, 12).or_else(|| tail(&stdout, 12));
        return Err(match detail {
            Some(detail) => format!("Cinetic 渲染失败：{detail}"),
            None => format!("Cinetic 渲染失败（退出码 {}）", status.code().unwrap_or(-1)),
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
    let filled =
        |path: &Path| path.is_file() && fs::metadata(path).map(|m| m.len() > 0).unwrap_or(false);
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
    let mut guard = locks
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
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
        runtime,
        project_root,
        script,
        args,
        kind,
        frame,
        on_progress,
        &|| false,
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

// ---------------------------------------------------------------------------
// The one way a Cinetic render is asked for and run.
//
// The panel, the Copilot and the API each used to carry their own copy of
// "detect → resolve a scene, its arguments and its name → render → probe →
// map a blend → import", and the blend mapping had already begun to drift
// apart between them (audit 2026-12-23, batch 3). What a request resolves
// to, and what running it produces, is here; placing the finished clip is
// each surface's own, since each edits its own document.
// ---------------------------------------------------------------------------

/// The blend a Cinetic overlay is placed with when a caller names none:
/// Screen, so a dark-background motion graphic shows the footage beneath it
/// instead of replacing it.
pub const DEFAULT_BLEND: Blend = Blend::Screen;

/// The blend a caller names - in English or Chinese, whatever the case - or
/// `None` for a name no mode has. Every surface parses names this way, so
/// the Copilot's lenient default and the API's strict error cannot drift.
pub fn blend_from_name(name: &str) -> Option<Blend> {
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    let lower = name.to_ascii_lowercase();
    if let Some(mode) = Blend::ALL.into_iter().find(|mode| mode.name() == lower) {
        return Some(mode);
    }
    match name {
        "正常" => Some(Blend::Normal),
        "正片叠底" => Some(Blend::Multiply),
        "滤色" => Some(Blend::Screen),
        "相加" => Some(Blend::Add),
        "变亮" => Some(Blend::Lighten),
        "变暗" => Some(Blend::Darken),
        _ => None,
    }
}

/// The blend a panel's menu index names; Normal for an index off the list.
pub fn blend_from_index(index: i32) -> Blend {
    usize::try_from(index)
        .ok()
        .and_then(|index| Blend::ALL.get(index).copied())
        .unwrap_or_default()
}

/// The menu index of a blend.
pub fn blend_index(mode: Blend) -> i32 {
    Blend::ALL
        .iter()
        .position(|other| *other == mode)
        .unwrap_or(0) as i32
}

/// A clip's name from a script's file name: `jump/ink.py` is `ink`.
pub fn stem(file: &str) -> String {
    // Scene requests and saved projects can carry paths from another OS.
    let portable = file.replace('\\', "/");
    Path::new(&portable)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| !stem.trim().is_empty())
        .unwrap_or("Cinetic")
        .to_owned()
}

/// One request for a Cinetic render, however it arrived.
#[derive(Clone, Debug)]
pub struct Job {
    /// A scene from the library, by id.
    pub scene_id: Option<String>,
    /// A script to run; the scene's own when `None`.
    pub script: Option<PathBuf>,
    /// Arguments for the script; the scene's own when `None`.
    pub args: Option<Vec<String>>,
    /// The name the finished clip is given; the script's stem when `None`.
    pub name: Option<String>,
    /// What to render: a whole video, or one still frame.
    pub kind: OutputKind,
    /// The frame a still is drawn at.
    pub frame: Option<u32>,
    /// Whether the script may lie outside the Cinetic checkout. Only the
    /// panel says yes, and only because the person picked the file; see
    /// [`Runtime::contains`].
    pub allow_outside_root: bool,
}

impl Default for Job {
    fn default() -> Self {
        Self {
            scene_id: None,
            script: None,
            args: None,
            name: None,
            kind: OutputKind::Video,
            frame: None,
            allow_outside_root: false,
        }
    }
}

/// What a job resolved to: the script to run, with what, under what name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    /// The script, as an absolute path that exists.
    pub script: PathBuf,
    /// Arguments passed before `--frame` / `--output`.
    pub args: Vec<String>,
    /// The name the finished clip is given.
    pub name: String,
    /// What to render.
    pub kind: OutputKind,
    /// The frame a still is drawn at.
    pub frame: Option<u32>,
}

/// Resolves a job against the runtime's scene library.
pub fn plan(runtime: &Runtime, job: &Job) -> Result<Plan, String> {
    let scenes = scenes(runtime);
    let scene = match job
        .scene_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        Some(id) => Some(
            scenes
                .iter()
                .find(|scene| scene.id == id)
                .cloned()
                .ok_or_else(|| format!("没有这个 Cinetic 场景：{id}（先查看场景列表）"))?,
        ),
        None => None,
    };
    let script = match (job.script.as_ref(), &scene) {
        (Some(script), _) => script.clone(),
        (None, Some(scene)) => scene.script.clone(),
        (None, None) => return Err("需要指定 Cinetic 场景或脚本".to_owned()),
    };
    let script = script
        .canonicalize()
        .map_err(|e| format!("找不到 Cinetic 脚本 {}：{e}", script.display()))?;
    if !job.allow_outside_root && !runtime.contains(&script) {
        return Err(format!(
            "脚本必须位于 Cinetic 目录内（{}）：{}",
            runtime.root.display(),
            script.display()
        ));
    }
    if job.kind == OutputKind::Still && job.frame.is_none() {
        return Err("渲染 Cinetic 单帧需要指定帧号".to_owned());
    }
    let args = job
        .args
        .clone()
        .or_else(|| scene.as_ref().map(|scene| scene.args.clone()))
        .unwrap_or_default();
    let name = job
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| stem(&script.to_string_lossy()));
    Ok(Plan {
        script,
        args,
        name,
        kind: job.kind,
        frame: job.frame,
    })
}

/// Runs a plan into the project's cache and hands back the file it wrote.
pub fn render_plan(
    runtime: &Runtime,
    project_root: &Path,
    plan: &Plan,
    on_progress: impl FnMut(&str),
    cancelled: &dyn Fn() -> bool,
) -> Result<PathBuf, String> {
    render_cached_cancellable(
        runtime,
        project_root,
        &plan.script,
        &plan.args,
        plan.kind,
        plan.frame,
        on_progress,
        cancelled,
    )
}

/// A finished video render: the file, and what the media probe says of it.
pub struct Rendered {
    /// The file in the project's cache.
    pub path: PathBuf,
    /// What the probe says of it - what every caller that places the clip
    /// needs to add it to a project.
    pub summary: crate::media::MediaSummary,
}

/// [`render_plan`] for a whole video, and what the probe says of the file.
pub fn render_plan_clip(
    runtime: &Runtime,
    project_root: &Path,
    plan: &Plan,
    on_progress: impl FnMut(&str),
    cancelled: &dyn Fn() -> bool,
) -> Result<Rendered, String> {
    let path = render_plan(runtime, project_root, plan, on_progress, cancelled)?;
    let summary = crate::media::probe(&path.to_string_lossy())
        .map_err(|error| format!("Cinetic 成片已生成，但媒体探测失败：{error}"))?;
    Ok(Rendered { path, summary })
}

/// Locate a Cinetic v3 Studio script (`skills/cinetic-studio/scripts/*.py`),
/// or the flatter `scripts/*.py` layout used by older checkouts.
pub fn studio_script(runtime: &Runtime, name: &str) -> Option<PathBuf> {
    [
        runtime
            .root
            .join("skills")
            .join("cinetic-studio")
            .join("scripts")
            .join(name),
        runtime.root.join("scripts").join(name),
    ]
    .into_iter()
    .find(|path| path.is_file())
    .and_then(|path| path.canonicalize().ok())
}

/// Whether this Cinetic checkout provides the v3 review tools.
pub fn has_review_tools(runtime: &Runtime) -> bool {
    studio_script(runtime, "tempo.py").is_some() && studio_script(runtime, "review.py").is_some()
}

/// A low-activity, review, or strongest-change span reported by Cinetic.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct PaceSpan {
    /// `quiet`, `inspect`, `strongest`, or `low_motion`.
    pub kind: String,
    /// Start in timeline seconds.
    pub start: f64,
    /// End in timeline seconds.
    pub end: f64,
    /// Mean changed-picture area when the tool reports it.
    #[serde(default)]
    pub mean_area: Option<f64>,
}

/// Outcome of `tempo.py`: where pictures barely move, so a second pass can
/// decide whether to cut, tighten, or add a visual accent.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct PaceReport {
    /// Source file path.
    pub source: String,
    /// Duration in seconds.
    pub seconds: f64,
    /// Quiet intervals.
    pub quiet_runs: Vec<PaceSpan>,
    /// Intervals to inspect.
    pub inspect: Vec<PaceSpan>,
    /// Highest ranked interval.
    pub strongest: Option<PaceSpan>,
    /// JSON report path.
    pub json_path: String,
    /// Readable summary.
    pub summary: String,
}

/// Audio figures read from `review.py`'s report.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ReviewAudioInfo {
    #[serde(default)]
    /// Audio codec.
    pub codec: String,
    #[serde(default)]
    /// Number of channels.
    pub channels: u32,
    #[serde(default)]
    /// Integrated loudness in LUFS.
    pub integrated_lufs: Option<f64>,
    #[serde(default)]
    /// True peak in dBTP.
    pub true_peak_dbtp: Option<f64>,
}

/// Outcome of `review.py`: export health checks and low-motion spans measured
/// from the delivered file itself.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ReviewReport {
    /// Source file path.
    pub source: String,
    /// Report directory.
    pub report_dir: String,
    /// Error count.
    pub error_count: usize,
    /// Reported errors.
    pub errors: Vec<String>,
    /// Low-motion intervals.
    pub low_motion_runs: Vec<PaceSpan>,
    /// Repeated frame count.
    pub doubled_frames: usize,
    /// Timestamp irregularity count.
    pub irregular_timestamps: usize,
    /// Frames per second.
    pub fps: f64,
    /// Duration in seconds.
    pub seconds: f64,
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Optional audio measurements.
    pub audio: Option<ReviewAudioInfo>,
    /// Readable summary.
    pub summary: String,
}

/// Both Cinetic v3 reviews for one movie.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ReviewBundle {
    /// Pacing analysis.
    pub pace: PaceReport,
    /// Technical review.
    pub review: ReviewReport,
}

/// One entry in a Cinetic v3 `edit.json` edit map.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct PlanEvent {
    /// Zero-based frame where the change lands.
    pub frame: u32,
    /// `action`, `effect`, `result`, `copy`, `brand`, `product` or another tag.
    pub kind: String,
    /// Short description of what changes.
    pub label: String,
    /// Word or phrase on screen, when the event carries one.
    #[serde(default)]
    pub line: Option<String>,
}

/// Outcome of rehearsing a Cinetic v3 `edit.json` with `review.py --plan`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct PlanReport {
    /// Plan source.
    pub source: String,
    /// Plan name.
    pub name: String,
    /// Frames per second.
    pub fps: f64,
    /// Duration in seconds.
    pub seconds: f64,
    /// Planned events.
    pub events: Vec<PlanEvent>,
    /// Event counts by kind.
    pub kinds: BTreeMap<String, usize>,
    /// HTML report path.
    pub html: String,
    /// Output directory.
    pub dir: String,
    /// Readable summary.
    pub summary: String,
}

fn hash_text(input: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in input.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Cache folder for the review of `media` with `script`. It folds the file
/// length and modification time together with the script's, so a changed
/// export or an updated Cinetic script gets a fresh folder.
fn review_cache_dir(project_root: &Path, media: &Path, script: &Path) -> Result<PathBuf, String> {
    let media_meta =
        fs::metadata(media).map_err(|e| format!("找不到审片文件 {}：{e}", media.display()))?;
    if !media_meta.is_file() {
        return Err(format!("审片路径不是文件：{}", media.display()));
    }
    let stamp = |meta: &fs::Metadata| {
        meta.modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_nanos())
            .unwrap_or(0)
    };
    let script_meta = fs::metadata(script).ok();
    let key = format!(
        "{}|{}|{}|{}|{}",
        media
            .canonicalize()
            .unwrap_or_else(|_| media.to_path_buf())
            .display(),
        media_meta.len(),
        stamp(&media_meta),
        script.display(),
        script_meta.as_ref().map(stamp).unwrap_or(0)
    );
    Ok(project_root
        .join("cinetic-review")
        .join(format!("{:016x}", hash_text(&key))))
}

fn run_python_tool(
    runtime: &Runtime,
    script: &Path,
    args: &[String],
) -> Result<(Option<i32>, String, String), String> {
    let mut cmd = Command::new(&runtime.python);
    cmd.arg(script).args(args);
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
        .env("PYTHONIOENCODING", "utf-8");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().map_err(|e| {
        format!(
            "启动 Cinetic 审片工具失败（{}）：{e}",
            runtime.python.display()
        )
    })?;
    Ok((
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    ))
}

fn parse_spans(value: &serde_json::Value, kind: &str) -> Vec<PaceSpan> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|span| {
            let start = span.get("start")?.as_f64()?;
            let end = span.get("end")?.as_f64()?;
            Some(PaceSpan {
                kind: kind.to_owned(),
                start,
                end,
                mean_area: span.get("mean_area").and_then(serde_json::Value::as_f64),
            })
        })
        .collect()
}

fn parse_pace_json(text: &str, json_path: &Path, media: &Path) -> Result<PaceReport, String> {
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|e| format!("解析 Cinetic tempo 报告失败：{e}"))?;
    let entry = match &value {
        serde_json::Value::Array(rows) => rows
            .first()
            .ok_or_else(|| "Cinetic tempo 报告为空".to_owned())?,
        serde_json::Value::Object(_) => &value,
        _ => return Err("Cinetic tempo 报告格式不正确".to_owned()),
    };
    let seconds = entry
        .get("seconds")
        .and_then(serde_json::Value::as_f64)
        .unwrap_or(0.0);
    let quiet_runs = parse_spans(
        entry.get("quiet_runs").unwrap_or(&serde_json::Value::Null),
        "quiet",
    );
    let inspect = parse_spans(
        entry.get("inspect").unwrap_or(&serde_json::Value::Null),
        "inspect",
    );
    let strongest = parse_spans(
        &serde_json::Value::Array(
            entry
                .get("strongest")
                .cloned()
                .into_iter()
                .collect::<Vec<_>>(),
        ),
        "strongest",
    )
    .into_iter()
    .next();
    let mut summary = format!("节奏检查：{seconds:.1}s");
    if quiet_runs.is_empty() {
        summary.push_str("，未发现明显低活动段");
    } else {
        let total: f64 = quiet_runs
            .iter()
            .map(|span| (span.end - span.start).max(0.0))
            .sum();
        let windows = quiet_runs
            .iter()
            .take(3)
            .map(|span| format!("{:.1}–{:.1}s", span.start, span.end))
            .collect::<Vec<_>>()
            .join("、");
        summary.push_str(&format!(
            "，低活动 {} 段共 {:.1}s：{windows}",
            quiet_runs.len(),
            total
        ));
    }
    if let Some(span) = &strongest {
        summary.push_str(&format!("；最活跃 {:.1}–{:.1}s", span.start, span.end));
    }
    Ok(PaceReport {
        source: media.to_string_lossy().into_owned(),
        seconds,
        quiet_runs,
        inspect,
        strongest,
        json_path: json_path.to_string_lossy().into_owned(),
        summary,
    })
}

fn parse_review_json(text: &str, report_dir: &Path, media: &Path) -> Result<ReviewReport, String> {
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|e| format!("解析 Cinetic review 报告失败：{e}"))?;
    let errors: Vec<String> = value
        .get("errors")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| item.as_str().map(str::to_owned))
        .collect();
    let fps = value
        .get("fps")
        .and_then(serde_json::Value::as_f64)
        .unwrap_or(0.0);
    let seconds = value
        .get("seconds")
        .and_then(serde_json::Value::as_f64)
        .unwrap_or(0.0);
    let dimensions = value
        .get("dimensions")
        .and_then(serde_json::Value::as_array);
    let width = dimensions
        .and_then(|rows| rows.first())
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0) as u32;
    let height = dimensions
        .and_then(|rows| rows.get(1))
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0) as u32;
    let inspect = value.get("inspect");
    let low_motion_runs = inspect
        .and_then(|value| value.get("low_motion_runs"))
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|pair| {
            let start = pair.as_array()?.first()?.as_f64()?;
            let end = pair.as_array()?.get(1)?.as_f64()?;
            (fps > 0.0).then(|| PaceSpan {
                kind: "low_motion".to_owned(),
                start: start / fps,
                end: (end + 1.0) / fps,
                mean_area: None,
            })
        })
        .collect::<Vec<_>>();
    let doubled_frames = inspect
        .and_then(|value| value.get("possible_doubled_frames"))
        .and_then(serde_json::Value::as_array)
        .map_or(0, Vec::len);
    let irregular_timestamps = inspect
        .and_then(|value| value.get("irregular_timestamps"))
        .and_then(serde_json::Value::as_array)
        .map_or(0, Vec::len);
    let audio = value
        .get("audio")
        .and_then(serde_json::Value::as_object)
        .map(|audio| ReviewAudioInfo {
            codec: audio
                .get("codec")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            channels: audio
                .get("channels")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0) as u32,
            integrated_lufs: audio
                .get("integrated_lufs")
                .and_then(serde_json::Value::as_f64),
            true_peak_dbtp: audio
                .get("true_peak_dbtp")
                .and_then(serde_json::Value::as_f64),
        });
    let mut summary = if errors.is_empty() {
        "成片体检：未发现明确问题".to_owned()
    } else {
        format!("成片体检：{} 项问题", errors.len())
    };
    if !errors.is_empty() {
        summary.push_str(&format!(
            "（{}）",
            errors
                .iter()
                .take(3)
                .cloned()
                .collect::<Vec<_>>()
                .join("；")
        ));
    }
    summary.push_str(&format!("；{fps:.2}fps / {seconds:.1}s / {width}x{height}"));
    if !low_motion_runs.is_empty() {
        summary.push_str(&format!("；低活动 {} 段", low_motion_runs.len()));
    }
    if let Some(audio) = &audio
        && let (Some(lufs), Some(peak)) = (audio.integrated_lufs, audio.true_peak_dbtp)
    {
        summary.push_str(&format!("；音频 {lufs:.1} LUFS / {peak:.1} dBTP"));
    }
    Ok(ReviewReport {
        source: media.to_string_lossy().into_owned(),
        report_dir: report_dir.to_string_lossy().into_owned(),
        error_count: errors.len(),
        errors,
        low_motion_runs,
        doubled_frames,
        irregular_timestamps,
        fps,
        seconds,
        width,
        height,
        audio,
        summary,
    })
}

/// Run Cinetic v3's `tempo.py` on `media`, caching the JSON and parsed report
/// under `<project>/cinetic-review/<key>/pace.json`.
pub fn tempo_review(
    runtime: &Runtime,
    project_root: &Path,
    media: &Path,
    tail: Option<f64>,
) -> Result<PaceReport, String> {
    let script = studio_script(runtime, "tempo.py").ok_or_else(|| {
        "未找到 Cinetic v3 的 tempo.py：请把 Cinetic v3 放到程序旁的 cinetic 目录，或设置 CONCAT_CINETIC_ROOT".to_owned()
    })?;
    let dir = review_cache_dir(project_root, media, &script)?;
    let json_path = dir.join("pace.json");
    if let Ok(text) = fs::read_to_string(&json_path)
        && let Ok(report) = parse_pace_json(&text, &json_path, media)
    {
        return Ok(report);
    }
    fs::create_dir_all(&dir).map_err(|e| format!("创建审片目录失败：{e}"))?;
    let _ = fs::remove_file(&json_path);
    let mut args = vec![
        media
            .canonicalize()
            .unwrap_or_else(|_| media.to_path_buf())
            .to_string_lossy()
            .into_owned(),
        "--out".to_owned(),
        json_path.to_string_lossy().into_owned(),
    ];
    if let Some(tail) = tail {
        args.push("--tail".to_owned());
        args.push(tail.to_string());
    }
    let (code, stdout, stderr) = run_python_tool(runtime, &script, &args)?;
    if code != Some(0) {
        let detail = tail_text(&stderr).or_else(|| tail_text(&stdout));
        return Err(format!(
            "Cinetic tempo 检查失败{}",
            detail.map(|line| format!("：{line}")).unwrap_or_default()
        ));
    }
    let text = fs::read_to_string(&json_path).map_err(|e| {
        format!(
            "Cinetic tempo 已运行，但未找到报告 {}：{e}",
            json_path.display()
        )
    })?;
    parse_pace_json(&text, &json_path, media)
}

/// Run Cinetic v3's `review.py` on an exported movie.
pub fn review_movie(
    runtime: &Runtime,
    project_root: &Path,
    media: &Path,
    fps: Option<f64>,
    size: Option<(u32, u32)>,
) -> Result<ReviewReport, String> {
    let script = studio_script(runtime, "review.py").ok_or_else(|| {
        "未找到 Cinetic v3 的 review.py：请把 Cinetic v3 放到程序旁的 cinetic 目录，或设置 CONCAT_CINETIC_ROOT".to_owned()
    })?;
    let dir = review_cache_dir(project_root, media, &script)?;
    let out_dir = dir.join("review");
    let report_path = out_dir.join("report.json");
    if let Ok(text) = fs::read_to_string(&report_path)
        && let Ok(report) = parse_review_json(&text, &out_dir, media)
    {
        return Ok(report);
    }
    fs::create_dir_all(&out_dir).map_err(|e| format!("创建审片输出目录失败：{e}"))?;
    let mut args = vec![
        media
            .canonicalize()
            .unwrap_or_else(|_| media.to_path_buf())
            .to_string_lossy()
            .into_owned(),
        "--out".to_owned(),
        out_dir.to_string_lossy().into_owned(),
    ];
    if let Some(fps) = fps
        && fps.is_finite()
        && fps > 0.0
    {
        args.push("--fps".to_owned());
        args.push(format!("{fps}"));
    }
    if let Some((width, height)) = size
        && width > 0
        && height > 0
    {
        args.push("--size".to_owned());
        args.push(format!("{width}x{height}"));
    }
    let (code, stdout, stderr) = run_python_tool(runtime, &script, &args)?;
    let text = match fs::read_to_string(&report_path) {
        Ok(text) => text,
        Err(error) => {
            let detail = tail_text(&stderr).or_else(|| tail_text(&stdout));
            return Err(format!(
                "Cinetic 成片体检失败（退出码 {}）{}：{error}",
                code.unwrap_or(-1),
                detail.map(|line| format!("：{line}")).unwrap_or_default()
            ));
        }
    };
    // review.py exits 1 when it found issues; the report is still the answer.
    parse_review_json(&text, &out_dir, media)
}

/// Run both Cinetic v3 reviews for one movie.
pub fn review_bundle(
    runtime: &Runtime,
    project_root: &Path,
    media: &Path,
    fps: Option<f64>,
    size: Option<(u32, u32)>,
) -> Result<ReviewBundle, String> {
    Ok(ReviewBundle {
        pace: tempo_review(runtime, project_root, media, None)?,
        review: review_movie(runtime, project_root, media, fps, size)?,
    })
}

/// Parse a Cinetic v3 `edit.json` edit map into ordered beat events.
pub fn parse_edit_map(text: &str) -> Result<Vec<PlanEvent>, String> {
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|e| format!("解析 Cinetic edit.json 失败：{e}"))?;
    let rows = value
        .as_array()
        .ok_or_else(|| "Cinetic edit.json 必须是事件数组".to_owned())?;
    let mut events = Vec::new();
    for row in rows {
        let Some(object) = row.as_object() else {
            continue;
        };
        let frame = object
            .get("frame")
            .and_then(serde_json::Value::as_f64)
            .filter(|value| *value >= 0.0)
            .map(|value| value.round() as u32);
        let Some(frame) = frame else { continue };
        let kind = object
            .get("kind")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("event")
            .trim()
            .to_owned();
        let label = object
            .get("label")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned();
        let line = object
            .get("line")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned);
        events.push(PlanEvent {
            frame,
            kind,
            label,
            line,
        });
    }
    events.sort_by_key(|event| event.frame);
    Ok(events)
}

/// Rehearse a Cinetic v3 `edit.json` with `review.py --plan`, caching the
/// generated HTML timing page under `<project>/cinetic-plan/<key>/`.
pub fn rehearse_plan(
    runtime: &Runtime,
    project_root: &Path,
    plan: &Path,
    name: Option<&str>,
    fps: f64,
    seconds: f64,
) -> Result<PlanReport, String> {
    if !fps.is_finite() || fps <= 0.0 || !seconds.is_finite() || seconds <= 0.0 {
        return Err("节奏板彩排需要正数的 fps 与 seconds".to_owned());
    }
    let plan = plan
        .canonicalize()
        .map_err(|e| format!("找不到 Cinetic edit.json {}：{e}", plan.display()))?;
    if !plan.is_file() {
        return Err(format!("节奏板不是文件：{}", plan.display()));
    }
    if plan
        .extension()
        .and_then(|ext| ext.to_str())
        .is_none_or(|ext| !ext.eq_ignore_ascii_case("json"))
    {
        return Err(format!("节奏板必须是 edit.json：{}", plan.display()));
    }
    let text =
        fs::read_to_string(&plan).map_err(|e| format!("读取 {} 失败：{e}", plan.display()))?;
    let events = parse_edit_map(&text)?;
    let script = studio_script(runtime, "review.py").ok_or_else(|| {
        "未找到 Cinetic v3 的 review.py：请把 Cinetic v3 放到程序旁的 cinetic 目录，或设置 CONCAT_CINETIC_ROOT".to_owned()
    })?;
    let name = name
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            plan.parent()
                .and_then(Path::file_name)
                .and_then(|stem| stem.to_str())
                .filter(|stem| !stem.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "Cinetic".to_owned());
    let meta = fs::metadata(&plan).map_err(|e| format!("读取 {} 失败：{e}", plan.display()))?;
    let script_meta = fs::metadata(&script).ok();
    let stamp = |meta: &fs::Metadata| {
        meta.modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_nanos())
            .unwrap_or(0)
    };
    let key = format!(
        "{}|{}|{}|{}|{}|{name}|{fps}|{seconds}",
        plan.display(),
        meta.len(),
        stamp(&meta),
        script.display(),
        script_meta.as_ref().map(stamp).unwrap_or(0)
    );
    let dir = project_root
        .join("cinetic-plan")
        .join(format!("{:016x}", hash_text(&key)));
    let html = dir.join("index.html");
    if !html.is_file() {
        fs::create_dir_all(&dir).map_err(|e| format!("创建节奏板输出目录失败：{e}"))?;
        let args = vec![
            "--plan".to_owned(),
            plan.display().to_string(),
            "--name".to_owned(),
            name.clone(),
            "--fps".to_owned(),
            format!("{fps}"),
            "--seconds".to_owned(),
            format!("{seconds}"),
            "--html".to_owned(),
            "--out".to_owned(),
            dir.display().to_string(),
        ];
        let (code, stdout, stderr) = run_python_tool(runtime, &script, &args)?;
        if code != Some(0) {
            let detail = tail_text(&stderr).or_else(|| tail_text(&stdout));
            return Err(match detail {
                Some(detail) => format!("Cinetic 节奏板彩排失败：{detail}"),
                None => format!("Cinetic 节奏板彩排失败（退出码 {}）", code.unwrap_or(-1)),
            });
        }
        if !html.is_file() {
            return Err(format!(
                "Cinetic review.py 已结束，但没有生成彩排页：{}",
                html.display()
            ));
        }
    }
    let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
    for event in &events {
        *kinds.entry(event.kind.clone()).or_default() += 1;
    }
    let kind_text = kinds
        .iter()
        .map(|(kind, count)| format!("{kind}×{count}"))
        .collect::<Vec<_>>()
        .join("、");
    let summary = format!(
        "节奏板：{name}，{} 个事件{}；{fps:.0}fps / {seconds:.0}s；彩排页 {}",
        events.len(),
        if kind_text.is_empty() {
            String::new()
        } else {
            format!("（{kind_text}）")
        },
        html.display()
    );
    Ok(PlanReport {
        source: plan.display().to_string(),
        name,
        fps,
        seconds,
        events,
        kinds,
        html: html.display().to_string(),
        dir: dir.display().to_string(),
        summary,
    })
}

fn tail_text(text: &str) -> Option<String> {
    tail(text, 8)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            env::temp_dir().join(format!("concat-cinetic-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("scratch");
        dir
    }

    #[test]
    fn parses_quoted_arguments() {
        assert_eq!(parse_args("  --ink   Cobalt "), ["--ink", "Cobalt"]);
        assert_eq!(
            parse_args("--title \"hello world\" --x 'a b'"),
            ["--title", "hello world", "--x", "a b"]
        );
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
        let video_a = cache_key(
            &script,
            &["--ink".to_owned(), "Cobalt".to_owned()],
            OutputKind::Video,
            None,
        )
        .unwrap();
        let video_b = cache_key(
            &script,
            &["--ink".to_owned(), "Coral".to_owned()],
            OutputKind::Video,
            None,
        )
        .unwrap();
        let still_a = cache_key(
            &script,
            &["--ink".to_owned(), "Cobalt".to_owned()],
            OutputKind::Still,
            Some(270),
        )
        .unwrap();
        let still_b = cache_key(
            &script,
            &["--ink".to_owned(), "Cobalt".to_owned()],
            OutputKind::Still,
            Some(271),
        )
        .unwrap();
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
            cache_key(
                &script,
                &["--ink".to_owned(), "Cobalt".to_owned()],
                OutputKind::Still,
                Some(270)
            )
            .unwrap()
        );
        let _ = fs::remove_dir_all(dir);
    }

    /// A runtime whose checkout holds one manifest scene, and the scene's
    /// id. The Python is never run: these tests resolve, they do not render.
    fn library(name: &str) -> (PathBuf, Runtime, String) {
        let dir = scratch(name);
        let folder = dir.join("examples").join("demo");
        fs::create_dir_all(&folder).expect("scene folder");
        fs::write(folder.join("ink.py"), "print('x')").expect("script");
        fs::write(
            folder.join("cinetic.json"),
            r#"{"name":"演示","script":"ink.py","args":["--ink","Cobalt"],"preview_frame":7}"#,
        )
        .expect("manifest");
        let runtime = Runtime {
            root: dir.clone(),
            python: PathBuf::from("python.exe"),
            ffmpeg_dir: None,
        };
        (dir.clone(), runtime, "demo".to_owned())
    }

    #[test]
    fn a_job_resolves_to_a_script_its_arguments_and_a_name() {
        let (dir, runtime, id) = library("plan");
        // A scene brings its own script, arguments and name.
        let by_id = plan(
            &runtime,
            &Job {
                scene_id: Some(id.clone()),
                ..Job::default()
            },
        )
        .expect("the scene resolves");
        assert!(by_id.script.ends_with("ink.py"));
        assert_eq!(by_id.args, ["--ink", "Cobalt"]);
        assert_eq!(by_id.name, "ink");
        assert_eq!(by_id.kind, OutputKind::Video);

        // What the caller says wins over what the scene says.
        let said = plan(
            &runtime,
            &Job {
                scene_id: Some(id.clone()),
                args: Some(vec!["--ink".to_owned(), "Coral".to_owned()]),
                name: Some("  标题  ".to_owned()),
                ..Job::default()
            },
        )
        .expect("the scene resolves");
        assert_eq!(said.args, ["--ink", "Coral"]);
        assert_eq!(said.name, "标题");

        // A still needs its frame, and a script alone needs no scene.
        let still = plan(
            &runtime,
            &Job {
                script: Some(by_id.script.clone()),
                kind: OutputKind::Still,
                frame: Some(120),
                ..Job::default()
            },
        )
        .expect("a script alone resolves");
        assert_eq!(still.kind, OutputKind::Still);
        assert_eq!(still.frame, Some(120));
        assert!(
            still.args.is_empty(),
            "no scene, so no arguments of its own"
        );
        assert!(
            plan(
                &runtime,
                &Job {
                    script: Some(by_id.script.clone()),
                    kind: OutputKind::Still,
                    ..Job::default()
                },
            )
            .is_err(),
            "a still without a frame is refused"
        );
        assert!(
            plan(&runtime, &Job::default()).is_err(),
            "neither scene nor script"
        );
        assert!(
            plan(
                &runtime,
                &Job {
                    scene_id: Some("nope".to_owned()),
                    ..Job::default()
                },
            )
            .is_err(),
            "an unknown scene is refused"
        );
        assert!(
            plan(
                &runtime,
                &Job {
                    script: Some(dir.join("missing.py")),
                    ..Job::default()
                },
            )
            .is_err(),
            "a script that is not there is refused"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_script_from_a_request_must_stay_inside_the_checkout() {
        let (dir, runtime, id) = library("inside");
        let outside = scratch("outside");
        fs::write(outside.join("elsewhere.py"), "print('x')").expect("script");

        // The panel may run what the person picked, wherever it lies.
        let picked = plan(
            &runtime,
            &Job {
                script: Some(outside.join("elsewhere.py")),
                allow_outside_root: true,
                ..Job::default()
            },
        )
        .expect("the person's own file runs");
        assert!(picked.script.ends_with("elsewhere.py"));

        // A request that names it is refused.
        let error = plan(
            &runtime,
            &Job {
                script: Some(outside.join("elsewhere.py")),
                ..Job::default()
            },
        )
        .expect_err("a script outside the checkout is refused");
        assert!(error.contains("必须位于 Cinetic 目录内"), "{error}");

        // A path that climbs with `..` is judged by where it lands, not by
        // how it is spelled: one that lands inside the checkout is fine.
        fs::write(dir.join("escape.py"), "print('x')").expect("script");
        let climb = dir.join("examples").join("..").join("escape.py");
        let landed = plan(
            &runtime,
            &Job {
                script: Some(climb),
                ..Job::default()
            },
        )
        .expect("a path that lands inside the checkout runs");
        assert!(landed.script.ends_with("escape.py"));
        assert!(!landed.script.to_string_lossy().contains(".."), "resolved");

        // What the library itself holds is inside by construction.
        assert!(runtime.contains(&dir.join("examples").join("demo").join("ink.py")));
        assert!(!runtime.contains(&outside.join("elsewhere.py")));
        let _ = plan(
            &runtime,
            &Job {
                scene_id: Some(id),
                ..Job::default()
            },
        )
        .expect("a library scene is inside");
        let _ = fs::remove_dir_all(dir);
        let _ = fs::remove_dir_all(outside);
    }

    #[test]
    fn a_manifest_may_not_point_out_of_its_folder() {
        let dir = scratch("escape");
        let folder = dir.join("examples").join("demo");
        fs::create_dir_all(&folder).expect("scene folder");
        fs::write(folder.join("ink.py"), "print('x')").expect("script");
        // One folder up: inside the checkout, outside the scene's own.
        let outside = dir.join("examples").join("outside.py");
        fs::write(&outside, "print('x')").expect("outside script");
        let manifest = |script: &str| {
            fs::write(
                folder.join("cinetic.json"),
                format!(r#"{{"script":"{script}"}}"#),
            )
            .expect("manifest");
        };

        manifest("ink.py");
        assert!(
            scene_from_manifest(&folder).is_ok(),
            "a script beside the manifest"
        );

        manifest("../outside.py");
        let error = scene_from_manifest(&folder).expect_err("climbing out is refused");
        assert!(error.contains("必须位于场景目录内"), "{error}");

        let absolute = outside.to_string_lossy().replace('\\', "\\\\");
        manifest(&absolute);
        let error = scene_from_manifest(&folder).expect_err("an absolute path is refused");
        assert!(error.contains("相对路径"), "{error}");

        manifest("missing.py");
        assert!(
            scene_from_manifest(&folder).is_err(),
            "a script that is not there"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn every_surface_parses_blend_names_the_same_way() {
        assert_eq!(blend_from_name("screen"), Some(Blend::Screen));
        assert_eq!(blend_from_name("  Screen "), Some(Blend::Screen));
        assert_eq!(blend_from_name("MULTIPLY"), Some(Blend::Multiply));
        assert_eq!(blend_from_name("滤色"), Some(Blend::Screen));
        assert_eq!(blend_from_name("正片叠底"), Some(Blend::Multiply));
        assert_eq!(blend_from_name("变暗"), Some(Blend::Darken));
        assert_eq!(blend_from_name("overlay"), None);
        assert_eq!(blend_from_name("   "), None);
        // The Copilot falls back to the default; the API refuses, and both
        // read the same table.
        assert_eq!(DEFAULT_BLEND, Blend::Screen);
        for (index, mode) in Blend::ALL.into_iter().enumerate() {
            assert_eq!(blend_from_index(index as i32), mode);
            assert_eq!(blend_index(mode), index as i32);
            assert_eq!(blend_from_name(mode.name()), Some(mode));
        }
        assert_eq!(blend_from_index(-1), Blend::Normal);
        assert_eq!(blend_from_index(99), Blend::Normal);
    }

    #[test]
    fn a_clip_is_named_after_its_script() {
        assert_eq!(stem("jump/ink.py"), "ink");
        assert_eq!(stem(r"D:\Cinetic\examples\jump\ink.py"), "ink");
        assert_eq!(stem(""), "Cinetic");
        assert_eq!(stem("   "), "Cinetic");
    }

    #[test]
    fn finds_v3_studio_scripts_and_the_flat_layout() {
        let dir = scratch("v3-scripts");
        let studio = dir.join("skills").join("cinetic-studio").join("scripts");
        fs::create_dir_all(&studio).expect("studio scripts");
        fs::write(studio.join("tempo.py"), "print('tempo')").expect("tempo");
        fs::write(studio.join("review.py"), "print('review')").expect("review");
        let runtime = Runtime {
            root: dir.clone(),
            python: PathBuf::from("python.exe"),
            ffmpeg_dir: None,
        };
        assert!(has_review_tools(&runtime));
        assert!(studio_script(&runtime, "tempo.py").is_some_and(|path| path.ends_with("tempo.py")));
        let _ = fs::remove_dir_all(dir);

        let flat = scratch("v3-flat");
        fs::create_dir_all(flat.join("scripts")).expect("scripts");
        fs::write(flat.join("scripts").join("tempo.py"), "print('tempo')").expect("tempo");
        let runtime = Runtime {
            root: flat.clone(),
            python: PathBuf::from("python.exe"),
            ffmpeg_dir: None,
        };
        assert!(studio_script(&runtime, "tempo.py").is_some());
        assert!(!has_review_tools(&runtime));
        let _ = fs::remove_dir_all(flat);
    }

    #[test]
    fn parses_tempo_json_into_spans_and_a_summary() {
        let media = Path::new("film.mp4");
        let json_path = Path::new("pace.json");
        let text = r#"[{
            "file":"film.mp4",
            "seconds":12.4,
            "quiet_runs":[{"start":2.0,"end":4.2,"first":0,"last":10,"mean_area":0.012}],
            "inspect":[{"start":6.0,"end":7.4,"first":20,"last":30,"mean_area":0.02}],
            "strongest":{"start":8.0,"end":9.4,"first":40,"last":50,"mean_area":0.28}
        }]"#;
        let report = parse_pace_json(text, json_path, media).expect("parse tempo");
        assert_eq!(report.seconds, 12.4);
        assert_eq!(report.quiet_runs.len(), 1);
        assert_eq!(report.quiet_runs[0].start, 2.0);
        assert_eq!(report.quiet_runs[0].end, 4.2);
        assert_eq!(report.inspect.len(), 1);
        assert_eq!(report.strongest.expect("strongest").start, 8.0);
        assert!(report.summary.contains("低活动 1 段"));
        assert!(report.summary.contains("8.0–9.4s"));
    }

    #[test]
    fn parses_review_json_into_errors_and_low_motion_spans() {
        let media = Path::new("film.mp4");
        let report_dir = Path::new("review");
        let text = r#"{
            "file":"film.mp4",
            "fps":30.0,
            "seconds":5.0,
            "dimensions":[1920,1080],
            "errors":["Audio and picture differ in duration."],
            "inspect":{
                "irregular_timestamps":[0.1],
                "possible_doubled_frames":[12,13],
                "low_motion_runs":[[30,59]]
            },
            "audio":{"codec":"aac","channels":2,"integrated_lufs":-14.2,"true_peak_dbtp":-1.1}
        }"#;
        let report = parse_review_json(text, report_dir, media).expect("parse review");
        assert_eq!(report.error_count, 1);
        assert_eq!(report.doubled_frames, 2);
        assert_eq!(report.irregular_timestamps, 1);
        assert_eq!(report.width, 1920);
        assert_eq!(report.height, 1080);
        assert_eq!(report.low_motion_runs.len(), 1);
        assert!((report.low_motion_runs[0].start - 1.0).abs() < 1e-9);
        assert!((report.low_motion_runs[0].end - 2.0).abs() < 1e-9);
        assert_eq!(report.audio.as_ref().map(|a| a.channels), Some(2));
        assert!(report.summary.contains("1 项问题"));
        assert!(report.summary.contains("-14.2 LUFS"));
    }

    #[test]
    fn parses_v3_edit_map_into_sorted_beats() {
        let text = r#"[
            {"frame":418,"kind":"brand","label":"Name the skill","line":"Cinetic v3"},
            {"frame":0,"kind":"action","label":"Press Play"},
            {"frame":27,"kind":"effect","label":"The play shape separates"}
        ]"#;
        let events = parse_edit_map(text).expect("parse edit map");
        assert_eq!(events.len(), 3);
        assert_eq!(events[0].frame, 0);
        assert_eq!(events[0].kind, "action");
        assert_eq!(events[1].frame, 27);
        assert_eq!(events[2].line.as_deref(), Some("Cinetic v3"));
        assert!(parse_edit_map("{\"frame\":0}").is_err());
    }
}
