// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! The library's Audio page (#60): the user's own sounds, kept across
//! projects.
//!
//! A sound comes in by the page's Import button, or by being dropped on
//! the window while the page is up; it is copied into the app's own
//! folder (see `concat_host::sounds`) on a worker, and its card shows its
//! name, its length and its envelope. A click plays it through the source
//! preview, as a sound in the bin plays; its plus lays it at the playhead
//! on the first lane with room, and a drag lays it where it is dropped.
//! Either way it is copied into the project's folder and imported into the
//! bin first, so the project owns its own copy and a sound later removed
//! from the library takes nothing with it.
//!
//! A card is named by an id with its shelf in front - `mine-…` - so one
//! payload, `sound:<card>:<name>`, carries any shelf's sound.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use concat_core::Halt;
use concat_doc::commands::Command;
use concat_doc::model::{ItemId, LaneId, MediaId};
use concat_host::sounds::{self, Catalogue, Library, Sound};
use slint::SharedString;

use crate::i18n::{t, tf};
use crate::panes::Msg;
use crate::studio::Studio;
use crate::ui::{SoundCardData, VoiceCardData};

/// The prefix of a card id on the Mine shelf.
const MINE: &str = "mine-";
/// The prefix of a card id on the Concat shelf.
const CONCAT: &str = "concat-";

/// The Concat shelf's categories, as the manifest names them; the sidebar
/// shows them in the interface's language, after All.
pub const CATEGORIES: [&str; 8] = [
    "Music", "Whoosh", "Impact", "Riser", "Ambience", "Foley", "Saved", "Online",
];

/// The built-in music library's shelves, as the library names them. The
/// sidebar lists them in this order; a sound picks its shelf by its
/// `subcategory`, so the names have to match the catalogue's.
pub const MUSIC_SHELVES: [&str; 16] = [
    "热门卡点",
    "Vlog 日常",
    "美食",
    "旅行风景",
    "运动健身",
    "情感治愈",
    "搞怪综艺",
    "国风古风",
    "科技商务",
    "二次元游戏",
    "悬疑紧张",
    "节日喜庆",
    "萌宠亲子",
    "时尚美妆",
    "助眠轻音乐",
    "口播解说",
];

/// SFX Kit's shelves: the kit's category ids as the import script writes them
/// into the catalogue's `subcategory`, with the Chinese names the sidebar and
/// the cards show. The order is the order of the sidebar rows.
pub const SFX_SHELVES: [(&str, &str); 28] = [
    ("whooshes", "呼啸转场"),
    ("swishes-and-zips", "急掠拉链"),
    ("swipes", "屏幕滑动"),
    ("reverse-whooshes", "反向呼啸"),
    ("risers-and-fallers", "上升下降"),
    ("bounce-spin-zoom", "弹跳缩放"),
    ("impacts", "撞击"),
    ("cinematic-hits", "电影重击"),
    ("booms-and-bass", "低频轰鸣"),
    ("pops", "弹出"),
    ("appear-and-vanish", "出现消失"),
    ("shape-changes", "形状变化"),
    ("interface", "界面点击"),
    ("keyboard", "键盘输入"),
    ("writing-and-drawing", "书写绘画"),
    ("phone", "手机"),
    ("mechanical", "机械"),
    ("foley", "拟音"),
    ("everyday-props", "日常道具"),
    ("notifications", "通知提示"),
    ("tones", "单音"),
    ("shimmers", "闪耀"),
    ("logo-stings", "Logo 标识音"),
    ("celebration", "庆祝"),
    ("time", "时间"),
    ("money", "金钱"),
    ("digital", "数字科技"),
    ("data", "数据"),
];

/// The category number of the first music shelf; the rows before it are
/// [`CATEGORIES`].
const MUSIC_BASE: usize = 20;

/// How long typing settles before the online search goes out, so a word
/// typed letter by letter costs one request.
const SEARCH_DELAY_MS: u64 = 420;

/// Where the Concat shelf stands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ConcatState {
    /// Not asked for: the shelf offers to load it.
    #[default]
    Idle,
    Loading,
    Ready,
    /// The assets repository has no manifest yet.
    Soon,
    /// It could not be reached.
    Offline,
}

/// What to do with a Concat sound once it has arrived.
#[derive(Clone, Debug)]
pub enum Then {
    /// Play it.
    Preview,
    /// Lay it on this lane, or the first with room, at this moment.
    Place(Option<String>, f64),
}

/// Everything that can happen to the Audio page.
#[derive(Clone, Debug)]
pub enum SoundsMsg {
    Filter(String),
    Search(String),
    /// An online search finished; the number marks which one, so an answer
    /// to a query already typed past is dropped.
    Results(u64, Result<Vec<sounds::Listed>, String>),
    /// Files picked, or dropped while the page was up.
    Import(Vec<PathBuf>),
    /// The import's worker is done copying and reading.
    Imported(Vec<Result<Sound, String>>),
    /// A card clicked: play it, or pause it when it is the one playing.
    Preview(String),
    /// A card's plus: onto the timeline at the playhead.
    Add(String),
    /// "Remove from library": the copy deleted.
    Remove(String),
    /// Whether a library is showing the page, so a drop of sound files on
    /// the window goes into the library rather than the bin.
    Shown(bool),
    /// "Load Concat sounds", or Refresh: the manifest fetched.
    LoadConcat,
    /// The manifest's worker is done: the list, none yet, or why not.
    ConcatLoaded(Result<Option<Catalogue>, String>),
    /// A category of the Concat shelf picked: 0 All, then [`CATEGORIES`].
    ConcatCategory(i32),
    /// One of the built-in music library's shelves picked (index into
    /// [`MUSIC_SHELVES`]).
    MusicCategory(usize),
    /// A shelf of the SFX Kit picked: 0 for all of the kit, then 1..=28 into
    /// [`SFX_SHELVES`].
    SfxCategory(usize),
    /// Words typed in the SFX Kit's search box. The kit is all local, so this
    /// only narrows the list; it never reaches the network.
    SfxFilter(String),
    /// The sync-point placement switch flipped (on: a placed card's sync
    /// point meets the playhead or the drop).
    SyncPlace(bool),
    /// A Concat sound's download, how far.
    Fetching(String, f32),
    /// A Concat sound's download is done.
    Fetched(String, Result<PathBuf, Halt>),
}

