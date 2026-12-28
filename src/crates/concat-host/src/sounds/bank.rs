// SPDX-License-Identifier: AGPL-3.0-or-later
//! Installed pack and user-initiated searches of the online sound shelves.
//! Only the query leaves the editor. Both engines are reachable from mainland
//! China: Freesound's site (CC0 previews) and Free Music Archive (tracks
//! filtered to commercial use), so a search answers right away without a
//! proxy.
use super::*;
use std::{
    io::{Read, Write},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

/// What Free Music Archive results are labelled with: the search filters to
/// licences that allow commercial use, and this app does not claim more
/// than that.
const FMA_LICENSE: &str = "可商用";
/// How many results one engine may contribute to a search.
const MAX_RESULTS: usize = 15;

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

/// The handle of a Free Music Archive stream URL, when it is one.
fn fma_stream_handle(url: &str) -> Option<&str> {
    let handle = url
        .strip_prefix("https://freemusicarchive.org/track/")?
        .strip_suffix("/stream/")?;
    (!handle.is_empty()
        && handle.len() <= 100
        && handle
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'))
    .then_some(handle)
}

/// Whether a row claimed to come from the online engines is one they could
/// actually have produced. Has to hold for search results, listings restored
/// from the cache, and before anything is downloaded.
pub(super) fn known_online(sound: &Listed) -> bool {
    if let Some(id) = sound.id.strip_prefix("online-fma-") {
        let shaped = !id.is_empty() && id.len() <= 12 && id.bytes().all(|b| b.is_ascii_digit());
        return shaped
            && sound.license == FMA_LICENSE
            && sound.file == format!("fma-{id}.mp3")
            && sound
                .source
                .starts_with("https://freemusicarchive.org/music/")
            && fma_stream_handle(&sound.preview).is_some();
    }
    let Some(id) = sound.id.strip_prefix("online-") else {
        return false;
    };
    sound.license == "CC0-1.0"
        && sound.file == format!("fs-{id}.mp3")
        && preview_id(&sound.preview) == Some(id)
}

fn get_in(url: &str, connect: Duration, total: Duration) -> Result<ureq::Response, String> {
    crate::net::get(url, connect, total, crate::net::Trust::Shipped, &|r| {
        r.set(
            "User-Agent",
            "Concat-Personal/0.5 (https://github.com/love191954/Concat)",
        )
    })
    .map_err(|e| format!("网络素材暂不可用：{e}"))
}

fn get(url: &str) -> Result<ureq::Response, String> {
    get_in(url, Duration::from_secs(8), Duration::from_secs(24))
}

/// Reads an HTML page as text, refusing anything unreasonably large.
fn page_text(encoded: &str) -> Result<String, String> {
    let mut text = String::new();
    get_in(encoded, Duration::from_secs(6), Duration::from_secs(12))?
        .into_reader()
        .take(4 * 1024 * 1024)
        .read_to_string(&mut text)
        .map_err(|e| format!("页面读取失败：{e}"))?;
    Ok(text)
}

/// The value of `name="…"` inside one result block.
fn attr<'a>(block: &'a str, name: &str) -> Option<&'a str> {
    let start = block.find(&format!("{name}=\""))? + name.len() + 2;
    let rest = &block[start..];
    let end = rest.find('"')?;
    Some(&rest[..end])
}

fn unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}

fn clean(s: &str) -> String {
    unescape(s)
        .chars()
        .filter(|c| !c.is_control() && *c != ':')
        .take(90)
        .collect()
}

/// "mm:ss" or "hh:mm:ss" as seconds.
fn clock(text: &str) -> Option<f64> {
    let parts = text.trim().split(':').collect::<Vec<_>>();
    if parts.len() < 2 || parts.len() > 3 {
        return None;
    }
    let mut seconds = 0f64;
    for part in parts {
        seconds = seconds * 60. + part.trim().parse::<f64>().ok()?;
    }
    Some(seconds)
}

