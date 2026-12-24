// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! Animated GIF encoding for the export sheet.
//!
//! The picture itself is rendered by the same export engine as a video (at
//! the sheet's GIF size and 12 fps); this turns that short, silent working
//! copy into one palette-optimised GIF that loops forever. Transparent areas
//! of the working copy are already laid over black by the video export, so
//! the GIF is opaque - the limitation the sheet warns about before Export.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Two-pass palette generation and use: one palette for the whole animation
/// keeps flat titles sharp, while `diff_mode=rectangle` only redraws what
/// changed between frames so static backgrounds cost almost nothing.
pub(crate) const GIF_FILTER: &str = "split[s0][s1];[s0]palettegen=max_colors=256:stats_mode=diff[p];[s1][p]paletteuse=dither=bayer:bayer_scale=3:diff_mode=rectangle";

/// The ffmpeg command line that writes `output` from `input`.
pub(crate) fn args(input: &Path, output: &Path) -> Vec<OsString> {
    vec![
        "-y".into(),
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-i".into(),
        input.as_os_str().to_os_string(),
        "-vf".into(),
        GIF_FILTER.into(),
        // The GIF muxer's loop count: 0 means forever.
        "-loop".into(),
        "0".into(),
        output.as_os_str().to_os_string(),
    ]
}

/// Where the ffmpeg program is: `CONCAT_FFMPEG` when set, else the copy
/// bundled beside the editor (`motion/ffmpeg.exe` in the desktop install),
/// else `ffmpeg` on `PATH`.
pub(crate) fn locate_ffmpeg() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("CONCAT_FFMPEG") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Ok(path);
        }
        return Err(format!(
            "CONCAT_FFMPEG 指向的文件不存在：{}",
            path.display()
        ));
    }
    if let Ok(program) = std::env::current_exe()
        && let Some(folder) = program.parent()
    {
        let names: &[&str] = if cfg!(windows) {
            &[
                "motion/ffmpeg.exe",
                "ffmpeg.exe",
                "tools/ffmpeg.exe",
                "motion/ffmpeg",
                "ffmpeg",
            ]
        } else {
            &["motion/ffmpeg", "ffmpeg", "motion/ffmpeg.exe"]
        };
        for name in names {
            let candidate = folder.join(name);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    Ok(PathBuf::from("ffmpeg"))
}

/// Turns the rendered working copy into an animated GIF at `output`.
pub(crate) fn convert(input: &Path, output: &Path) -> Result<(), String> {
    let ffmpeg = locate_ffmpeg()?;
    let mut command = Command::new(&ffmpeg);
    command
        .args(args(input, output))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let result = command.output().map_err(|error| {
        format!(
            "无法启动 GIF 编码器（{}）：{error}。GIF 导出需要安装包内的 motion/ffmpeg.exe。",
            ffmpeg.display()
        )
    })?;
    if !result.status.success() {
        let detail = String::from_utf8_lossy(&result.stderr);
        return Err(format!("GIF 编码失败：{}", detail.trim()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gif_arguments_request_one_shared_palette_and_endless_looping() {
        let args = args(Path::new("source.mp4"), Path::new("out.gif"));
        let words: Vec<String> = args
            .iter()
            .map(|word| word.to_string_lossy().into_owned())
            .collect();
        assert_eq!(words[0], "-y");
        let input = words.iter().position(|word| word == "-i").unwrap();
        assert_eq!(words[input + 1], "source.mp4");
        let filter = words.iter().position(|word| word == "-vf").unwrap();
        assert!(words[filter + 1].contains("palettegen"));
        assert!(words[filter + 1].contains("paletteuse"));
        let reuse = words.iter().position(|word| word == "-loop").unwrap();
        assert_eq!(words[reuse + 1], "0");
        assert_eq!(words.last().unwrap(), "out.gif");
    }
}
