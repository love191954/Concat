// SPDX-License-Identifier: AGPL-3.0-or-later
//! Installed pack and user-initiated CC0 searches. Only the query leaves the editor.
use super::*;
use std::{
    io::{Read, Write},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

/// Directory of the sound bank shipped beside the executable.
pub fn folder() -> Option<PathBuf> {
    Some(std::env::current_exe().ok()?.parent()?.join("audio-bank"))
}

/// Loads the catalogue of the shipped sound bank.
pub fn installed() -> Catalogue {
    folder()
        .and_then(|dir| std::fs::read(dir.join("catalogue.json")).ok())
        .and_then(|data| Catalogue::parse(&data).ok())
        .unwrap_or_default()
}

fn preview_id(url: &str) -> Option<&str> {
    let path = url
        .strip_prefix("https://cdn.freesound.org/previews/")?
        .strip_suffix("-hq.mp3")?;
    let (bucket, name) = path.split_once('/')?;
    let (id, user) = name.split_once('_')?;
    [bucket, id, user]
        .iter()
        .all(|s| !s.is_empty() && s.len() <= 15 && s.bytes().all(|c| c.is_ascii_digit()))
        .then_some(id)
}

fn entry(r: &serde_json::Value) -> Option<Listed> {
    if r["license"] != "cc0"
        || r["license_version"] != "1.0"
        || r["source"] != "freesound"
        || r["license_url"] != "https://creativecommons.org/publicdomain/zero/1.0/"
    {
        return None;
    }
    let url = r["url"].as_str()?;
    let id = preview_id(url)?;
    let page = r["foreign_landing_url"].as_str()?;
    if !page.starts_with("https://freesound.org/people/")
        || !page
            .trim_end_matches('/')
            .ends_with(&format!("/sounds/{id}"))
    {
        return None;
    }
    let duration = r["duration"].as_f64()? / 1000.;
    if !(0.04..=900.).contains(&duration) {
        return None;
    }
    let clean = |s: &str| {
        s.chars()
            .filter(|c| !c.is_control() && *c != ':')
            .take(90)
            .collect::<String>()
    };
    Some(Listed {
        id: format!("online-{id}"),
        file: format!("fs-{id}.mp3"),
        name: clean(r["title"].as_str()?),
        category: "Online".into(),
        author: clean(r["creator"].as_str().unwrap_or("Freesound")),
        source: page.into(),
        license: "CC0-1.0".into(),
        preview: url.into(),
        duration,
        ..Default::default()
    })
}

fn get(url: &str) -> Result<ureq::Response, String> {
    crate::net::get(
        url,
        Duration::from_secs(8),
        Duration::from_secs(24),
        crate::net::Trust::Shipped,
        &|r| {
            r.set(
                "User-Agent",
                "Concat-Personal/0.5 (https://github.com/love191954/Concat)",
            )
        },
    )
    .map_err(|e| format!("网络素材暂不可用：{e}"))
}

/// Searches Openverse for CC0 sound previews.
pub fn search(query: &str) -> Result<Vec<Listed>, String> {
    let mut q = query.trim().chars().take(90).collect::<String>();
    for (zh, en) in [
        ("纪录片", " documentary music "),
        ("轻快", " upbeat "),
        ("钢琴", " piano "),
        ("吉他", " guitar "),
        ("音乐", " music "),
        ("紧张", " suspense "),
        ("温暖", " warm "),
        ("科技", " technology "),
        ("转场", " whoosh "),
        ("掌声", " applause "),
        ("欢呼", " cheering "),
        ("脚步", " footsteps "),
        ("雨声", " rain "),
        ("海浪", " ocean "),
        ("鸟鸣", " birds "),
        ("快门", " camera shutter "),
        ("键盘", " typing "),
        ("提示", " notification "),
        ("撞击", " impact "),
        ("鼓点", " drums "),
        ("婚礼", " wedding "),
        ("古风", " chinese traditional "),
        ("风声", " wind "),
    ] {
        q = q.replace(zh, en);
    }
    let encoded: String = q
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect();
    if encoded.is_empty() {
        return Err("请先输入关键词".into());
    }
    let response = get(&format!(
        "https://api.openverse.org/v1/audio/?q={encoded}&license=cc0&source=freesound&page_size=20"
    ))?;
    let data: serde_json::Value = serde_json::from_reader(response.into_reader().take(4194304))
        .map_err(|_| "搜索返回格式异常")?;
    Ok(data["results"]
        .as_array()
        .ok_or("搜索服务繁忙")?
        .iter()
        .filter_map(entry)
        .collect())
}

pub(super) fn fetch(
    dirs: &AppDirs,
    sound: &Listed,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<PathBuf, Halt> {
    let id = preview_id(&sound.preview).ok_or("音频地址不受支持")?;
    if sound.id != format!("online-{id}") || sound.license != "CC0-1.0" {
        return Err("素材信息不匹配".into());
    }
    let response = get(&sound.preview)?;
    let total = response
        .header("Content-Length")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    const LIMIT: u64 = 32 * 1024 * 1024;
    if total > LIMIT || !response.content_type().starts_with("audio/") {
        return Err("音频格式或大小超出限制".into());
    }
    let mut stream = response.into_reader();
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 32768];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Halt::Cancelled);
        }
        let n = stream.read(&mut chunk).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..n]);
        if bytes.len() as u64 > LIMIT {
            return Err("音频超过 32 MB".into());
        }
        progress(bytes.len() as u64, total);
    }
    if bytes.len() < 128
        || (total != 0 && bytes.len() as u64 != total)
        || !(bytes.starts_with(b"ID3") || (bytes[0] == 255 && bytes[1] & 224 == 224))
    {
        return Err("音频不完整".into());
    }
    let target = cached_file(dirs, sound);
    let save = || -> std::io::Result<()> {
        std::fs::create_dir_all(cache_dir(dirs))?;
        let tmp = target.with_extension("part");
        std::fs::File::create(&tmp)?.write_all(&bytes)?;
        let mut record = sound.clone();
        use sha2::{Digest, Sha256};
        record.sha256 = format!("{:x}", Sha256::digest(&bytes));
        record.bytes = bytes.len() as u64;
        std::fs::write(
            target.with_extension("json"),
            serde_json::to_vec_pretty(&record)?,
        )?;
        std::fs::rename(tmp, &target)
    };
    save().map_err(|e| e.to_string())?;
    Ok(target)
}

/// Lists audio previews already saved to the local library.
pub fn saved(dirs: &AppDirs) -> Vec<Listed> {
    std::fs::read_dir(cache_dir(dirs))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let file = e.path();
            if !file.file_name()?.to_str()?.starts_with("online-") || file.extension()? != "json" {
                return None;
            }
            let s: Listed = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
            (s.is_offered()
                && s.id == format!("online-{}", preview_id(&s.preview)?)
                && cached_file(dirs, &s).is_file())
            .then_some(s)
        })
        .collect()
}