/// Freesound's own search, filtered to CC0: the page carries each result's
/// player data, including the preview URL that the cache already knows how
/// to verify.
fn freesound_search(encoded: &str) -> Result<Vec<Listed>, String> {
    let url =
        format!("https://freesound.org/search/?q={encoded}&f=license%3A%22Creative+Commons+0%22");
    let html = page_text(&url)?;
    let mut rows = Vec::new();
    let mut rest = html.as_str();
    while let Some(at) = rest.find("class=\"bw-player\"") {
        rest = &rest[at + "class=\"bw-player\"".len()..];
        // One player's attributes run until the next player starts.
        let block = rest.split("class=\"bw-player\"").next().unwrap_or(rest);
        let Some(id) = attr(block, "data-sound-id")
            .filter(|s| !s.is_empty() && s.len() <= 12 && s.bytes().all(|b| b.is_ascii_digit()))
        else {
            continue;
        };
        let Some(user) = attr(block, "data-username").filter(|s| {
            !s.is_empty()
                && s.len() <= 60
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        }) else {
            continue;
        };
        let Some(low) = attr(block, "data-mp3").and_then(|u| u.strip_suffix("-lq.mp3")) else {
            continue;
        };
        let preview = format!("{low}-hq.mp3");
        if preview_id(&preview) != Some(id) {
            continue;
        }
        let title = attr(block, "data-title").map(clean).unwrap_or_default();
        let duration = attr(block, "data-duration")
            .and_then(|s| s.parse::<f64>().ok())
            .unwrap_or(0.);
        if title.is_empty() || !(0.04..=900.).contains(&duration) {
            continue;
        }
        rows.push(Listed {
            id: format!("online-{id}"),
            file: format!("fs-{id}.mp3"),
            name: title,
            category: "Online".into(),
            author: clean(user),
            source: format!("https://freesound.org/people/{user}/sounds/{id}/"),
            license: "CC0-1.0".into(),
            preview,
            duration,
            ..Default::default()
        });
        if rows.len() >= MAX_RESULTS {
            break;
        }
    }
    Ok(rows)
}

/// Free Music Archive's search, filtered server-side to commercial use. Each
/// result carries its own metadata block and a stream URL that answers with
/// the MP3 itself.
fn fma_search(encoded: &str) -> Result<Vec<Listed>, String> {
    let url = format!(
        "https://freemusicarchive.org/search/?quicksearch={encoded}&music-filter-commercial-allowed=1"
    );
    let html = page_text(&url)?;
    let mut rows = Vec::new();
    let mut cursor = 0usize;
    while let Some(found) = html[cursor..].find("data-track-info='") {
        let start = cursor + found + "data-track-info='".len();
        let Some(len) = html[start..].find('\'') else {
            break;
        };
        let block = &html[start..start + len];
        cursor = start + len;
        let Ok(info) = serde_json::from_str::<serde_json::Value>(block) else {
            continue;
        };
        let Some(id) = info["id"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 12 && s.bytes().all(|b| b.is_ascii_digit()))
        else {
            continue;
        };
        let Some(handle) = info["handle"].as_str() else {
            continue;
        };
        let Some(playback) = info["playbackUrl"].as_str() else {
            continue;
        };
        if fma_stream_handle(playback) != Some(handle) {
            continue;
        }
        let Some(page) = info["url"].as_str().filter(|u| {
            u.starts_with("https://freemusicarchive.org/music/") && !u.contains(char::is_whitespace)
        }) else {
            continue;
        };
        let title = info["title"].as_str().map(clean).unwrap_or_default();
        if title.is_empty() {
            continue;
        }
        // The duration is printed beside the row, after the metadata block.
        let tail = &html[cursor..(cursor + 6000).min(html.len())];
        let duration = tail
            .find("align-self-end pl-6\">")
            .and_then(|at| {
                let after = &tail[at + "align-self-end pl-6\">".len()..];
                clock(after.split('<').next()?)
            })
            .filter(|d| (0.5..=3600.).contains(d))
            .unwrap_or(0.);
        let author = info["artistName"]
            .as_str()
            .map(clean)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Free Music Archive".into());
        rows.push(Listed {
            id: format!("online-fma-{id}"),
            file: format!("fma-{id}.mp3"),
            name: title,
            category: "Online".into(),
            author,
            source: page.into(),
            license: FMA_LICENSE.into(),
            preview: playback.into(),
            duration,
            ..Default::default()
        });
        if rows.len() >= MAX_RESULTS {
            break;
        }
    }
    Ok(rows)
}