/// The page's state.
pub struct SoundsPane {
    query: String,
    results: Vec<String>,
    /// The user's own sounds.
    pub library: Library,
    /// A library is showing the page.
    pub shown: bool,
    /// A sound import running.
    pub importing: bool,
    /// Concat's sounds, once the manifest has been read, and where the
    /// shelf stands.
    pub catalogue: Catalogue,
    pub concat: ConcatState,
    /// The category shown: 0 All, then a row of [`CATEGORIES`], then the
    /// music shelves from [`MUSIC_BASE`].
    pub category: usize,
    /// The SFX Kit's shelf: 0 all of the kit, then 1..=28 into
    /// [`SFX_SHELVES`].
    pub sfx_category: usize,
    /// What was typed in the SFX Kit's own search box, trimmed and lowercase.
    pub sfx_query: String,
    /// On: a placed SFX Kit card is laid so its sync point meets the playhead
    /// or the drop, the sound's start moving back by its `sync_at`.
    pub sync_place: bool,
    /// Bumped whenever the query changes; a worker sleeps on it and gives
    /// up before asking the network when a newer keystroke came in.
    search_gen: Arc<AtomicU64>,
    /// The number of the search whose answer is still wanted.
    search_seq: u64,
    /// Downloads running, by card: how far, and what to do once in.
    fetching: HashMap<String, (f32, Then)>,
    /// Stops the downloads when the window goes.
    cancel: Arc<AtomicBool>,
    /// Where the downloads go: the app's data folder.
    dirs: Option<concat_host::AppDirs>,
    /// Each card's envelope as path commands, by card id: the cards are
    /// published on every frame of playback, and the path is the one
    /// expensive line of one.
    waves: RefCell<HashMap<String, SharedString>>,
}

impl Default for SoundsPane {
    fn default() -> Self {
        SoundsPane {
            query: String::new(),
            results: Vec::new(),
            library: Library::default(),
            shown: false,
            importing: false,
            catalogue: Catalogue::default(),
            concat: ConcatState::default(),
            category: 0,
            sfx_category: 0,
            sfx_query: String::new(),
            // Sync-point placement is the point of the kit's data: on unless
            // the user turns it off.
            sync_place: true,
            search_gen: Arc::default(),
            search_seq: 0,
            fetching: HashMap::new(),
            cancel: Arc::new(AtomicBool::new(false)),
            dirs: None,
            waves: RefCell::new(HashMap::new()),
        }
    }
}

impl SoundsPane {
    /// The library as it is on this machine's disk.
    pub fn open(dirs: &concat_host::AppDirs) -> SoundsPane {
        // The manifest as last fetched, if it ever was: the shelf is
        // there from the first frame, and no request is made for it.
        let mut pack = sounds::bank::installed();
        pack.sounds.extend(sounds::bank::saved(dirs));
        SoundsPane {
            library: Library::open(dirs),
            concat: ConcatState::Ready,
            catalogue: pack,
            dirs: Some(dirs.clone()),
            ..SoundsPane::default()
        }
    }

