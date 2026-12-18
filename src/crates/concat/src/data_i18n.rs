// SPDX-License-Identifier: AGPL-3.0-or-later

//! 内置数据包名称的本地化（效果、转场、滤镜、音频效果、参数与文字预设）。
//!
//! 与 [`crate::i18n`] 的界面键不同：数据包以稳定 id 标识，清单原文是英文，
//! 且用户/第三方包可以随时增加。数据译名因此是一张**部分覆盖表**：
//!
//! * 内置包按 id 命中译名；
//! * 分类、参数这类跨包重复的词按英文原文命中；
//! * 查不到时一律回退到清单自带的原文，所以未覆盖的包和自定义包不会显示成键名。
//!
//! 随程序发布的表在 `data-locales/<code>.json`；用户可在配置目录的
//! `data-locales/<code>.json` 放置同结构文件覆盖或增补。切换界面语言时
//! [`activate`] 会随 [`crate::i18n::select`] 一起换表。

use std::collections::HashMap;
use std::sync::RwLock;

use concat_host::AppDirs;

/// 一张数据译名表：命名空间（`fx`/`cat`/`param`/`preset` …）→ 键 → 译文。
#[derive(Default)]
struct Table {
    sections: HashMap<String, HashMap<String, String>>,
}

static ACTIVE: RwLock<Option<(String, Table)>> = RwLock::new(None);

const ZH_HANS: &str = include_str!("../data-locales/zh-Hans.json");

/// 解析 `{ "fx": { "id": "译名" }, ... }`；`_` 元信息与非对象段忽略。
fn parse(text: &str) -> Table {
    let mut sections = HashMap::new();
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
        return Table::default();
    };
    let Some(object) = value.as_object() else {
        return Table::default();
    };
    for (name, body) in object {
        if name == "_" {
            continue;
        }
        let Some(entries) = body.as_object() else {
            continue;
        };
        let mut map = HashMap::new();
        for (key, value) in entries {
            if let Some(word) = value.as_str() {
                map.insert(key.clone(), word.to_owned());
            }
        }
        sections.insert(name.clone(), map);
    }
    Table { sections }
}

/// 程序自带的数据译名；没有内置表的语言得到空表（全部回退英文原文）。
fn builtin(code: &str) -> Table {
    match code {
        "zh-Hans" => parse(ZH_HANS),
        _ => Table::default(),
    }
}

/// 合并用户配置目录里的同名语言文件，覆盖内置条目。
fn merge_user(table: &mut Table, code: &str, dirs: &AppDirs) {
    let path = dirs
        .config
        .join("data-locales")
        .join(format!("{code}.json"));
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    let user = parse(&text);
    for (name, entries) in user.sections {
        let target = table.sections.entry(name).or_default();
        target.extend(entries);
    }
}

/// 切换当前数据语言。由 [`crate::i18n::select`] 在换界面语言时调用。
pub fn activate(code: &str, dirs: Option<&AppDirs>) {
    let mut table = builtin(code);
    if let Some(dirs) = dirs {
        merge_user(&mut table, code, dirs);
    }
    if let Ok(mut slot) = ACTIVE.write() {
        *slot = Some((code.to_owned(), table));
    }
}

/// `ns` 命名空间下的译名。查找顺序：
/// 1. 稳定 `id`（非空时）；
/// 2. 英文原文 `fallback`；
/// 3. 分类命名空间的共享表 `cat`（如 `vcat`/`acat` 未命中时）；
/// 4. 都没有则返回 `fallback` 原文。
pub fn translate(ns: &str, id: &str, fallback: &str) -> String {
    let Ok(slot) = ACTIVE.read() else {
        return fallback.to_owned();
    };
    let Some((code, table)) = slot.as_ref() else {
        return fallback.to_owned();
    };
    if code == "en" {
        return fallback.to_owned();
    }

    let mut namespaces = vec![ns.to_owned()];
    if ns.ends_with("cat") && ns != "cat" {
        namespaces.push("cat".to_owned());
    }

    for name in &namespaces {
        let Some(section) = table.sections.get(name) else {
            continue;
        };
        if !id.is_empty() {
            if let Some(word) = section.get(id) {
                return word.clone();
            }
        }
        if !fallback.is_empty() {
            if let Some(word) = section.get(fallback) {
                return word.clone();
            }
        }
    }
    fallback.to_owned()
}

/// 效果/转场/滤镜/音频效果名。
pub fn effect(id: &str, english: &str) -> String {
    translate("fx", id, english)
}

/// 文字预设名。
pub fn preset(id: &str, english: &str) -> String {
    translate("preset", id, english)
}

/// 分类名；`kind` 为 `vcat`（视频效果/滤镜）、`tcat`（转场）或 `acat`（音频）。
pub fn category(kind: &str, english: &str) -> String {
    translate(kind, "", english)
}

/// 参数标签（跨包按英文原文共享）。
pub fn param(english: &str) -> String {
    translate("param", "", english)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_ids_fall_back_to_english() {
        activate("zh-Hans", None);
        assert_eq!(translate("fx", "not.a.real.id", "Mystery"), "Mystery");
        assert_eq!(translate("param", "", "Weight"), "Weight");
    }

    #[test]
    fn builtin_effects_and_categories_translate() {
        activate("zh-Hans", None);
        assert_eq!(effect("concat.dissolve", "Dissolve"), "叠化");
        assert_eq!(category("vcat", "Glitch"), "故障");
        // 音频的 Tone 与视频色调不同，走 acat 覆盖再回退共享表。
        assert_eq!(category("acat", "Tone"), "音色");
        assert_eq!(param("Temperature"), "色温");
        assert_eq!(preset("concat.bold-caption", "Bold caption"), "粗体字幕");
        // 时间线块等只有英文名、没有包 id 的表面按英文原文回退命中。
        assert_eq!(translate("fx", "", "Old Film"), "老电影");
    }

    #[test]
    fn english_is_always_the_manifest_text() {
        activate("en", None);
        assert_eq!(effect("concat.dissolve", "Dissolve"), "Dissolve");
    }
}