fn encode_query(query: &str) -> String {
    let mut q = query.trim().chars().take(90).collect::<String>();
    for (zh, en) in [
        ("纪录片", " documentary music "),
        ("轻快", " upbeat "),
        ("钢琴", " piano "),
        ("吉他", " guitar "),
        ("音乐", " music "),
        ("紧张", " suspense "),
        ("悬疑", " suspense "),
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
        ("卡点", " beat "),
        ("动感", " energetic "),
        ("婚礼", " wedding "),
        ("古风", " chinese traditional "),
        ("国风", " chinese traditional "),
        ("风声", " wind "),
        ("搞笑", " funny "),
        ("治愈", " healing "),
        ("浪漫", " romantic "),
        ("史诗", " epic "),
        ("悲伤", " sad "),
        ("口播", " background music "),
    ] {
        q = q.replace(zh, en);
    }
    q.split_whitespace()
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
        .collect()
}

/// Searches both online engines at once and returns what answered, Freesound
/// first. Fails only when neither engine answered, so one slow or unreachable
/// site never empties a search the other could serve.
pub fn search(query: &str) -> Result<Vec<Listed>, String> {
    let encoded = encode_query(query);
    if encoded.is_empty() {
        return Err("请先输入关键词".into());
    }
    let (freesound, fma) = std::thread::scope(|scope| {
        let a = scope.spawn(|| freesound_search(&encoded));
        let b = scope.spawn(|| fma_search(&encoded));
        (
            a.join()
                .unwrap_or_else(|_| Err("Freesound 搜索异常".into())),
            b.join()
                .unwrap_or_else(|_| Err("Free Music Archive 搜索异常".into())),
        )
    });
    let mut rows = Vec::new();
    let mut answered = false;
    let mut errors = Vec::new();
    for result in [freesound, fma] {
        match result {
            Ok(list) => {
                answered = true;
                for row in list {
                    if !rows.iter().any(|r: &Listed| r.id == row.id) {
                        rows.push(row);
                    }
                }
            }
            Err(e) => errors.push(e),
        }
    }
    if !answered {
        return Err(errors
            .first()
            .cloned()
            .unwrap_or_else(|| "网络搜索暂不可用".into()));
    }
    Ok(rows)
}

pub(super) fn fetch(
    dirs: &AppDirs,
    sound: &Listed,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<PathBuf, Halt> {
    if !known_online(sound) {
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
            (s.is_offered() && cached_file(dirs, &s).is_file()).then_some(s)
        })
        .collect()
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "needs the network"]
    fn live_fetch_downloads_both_engines() {
        let root = std::env::temp_dir().join("concat-music-test");
        let _ = std::fs::remove_dir_all(&root);
        let dirs = AppDirs::under(&root);
        let cancel = AtomicBool::new(false);
        let rows = search("piano").expect("search");
        let mut picked = Vec::new();
        if let Some(r) = rows
            .iter()
            .find(|r| r.id.starts_with("online-") && !r.id.starts_with("online-fma-"))
        {
            picked.push(r.clone());
        }
        if let Some(r) = rows.iter().find(|r| r.id.starts_with("online-fma-")) {
            picked.push(r.clone());
        }
        assert_eq!(picked.len(), 2, "both engines should answer");
        for pick in &picked {
            println!("fetching {} ({})", pick.id, pick.name);
            let path = fetch(&dirs, pick, &cancel, &mut |_, _| {}).expect("fetch");
            let len = std::fs::metadata(&path).unwrap().len();
            assert!(len > 10000, "{} too small: {len}", pick.id);
            println!("  ok {len} bytes -> {}", path.display());
            assert!(cached_file(&dirs, pick).is_file());
        }
        let saved = saved(&dirs);
        assert_eq!(saved.len(), 2, "both cached rows restored");
    }
    #[test]
    #[ignore = "needs the network"]
    fn live_search_prints_rows() {
        for q in ["piano", "钢琴", "古风"] {
            let rows = search(q).expect("search");
            println!("{q}: {}", rows.len());
            for r in rows.iter().take(8) {
                println!(
                    "  {} | {} | {} | {:.1}s | {} | {}",
                    r.id, r.name, r.author, r.duration, r.license, r.preview
                );
                assert!(r.is_offered(), "{} rejected by is_offered", r.id);
            }
        }
    }
}