    /// Applies one message. The studio is the rest of the window; while
    /// this runs the studio's copy of the pane is a blank it must not read.
    pub fn update(&mut self, msg: SoundsMsg, studio: &mut Studio) {
        match msg {
            SoundsMsg::Filter(q) => {
                self.query = q.trim().to_lowercase();
                if self.category == 8 {
                    self.category = 0;
                }
                self.start_search(q, SEARCH_DELAY_MS);
            }
            SoundsMsg::Search(q) => {
                if q.trim().is_empty() {
                    studio.notify("请先输入关键词，例如钢琴、古风、转场", true);
                    return;
                }
                self.start_search(q, 0);
            }
            SoundsMsg::Results(seq, result) => {
                if seq != self.search_seq {
                    return;
                }
                self.concat = ConcatState::Ready;
                match result {
                    Err(e) => {
                        self.results.clear();
                        studio.notify(&e, true);
                    }
                    Ok(rows) => {
                        self.catalogue.sounds.retain(|s| {
                            s.category != "Online"
                                || self.fetching.contains_key(&format!("{CONCAT}{}", s.id))
                                || self
                                    .dirs
                                    .as_ref()
                                    .is_some_and(|d| sounds::cached_file(d, s).is_file())
                        });
                        self.results.clear();
                        for row in rows {
                            self.results.push(row.id.clone());
                            if self.catalogue.get(&row.id).is_none() {
                                self.catalogue.sounds.push(row);
                            }
                        }
                    }
                }
            }
            SoundsMsg::Shown(on) => self.shown = on,
            SoundsMsg::LoadConcat => {
                let Some(dirs) = self.dirs.clone() else {
                    return;
                };
                if self.concat == ConcatState::Loading {
                    return;
                }
                if self.concat != ConcatState::Ready {
                    self.concat = ConcatState::Loading;
                }
                crate::host::spawn_long(
                    move || sounds::fetch_catalogue(&dirs),
                    |studio, _, _, result| {
                        studio.handle(Msg::Sounds(SoundsMsg::ConcatLoaded(result)));
                    },
                );
            }
            SoundsMsg::ConcatLoaded(result) => match result {
                Ok(Some(catalogue)) => {
                    self.catalogue
                        .sounds
                        .retain(|s| s.id.starts_with("pack-") || s.id.starts_with("online-"));
                    self.catalogue.sounds.extend(
                        catalogue
                            .sounds
                            .into_iter()
                            .filter(|s| !s.id.starts_with("pack-") && !s.id.starts_with("online-")),
                    );
                    self.concat = ConcatState::Ready;
                }
                Ok(None) => self.concat = ConcatState::Soon,
                Err(error) => {
                    log::warn!(
                        "network: wanted Concat's sound list and could not fetch it: {error}; the Audio page shows what it had, or says it is offline"
                    );
                    // A list already on screen stays: the refresh failed,
                    // not the shelf.
                    if self.concat != ConcatState::Ready {
                        self.concat = ConcatState::Offline;
                    } else {
                        studio.notify(&t("sounds.offline"), true);
                    }
                }
            },
            SoundsMsg::ConcatCategory(index) => {
                self.category = (index.max(0) as usize).min(9);
            }
            SoundsMsg::MusicCategory(index) => {
                self.category = MUSIC_BASE + index.min(MUSIC_SHELVES.len().saturating_sub(1));
            }
            SoundsMsg::SfxCategory(index) => {
                self.sfx_category = index.min(SFX_SHELVES.len());
            }
            SoundsMsg::SfxFilter(q) => {
                self.sfx_query = q.trim().to_lowercase();
            }
            SoundsMsg::SyncPlace(on) => {
                self.sync_place = on;
            }
            SoundsMsg::Fetching(card, done) => {
                if let Some((progress, _)) = self.fetching.get_mut(&card) {
                    *progress = done;
                }
            }
            SoundsMsg::Fetched(card, result) => {
                let Some((_, then)) = self.fetching.remove(&card) else {
                    return;
                };
                let name = self
                    .listed(&card)
                    .map(|sound| sound.name.clone())
                    .unwrap_or_default();
                match result {
                    Ok(path) => match then {
                        Then::Preview => studio.preview_file(&card, &name, &path),
                        Then::Place(track_id, start) => {
                            studio.place_sound(&name, &path, track_id, start);
                        }
                    },
                    Err(Halt::Cancelled) => {}
                    Err(Halt::Failed(error)) => {
                        studio.notify(&tf("sounds.downloadFailed", &[&name, &error]), true);
                    }
                }
            }
            SoundsMsg::Import(paths) => {
                let (taken, refused): (Vec<PathBuf>, Vec<PathBuf>) =
                    paths.into_iter().partition(|path| sounds::is_sound(path));
                if let Some(path) = refused.first() {
                    studio.notify(&tf("sounds.notASound", &[&display_name(path)]), true);
                }
                if taken.is_empty() {
                    return;
                }
                self.importing = true;
                let dir = self.library.dir.clone();
                crate::host::spawn_long(
                    move || {
                        taken
                            .iter()
                            .map(|path| sounds::prepare(&dir, path))
                            .collect::<Vec<_>>()
                    },
                    |studio, _, _, results| {
                        studio.handle(Msg::Sounds(SoundsMsg::Imported(results)));
                    },
                );
            }
            SoundsMsg::Imported(results) => {
                self.importing = false;
                let mut added = 0;
                let mut failure = None;
                // Oldest first, so the last picked ends up at the top
                // with the rest of them under it in the order picked.
                for result in results.into_iter().rev() {
                    match result.and_then(|sound| self.library.add(sound)) {
                        Ok(()) => added += 1,
                        Err(error) => failure = Some(error),
                    }
                }
                if let Some(error) = failure {
                    studio.notify(&error, true);
                } else if added == 1 {
                    studio.notify(&t("sounds.addedOne"), false);
                } else if added > 1 {
                    studio.notify(&tf("sounds.addedMany", &[&added]), false);
                }
            }
            SoundsMsg::Preview(card) => {
                if let Some((name, path)) = self.file_of(&card) {
                    studio.preview_file(&card, &name, &path);
                } else {
                    self.fetch(&card, Then::Preview);
                }
            }
            SoundsMsg::Add(card) => {
                let start = sync_start(
                    f64::from(studio.playhead.max(0.0)),
                    self.sync_offset(&card),
                    self.sync_place,
                );
                if let Some((name, path)) = self.file_of(&card) {
                    studio.place_sound(&name, &path, None, start);
                } else {
                    self.fetch(&card, Then::Place(None, start));
                }
            }
            SoundsMsg::Remove(card) => {
                let Some(id) = card.strip_prefix(MINE) else {
                    return;
                };
                // Not playing what is about to be deleted.
                if studio
                    .source
                    .as_ref()
                    .is_some_and(|source| source.card == card)
                {
                    studio.close_source();
                }
                let name = self
                    .library
                    .get(id)
                    .map(|sound| sound.name.clone())
                    .unwrap_or_default();
                match self.library.remove(id) {
                    Ok(()) => {
                        self.waves.borrow_mut().remove(&card);
                        studio.notify(&tf("sounds.removed", &[&name]), false);
                    }
                    Err(error) => studio.notify(&error, true),
                }
            }
        }
    }

    /// The name and the file a card stands for, when it is on disk: a
    /// sound of the user's own, or one of Concat's already downloaded.
    pub fn file_of(&self, card: &str) -> Option<(String, PathBuf)> {
        if let Some(sound) = self.listed(card) {
            let path = sounds::cached_file(self.dirs.as_ref()?, sound);
            return path.is_file().then(|| (sound.name.clone(), path));
        }
        let id = card.strip_prefix(MINE)?;
        let sound = self.library.get(id)?;
        Some((sound.name.clone(), self.library.path_of(sound)))
    }

    /// A card as a payload names it, for a drop: its name and its length.
    pub fn summary(&self, card: &str) -> Option<(String, f64)> {
        if let Some(sound) = self.listed(card) {
            return Some((sound.name.clone(), sound.duration));
        }
        let id = card.strip_prefix(MINE)?;
        let sound = self.library.get(id)?;
        Some((sound.name.clone(), sound.duration))
    }

    /// The Concat sound a card names.
    fn listed(&self, card: &str) -> Option<&sounds::Listed> {
        self.catalogue.get(card.strip_prefix(CONCAT)?)
    }

    /// Downloads a Concat sound on a worker, then does `then` with it. A
    /// second ask while it comes only changes what is done with it.
    pub fn fetch(&mut self, card: &str, then: Then) {
        let (Some(sound), Some(dirs)) = (self.listed(card).cloned(), self.dirs.clone()) else {
            return;
        };
        if let Some((_, held)) = self.fetching.get_mut(card) {
            *held = then;
            return;
        }
        self.fetching.insert(card.to_owned(), (0.0, then));
        let cancel = Arc::clone(&self.cancel);
        let (key, done) = (card.to_owned(), card.to_owned());
        crate::host::spawn_long(
            move || {
                sounds::fetch_sound(&dirs, &sound, &cancel, &mut |received, total| {
                    if total > 0 {
                        let fraction = (received as f32 / total as f32).clamp(0.0, 1.0);
                        let key = key.clone();
                        crate::host::on_ui(move |studio, _, _| {
                            studio.handle(Msg::Sounds(SoundsMsg::Fetching(key, fraction)));
                        });
                    }
                })
            },
            move |studio, _, _, result| {
                studio.handle(Msg::Sounds(SoundsMsg::Fetched(done, result)));
            },
        );
    }

    /// Starts an online search for what was typed, after `delay_ms` of quiet.
    /// Typing settles the query first; a superseded search stops before it
    /// touches the network. Clearing the box drops the online rows too.
    fn start_search(&mut self, q: String, delay_ms: u64) {
        let seq = self.search_gen.fetch_add(1, Ordering::SeqCst) + 1;
        self.search_seq = seq;
        let query = q.trim().to_string();
        if query.is_empty() {
            self.results.clear();
            if self.concat == ConcatState::Loading {
                self.concat = ConcatState::Ready;
            }
            return;
        }
        self.concat = ConcatState::Loading;
        let generation = Arc::clone(&self.search_gen);
        crate::host::spawn_long(
            move || {
                let step = std::time::Duration::from_millis(40);
                let mut left = delay_ms;
                while left > 0 {
                    std::thread::sleep(step);
                    left = left.saturating_sub(40);
                    if generation.load(Ordering::SeqCst) != seq {
                        return Ok(Vec::new());
                    }
                }
                sounds::bank::search(&query)
            },
            move |studio, _, _, result| {
                studio.handle(Msg::Sounds(SoundsMsg::Results(seq, result)));
            },
        );
    }

    /// The built-in music library's shelves, in the sidebar's order.
    pub fn music_categories(&self) -> Vec<SharedString> {
        MUSIC_SHELVES
            .iter()
            .map(|name| SharedString::from(*name))
            .collect()
    }

    /// How many sounds sit on each of those shelves.
    pub fn music_counts(&self) -> Vec<i32> {
        MUSIC_SHELVES
            .iter()
            .map(|name| {
                self.catalogue
                    .sounds
                    .iter()
                    .filter(|s| s.category.eq_ignore_ascii_case("music") && s.subcategory == *name)
                    .count() as i32
            })
            .collect()
    }

    /// The Concat shelf's rows, narrowed to the category or music shelf
    /// picked, with the online search's fresh results appended so a search
    /// answers in one list, whether or not anything local matched.
    pub fn concat_rows(&self) -> Vec<SoundCardData> {
        let shelf = self
            .category
            .checked_sub(MUSIC_BASE)
            .and_then(|index| MUSIC_SHELVES.get(index))
            .map(|name| name.to_lowercase());
        let category = if self.category >= MUSIC_BASE {
            None
        } else {
            self.category
                .checked_sub(1)
                .and_then(|row| CATEGORIES.get(row))
        };
        let online_only = self.category == 8;
        let saved_only = self.category == 7;
        // Shelf 9 is the built-in music library on its own, without the
        // older offline Music pack.
        let builtin_only = self.category == 9;
        let Some(dirs) = self.dirs.as_ref() else {
            return Vec::new();
        };
        let card = |sound: &sounds::Listed| -> SoundCardData {
            let id = format!("{CONCAT}{}", sound.id);
            let progress = self.fetching.get(&id).map_or(-1.0, |(done, _)| *done);
            let detail = if !sound.subcategory.is_empty() {
                if sound.bpm > 0 {
                    format!("{} · {} BPM", sound.subcategory, sound.bpm)
                } else {
                    sound.subcategory.clone()
                }
            } else if sound.category == "Online" {
                format!(
                    "{} · {} · {}",
                    online_source(sound),
                    sound.license,
                    sound.author
                )
            } else {
                format!(
                    "{} · {} · {}",
                    category_label(&sound.category),
                    sound.license,
                    sound.author
                )
            };
            SoundCardData {
                ready: sounds::cached_file(dirs, sound).is_file(),
                id: id.into(),
                name: sound.name.as_str().into(),
                duration: sound.duration as f32,
                wave: SharedString::new(),
                detail: detail.into(),
                removable: false,
                progress,
            }
        };
        let matches = |sound: &sounds::Listed| {
            self.query.is_empty()
                || format!(
                    "{} {} {} {} {} {}",
                    sound.name,
                    sound.author,
                    sound.category,
                    sound.subcategory,
                    category_label(&sound.category),
                    sound.bpm
                )
                .to_lowercase()
                .contains(&self.query)
        };
        let mut rows = Vec::new();
        let mut seen = HashSet::new();
        for sound in &self.catalogue.sounds {
            // SFX Kit has its own shelf and its own search; it must not slip
            // into "all offline", a category, or the music shelves.
            if sound.is_sfx_kit() {
                continue;
            }
            let online = sound.category == "Online";
            let include = if online_only {
                self.results.contains(&sound.id)
            } else if saved_only {
                online && sounds::cached_file(dirs, sound).is_file()
            } else if online {
                // Online rows are appended below, once the local ones are in,
                // so a search reads local first and web second.
                false
            } else if let Some(wanted) = shelf.as_deref() {
                sound.category.eq_ignore_ascii_case("music")
                    && sound.subcategory.to_lowercase() == wanted
                    && matches(sound)
            } else if builtin_only {
                sound.category.eq_ignore_ascii_case("music")
                    && !sound.subcategory.is_empty()
                    && matches(sound)
            } else {
                category.is_none_or(|wanted| sound.category.eq_ignore_ascii_case(wanted))
                    && matches(sound)
            };
            if include {
                seen.insert(sound.id.clone());
                rows.push(card(sound));
            }
        }
        if !online_only && !saved_only && !self.results.is_empty() {
            for sound in &self.catalogue.sounds {
                if sound.category == "Online"
                    && self.results.contains(&sound.id)
                    && !seen.contains(&sound.id)
                {
                    rows.push(card(sound));
                }
            }
        }
        rows
    }

    /// How many SFX Kit sounds sit in each of the kit's 28 shelves, in the
    /// sidebar's order. Counts ignore the search box, as category counts
    /// elsewhere do; the rows themselves are what the search narrows. Empty
    /// when the bank beside the app holds no kit sounds at all.
    pub fn sfx_counts(&self) -> Vec<i32> {
        if !self.has_sfx_kit() {
            return Vec::new();
        }
        SFX_SHELVES
            .iter()
            .map(|(id, _)| {
                self.catalogue
                    .sounds
                    .iter()
                    .filter(|s| s.is_sfx_kit() && s.subcategory == *id)
                    .count() as i32
            })
            .collect()
    }

    /// The SFX Kit's shelves by their Chinese names: what the sidebar's rows
    /// show, after "全部 SFX". Empty when the bank holds no kit sounds, which
    /// the page reads as "not installed".
    pub fn sfx_categories(&self) -> Vec<SharedString> {
        if !self.has_sfx_kit() {
            return Vec::new();
        }
        SFX_SHELVES
            .iter()
            .map(|(_, name)| SharedString::from(*name))
            .collect()
    }

    /// Whether the catalogue beside the app ships any SFX Kit sound.
    fn has_sfx_kit(&self) -> bool {
        self.catalogue.sounds.iter().any(|s| s.is_sfx_kit())
    }

    /// How far before the moment it should meet this card's sound starts.
    /// Only the SFX Kit ships a sync point; every other card is zero.
    pub fn sync_offset(&self, card: &str) -> f64 {
        self.listed(card).map_or(0.0, |sound| sound.sync_offset())
    }

    /// The SFX Kit's cards: the whole kit, or the shelf picked, narrowed by
    /// the SFX search box (Chinese names, English names, Chinese keywords and
    /// English tags). Each card reads "类别 · 同步点 0.09s（运动峰值）", or
    /// its category alone for a sound without a sync point.
    pub fn sfx_rows(&self) -> Vec<SoundCardData> {
        let Some(dirs) = self.dirs.as_ref() else {
            return Vec::new();
        };
        let wanted = self
            .sfx_category
            .checked_sub(1)
            .and_then(|index| SFX_SHELVES.get(index))
            .map(|(id, _)| *id);
        self.catalogue
            .sounds
            .iter()
            .filter(|sound| sound.is_sfx_kit())
            .filter(|sound| wanted.is_none_or(|id| sound.subcategory == id))
            .filter(|sound| self.sfx_query.is_empty() || sound.matches_words(&self.sfx_query))
            .map(|sound| {
                let id = format!("{CONCAT}{}", sound.id);
                let progress = self.fetching.get(&id).map_or(-1.0, |(done, _)| *done);
                let shelf = sfx_shelf_label(&sound.subcategory);
                let meets = meets_label(&sound.sync_meets);
                let detail = if meets.is_empty() {
                    shelf.to_owned()
                } else {
                    format!("{shelf} · 同步点 {:.2}s（{meets}）", sound.sync_offset())
                };
                SoundCardData {
                    ready: sounds::cached_file(dirs, sound).is_file(),
                    id: id.into(),
                    name: sound.name.as_str().into(),
                    duration: sound.duration as f32,
                    wave: SharedString::new(),
                    detail: detail.into(),
                    removable: false,
                    progress,
                }
            })
            .collect()
    }

    /// The Mine shelf's cards.
    pub fn mine(&self) -> Vec<SoundCardData> {
        self.library
            .sounds
            .iter()
            .map(|sound| {
                let card = format!("{MINE}{}", sound.id);
                SoundCardData {
                    wave: self.wave(&card, &sound.bars),
                    id: card.into(),
                    name: sound.name.as_str().into(),
                    duration: sound.duration as f32,
                    detail: SharedString::new(),
                    removable: true,
                    ready: true,
                    progress: -1.0,
                }
            })
            .collect()
    }

    /// The envelope of a card, drawn once.
    fn wave(&self, card: &str, bars: &[f32]) -> SharedString {
        if bars.is_empty() {
            return SharedString::new();
        }
        self.waves
            .borrow_mut()
            .entry(card.to_owned())
            .or_insert_with(|| crate::format::bars_path(bars, 0.7).into())
            .clone()
    }
}

/// Which online engine a result came from, as the cards name it. Rows
/// cached under the earlier search carry a bare number and were Freesound's.
fn online_source(sound: &sounds::Listed) -> &'static str {
    if sound.id.starts_with("online-fma-") {
        "Free Music Archive"
    } else {
        "Freesound CC0"
    }
}

/// The Chinese name of an SFX Kit shelf, from the kit's category id. Falls
/// back to the id itself for a category this build does not know, so a newer
/// kit still lists its sounds.
pub fn sfx_shelf_label(id: &str) -> &str {
    SFX_SHELVES
        .iter()
        .find(|(shelf, _)| *shelf == id)
        .map_or(id, |(_, name)| *name)
}

/// What kind of moment an SFX Kit sync point meets, in the card's words.
fn meets_label(meets: &str) -> &str {
    match meets {
        "instant" => "瞬间",
        "action-start" => "动作起始",
        "move-peak" => "运动峰值",
        "arrival" => "抵达",
        "release" => "释放",
        _ => "",
    }
}

/// A category as the interface says it: one of the five in its language,
/// or the manifest's own word.
pub fn category_label(category: &str) -> String {
    match category.to_ascii_lowercase().as_str() {
        "online" => "在线搜索".into(),
        "foley" => "现场拟音".into(),
        "whoosh" => "转场".into(),
        "impact" => t("sounds.catImpact"),
        "riser" => t("sounds.catRiser"),
        "ambience" => t("sounds.catAmbience"),
        "music" => t("sounds.catMusic"),
        "sfx kit" => sounds::SFX_KIT_CATEGORY.into(),
        _ => category.to_owned(),
    }
}

/// Where a sound starts so that its sync point meets `moment`. With `align`
/// the start moves back by `offset` (the sound's own `sync_at`), never before
/// zero: a sync point that would fall before the timeline's start is laid at
/// zero instead, as the SFX Kit's guide says. Without it the sound starts
/// exactly at `moment`.
pub(crate) fn sync_start(moment: f64, offset: f64, align: bool) -> f64 {
    let moment = moment.max(0.0);
    if align {
        (moment - offset.max(0.0)).max(0.0)
    } else {
        moment
    }
}

/// A file's name, for a notice.
fn display_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

impl Studio {
    /// The Voices shelf: the user's saved clones, the speakers of the voice
    /// models on disk, and the styles; and whether any model is on disk.
    pub fn voice_cards(
        &self,
    ) -> (
        Vec<VoiceCardData>,
        Vec<VoiceCardData>,
        Vec<VoiceCardData>,
        bool,
    ) {
        use crate::panes::speech::{STYLES, letter_avatar, voice_names};
        let saved = self
            .speech
            .saved
            .iter()
            .map(|voice| VoiceCardData {
                id: format!("saved-{}", voice.id).into(),
                name: voice.name.as_str().into(),
                // The line the user wrote about it, or what it is.
                detail: voice
                    .description
                    .clone()
                    .unwrap_or_else(|| t("speech.savedVoice"))
                    .into(),
                avatar: self.speech.saved_avatar(voice),
                removable: true,
            })
            .collect();
        let models = crate::panes::settings::installed(&self.settings.voices);
        let families: Vec<_> = models
            .iter()
            .map(|model| concat_speech::tts::family_of(&model.id))
            .collect();
        let builtin = self
            .speech
            .speakers
            .iter()
            .filter(|speaker| {
                families.contains(&speaker.family) && !concat_speech::tts::is_clone(speaker.id)
            })
            .map(|speaker| (speaker, voice_names(&speaker.name)))
            // One card a reader: the quick voice reads each of its four in
            // every language it has, and the studio voice the same four again. The
            // first is the quick voice's, in English.
            .filter({
                let mut seen = std::collections::HashSet::new();
                move |(_, (name, _))| seen.insert(name.clone())
            })
            .map(|(speaker, (name, detail))| VoiceCardData {
                id: format!("builtin-{}", speaker.id).into(),
                avatar: letter_avatar(&name),
                name: name.into(),
                detail: detail.into(),
                removable: false,
            })
            .collect();
        let catalogue = concat_effects::Catalogue::builtin();
        let styles = STYLES
            .iter()
            .enumerate()
            .map(|(row, style)| {
                let name = (style.name)();
                let effects: Vec<String> = style
                    .effects
                    .iter()
                    .filter_map(|id| catalogue.get(id))
                    .map(|package| package.manifest.effect.name.clone())
                    .collect();
                VoiceCardData {
                    id: format!("style-{row}").into(),
                    avatar: letter_avatar(&name),
                    name: name.into(),
                    detail: effects.join(" + ").into(),
                    removable: false,
                }
            })
            .collect();
        (saved, builtin, styles, !models.is_empty())
    }

    /// A card on the Voices shelf clicked: Text to speech on it.
    pub fn open_voice(&mut self, card: &str) {
        use crate::panes::speech::{SpeechMsg, VoiceChoice};
        let choice = if let Some(id) = card.strip_prefix("saved-") {
            VoiceChoice::Saved(id.to_owned())
        } else if let Some(id) = card.strip_prefix("builtin-").and_then(|id| id.parse().ok()) {
            VoiceChoice::Builtin(id)
        } else if let Some(row) = card.strip_prefix("style-").and_then(|row| row.parse().ok()) {
            VoiceChoice::Style(row)
        } else {
            return;
        };
        self.handle(Msg::Speech(SpeechMsg::OpenWith(choice)));
    }

    /// A saved voice's bin on the Voices shelf.
    pub fn forget_voice(&mut self, card: &str) {
        if let Some(id) = card.strip_prefix("saved-") {
            self.handle(Msg::Speech(crate::panes::speech::SpeechMsg::ForgetVoice(
                id.to_owned(),
            )));
        }
    }

    /// What a `sound:` payload's card is, for the drop's plan: its name
    /// and length.
    pub fn sound_summary(&self, card: &str) -> Option<(String, f64)> {
        self.sounds.summary(card)
    }

    /// How far before the moment it should meet a sound of this card starts:
    /// its SFX Kit sync point while sync-point placement is on, zero for
    /// every other card and when the switch is off.
    pub fn sound_sync_offset(&self, card: &str) -> f64 {
        if !self.sounds.sync_place {
            return 0.0;
        }
        self.sounds.sync_offset(card)
    }

    /// A card dropped on a lane, or added at the playhead: see
    /// [`Studio::place_sound`].
    pub fn place_card(&mut self, card: &str, track_id: Option<String>, start: f64) {
        if let Some((name, path)) = self.sounds.file_of(card) {
            self.place_sound(&name, &path, track_id, start);
        } else {
            // One of Concat's not downloaded yet: it lands where it was
            // dropped once it is in.
            self.sounds.fetch(card, Then::Place(track_id, start));
        }
    }

    /// Lays a library sound on the timeline: copied into the project's
    /// folder and imported into the bin first - once; a second use finds
    /// the copy already there - then cut onto `track_id` at `start`, or at
    /// `start` on the first lane with room. Selects what it made.
    pub fn place_sound(&mut self, name: &str, path: &Path, track_id: Option<String>, start: f64) {
        let media = match self.adopt_sound(name, path) {
            Ok(id) => id,
            Err(error) => {
                self.notify(&error, true);
                return;
            }
        };
        // Onto the timeline: the monitor and the speakers go back to it.
        self.close_source();
        let start = crate::doc_view::tick(start);
        let lane = track_id.as_deref().and_then(crate::doc_view::parse);
        let created = match lane {
            Some(lane) => self.apply_making(Command::AddClip {
                media,
                lane,
                start,
                ripple: true,
            }),
            None => self.apply_making(Command::AddClipAtFirstFree { media, start }),
        };
        if let Some(id) = created {
            self.selection = vec![id];
        }
    }

    /// One automatic pass of SFX Kit sounds: reads the showing timeline for
    /// cuts, transitions, titles, shapes, overlays, logos and keyframed
    /// zooms, picks a kit sound for each from the catalogue's own metadata,
    /// and lays them on lanes of their own below everything with the kit's
    /// `under_voiceover_db` under speech. A second pass replaces what the
    /// first laid. Answers with the one-line summary and shows it.
    pub fn auto_sfx(
        &mut self,
        style: Option<concat_host::autosfx::Style>,
        max_count: Option<usize>,
    ) -> Result<String, String> {
        use concat_host::autosfx::{self, AUTO_SFX_NAME_PREFIX, Options};
        let doc = self.committed().clone();
        let Some(sequence) = crate::doc_view::showing(&doc) else {
            let message = "请先打开一个项目，并切到要配音效的时间线。".to_owned();
            self.notify(&message, true);
            return Err(message);
        };
        let options = Options {
            style: style.unwrap_or_default(),
            max_count,
            ..Options::default()
        };
        let plan = autosfx::plan(&doc, sequence, &self.sounds.catalogue, &options);
        if plan.placements.is_empty() {
            let message = plan.summary();
            self.notify(&message, true);
            return Err(message);
        }
        let summary = plan.summary();

        // Take the last pass's clips away, and the lanes they alone held.
        let old: Vec<ItemId> = crate::doc_view::items_of(&doc, sequence)
            .into_iter()
            .filter(|(_, item)| item.name.starts_with(AUTO_SFX_NAME_PREFIX))
            .map(|(id, _)| id)
            .collect();
        if !old.is_empty() {
            let old_lanes: HashSet<LaneId> = old
                .iter()
                .filter_map(|id| doc.items.get(*id).map(|item| item.lane))
                .collect();
            self.apply(Command::RemoveClips {
                items: old,
                ripple: false,
            });
            for lane in old_lanes {
                let now = self.committed();
                let empty = now.items.index().on_lane(lane).next().is_none();
                let alone = now.lanes.index().of(sequence).count() > 1;
                if empty && alone {
                    self.apply(Command::RemoveTrack { lane });
                }
            }
        }

        // Resolve each sound to its file in the bank; skip any that is gone.
        let mut missing = 0usize;
        let mut work: Vec<(concat_host::autosfx::Placement, String, PathBuf)> = Vec::new();
        for placement in plan.placements {
            match self
                .sounds
                .file_of(&format!("concat-{}", placement.sound_id))
            {
                Some((name, path)) if path.is_file() => work.push((placement, name, path)),
                _ => missing += 1,
            }
        }
        if work.is_empty() {
            let message = "SFX Kit 音效文件不在本机：请先在 audio-bank 导入 SFX Kit。".to_owned();
            self.notify(&message, true);
            return Err(message);
        }

        // Lanes of their own at the bottom of the stack: first fit over the
        // sounds that overlap in time.
        let mut lane_ends: Vec<f64> = Vec::new();
        let mut assignment: Vec<usize> = Vec::with_capacity(work.len());
        for (placement, _, _) in &work {
            let end = placement.start + placement.duration.max(0.0);
            let slot = lane_ends.iter().position(|last| *last <= placement.start + 0.001);
            match slot {
                Some(i) => {
                    lane_ends[i] = end;
                    assignment.push(i);
                }
                None => {
                    lane_ends.push(end);
                    assignment.push(lane_ends.len() - 1);
                }
            }
        }
        let mut lanes: Vec<LaneId> = Vec::new();
        for _ in 0..lane_ends.len() {
            let Some(lane) = self
                .apply(Command::AddTrack { bottom: true })
                .and_then(|id| id.typed::<LaneId>())
            else {
                break;
            };
            lanes.push(lane);
        }
        if lanes.len() < lane_ends.len() {
            let message = "无法新建音效轨道。".to_owned();
            self.notify(&message, true);
            return Err(message);
        }

        let mut made: Vec<ItemId> = Vec::new();
        let mut selected: Vec<String> = Vec::new();
        let mut first_error: Option<String> = None;
        for ((placement, name, path), slot) in work.iter().zip(assignment.iter()) {
            let lane = lanes[*slot];
            let media = match self.adopt_sound(name, path) {
                Ok(id) => id,
                Err(error) => {
                    missing += 1;
                    first_error.get_or_insert(error);
                    continue;
                }
            };
            let Some(created) = self.apply_making(Command::AddClip {
                media,
                lane,
                start: crate::doc_view::tick(placement.start),
                ripple: false,
            }) else {
                continue;
            };
            let Some(item) = crate::doc_view::parse::<ItemId>(&created) else {
                continue;
            };
            let volume = if placement.gain_db < -0.01 {
                Some(10f64.powf(placement.gain_db / 20.0))
            } else {
                None
            };
            self.apply(Command::UpdateClip {
                item,
                patch: concat_doc::commands::ItemPatch {
                    name: Some(format!("{AUTO_SFX_NAME_PREFIX}{name}")),
                    volume,
                    ..Default::default()
                },
            });
            made.push(item);
            selected.push(created);
        }
        if made.is_empty() {
            let message = first_error
                .unwrap_or_else(|| "没有音效放下：时间线上没有可用的落点。".to_owned());
            self.notify(&message, true);
            return Err(message);
        }
        if made.len() > 1 {
            self.apply(Command::GroupClips { items: made });
        }
        self.selection = selected;
        self.close_source();
        let mut message = summary;
        if missing > 0 {
            message.push_str(&format!("；{missing} 个音效缺失或无法导入，已跳过"));
        }
        self.notify(&message, missing > 0);
        Ok(message)
    }

    /// The bin's id for a library sound in this project: its copy in the
    /// project's `audio` folder, made and imported when it is not there
    /// yet. A file of that name that is not this sound - another size -
    /// leaves it alone and the copy takes a numbered name.
    fn adopt_sound(&mut self, name: &str, path: &Path) -> Result<MediaId, String> {
        let project = self
            .session
            .as_ref()
            .map(|session| PathBuf::from(session.path()))
            .ok_or_else(|| t("sounds.openProjectFirst"))?;
        let folder = project.join("audio");
        let size = std::fs::metadata(path)
            .map_err(|error| format!("{}: {error}", path.display()))?
            .len();
        let stem = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_else(|| name.to_owned());
        let extension = path
            .extension()
            .map(|extension| format!(".{}", extension.to_string_lossy()))
            .unwrap_or_default();
        let mut target = folder.join(format!("{stem}{extension}"));
        let mut n = 2;
        while target.exists()
            && std::fs::metadata(&target).map(|meta| meta.len()).ok() != Some(size)
        {
            target = folder.join(format!("{stem} {n}{extension}"));
            n += 1;
        }
        let target_text = target.to_string_lossy().into_owned();
        let in_bin = |studio: &Studio| {
            crate::doc_view::bin(studio.committed())
                .find(|(_, media)| media.path == target_text)
                .map(|(id, _)| id)
        };
        if let Some(id) = in_bin(self) {
            return Ok(id);
        }
        if !target.exists() {
            std::fs::create_dir_all(&folder)
                .and_then(|()| std::fs::copy(path, &target).map(drop))
                .map_err(|error| tf("sounds.couldNotCopy", &[&name, &error]))?;
        }
        let summary = concat_host::media::probe(&target_text)?;
        let mut media = summary.to_new_media();
        media.name = format!("{name}{extension}");
        let created = self.apply(Command::AddMedia { media });
        created
            .and_then(|id| id.typed::<MediaId>())
            .or_else(|| in_bin(self))
            .ok_or_else(|| tf("sounds.couldNotCopy", &[&name, &"?"]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalogue() -> Catalogue {
        let digest = "c".repeat(64);
        let json = format!(
            r#"{{"version":1,"sounds":[
                {{"id":"pack-sfx-whoosh-fast-hard","name":"呼啸·快速·硬朗","name_en":"Whoosh, fast and hard","category":"SFX Kit","subcategory":"whooshes","file":"sfx-whoosh-fast-hard.wav","duration":0.2515,"license":"CC0-1.0","sha256":"{digest}","tags":["whoosh","呼啸转场","转场"],"sync_at":0.092,"sync_meets":"move-peak"}},
                {{"id":"pack-sfx-whoosh-slow-soft","name":"呼啸·慢速·轻柔","name_en":"Whoosh, slow and soft","category":"SFX Kit","subcategory":"whooshes","file":"sfx-whoosh-slow-soft.wav","duration":0.9,"license":"CC0-1.0","sha256":"{digest}","tags":["whoosh","呼啸转场"],"sync_at":0.4,"sync_meets":"move-peak"}},
                {{"id":"pack-sfx-keyboard-letter-firm","name":"字母键·干脆","name_en":"Letter key, firm","category":"SFX Kit","subcategory":"keyboard","file":"sfx-keyboard-letter-firm.wav","duration":0.1,"license":"CC0-1.0","sha256":"{digest}","tags":["keyboard","键盘","打字"],"sync_at":0.009,"sync_meets":"instant"}},
                {{"id":"pack-music-01-hot-beat-01","name":"暗夜变装","category":"Music","subcategory":"热门卡点","file":"m-01.mp3","duration":30.0,"license":"CC0-1.0","sha256":"{digest}"}}
            ]}}"#
        );
        Catalogue::parse(json.as_bytes()).expect("parses")
    }

    fn pane() -> SoundsPane {
        let dir = std::env::temp_dir().join(format!("concat-sfx-pane-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dirs = concat_host::AppDirs::under(&dir);
        let mut pane = SoundsPane::open(&dirs);
        pane.catalogue = catalogue();
        pane
    }

    /// The SFX shelf lists the kit and nothing else: 28 shelves in the
    /// catalogue's order with their counts, then the shelf picked, then the
    /// search words over Chinese names, Chinese keywords and English names.
    #[test]
    fn the_sfx_shelf_lists_the_kit_by_shelf_and_by_words() {
        let mut pane = pane();
        let all = pane.sfx_rows();
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].id.as_str(), "concat-pack-sfx-whoosh-fast-hard");
        assert!(all[0].detail.contains("呼啸转场"), "{}", all[0].detail);
        assert!(all[0].detail.contains("同步点 0.09s"), "{}", all[0].detail);
        assert!(all[0].detail.contains("运动峰值"), "{}", all[0].detail);
        assert!(!all[0].ready, "the staged bank is not beside the test exe");

        let counts = pane.sfx_counts();
        assert_eq!(counts.len(), 28);
        assert_eq!(counts[0], 2, "whooshes");
        assert_eq!(counts[13], 1, "keyboard");
        assert_eq!(counts.iter().sum::<i32>(), 3, "music is not counted");
        let names = pane.sfx_categories();
        assert_eq!(names.len(), 28);
        assert_eq!(names[0].as_str(), "呼啸转场");
        assert_eq!(names[13].as_str(), "键盘输入");

        pane.sfx_category = 14;
        let keyboard = pane.sfx_rows();
        assert_eq!(keyboard.len(), 1);
        assert_eq!(keyboard[0].name.as_str(), "字母键·干脆");
        assert!(keyboard[0].detail.contains("瞬间"), "{}", keyboard[0].detail);

        pane.sfx_category = 1;
        assert_eq!(pane.sfx_rows().len(), 2);
        pane.sfx_query = "呼啸".into();
        assert_eq!(pane.sfx_rows().len(), 2);
        pane.sfx_query = "键盘".into();
        assert_eq!(pane.sfx_rows().len(), 0, "search stays inside the shelf picked");
        pane.sfx_category = 0;
        assert_eq!(pane.sfx_rows().len(), 1);
        pane.sfx_query = "letter key".into();
        assert_eq!(pane.sfx_rows().len(), 1, "the English name still matches");
        pane.sfx_query = "zzz".into();
        assert!(pane.sfx_rows().is_empty());
    }

    /// The old shelf leaves the kit out of "all offline" and the categories,
    /// so the kit's 320 rows show only under its own shelf.
    #[test]
    fn the_old_shelf_leaves_the_kit_out() {
        let pane = pane();
        let rows = pane.concat_rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name.as_str(), "暗夜变装");
        assert_eq!(category_label("SFX Kit"), "SFX Kit");
        assert_eq!(sfx_shelf_label("data"), "数据");
        assert_eq!(sfx_shelf_label("something-new"), "something-new");
    }

    /// Placement moves a card's start back by its sync point only while the
    /// switch is on, and never before the timeline's zero.
    #[test]
    fn sync_placement_starts_a_sound_early_but_never_before_zero() {
        assert_eq!(sync_start(5.0, 0.25, true), 4.75);
        assert_eq!(sync_start(0.1, 0.25, true), 0.0);
        assert_eq!(sync_start(5.0, 0.25, false), 5.0, "off: start where told");
        assert_eq!(sync_start(5.0, 0.0, true), 5.0, "no sync point: start where told");
        assert_eq!(sync_start(-1.0, 0.25, true), 0.0);

        let pane = pane();
        assert!(pane.sync_place, "on by default");
        assert!((pane.sync_offset("concat-pack-sfx-whoosh-fast-hard") - 0.092).abs() < 1e-9);
        assert_eq!(pane.sync_offset("concat-pack-sfx-whoosh-slow-soft"), 0.4);
        assert_eq!(pane.sync_offset("concat-pack-music-01-hot-beat-01"), 0.0);
        assert_eq!(pane.sync_offset("mine-abc"), 0.0);
    }
}
