// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! The captions sheet: the tray's Captions tool, as a form and then as a
//! progress report.
//!
//! One switch says what it captions: "Use Sample Voice", on, takes
//! the words from the timeline's sound; off, from a script typed in it.
//! It opens on whenever a clip on the timeline has sound. What is heard is
//! every clip with sound, one after another in the order they play, or one
//! of them, chosen in the sheet: the one clip when a clip with sound is
//! selected or a clip's menu opened the sheet on it, every clip otherwise,
//! since a finished edit is a dozen pieces and nobody means the first.
//! Either way the captions land together on one lane, one undo step.
//! The transcriber runs on a worker and reports as
//! [`CaptionsMsg::Progress`], ending as [`CaptionsMsg::Finished`].
//!
//! The sheet also reads a SubRip file in as captions, with the same look,
//! and writes the timeline's captions out as one.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use concat_core::Halt;
use concat_doc::commands::{CaptionEdit, Command, Cue};
use concat_doc::model::{CaptionLook, Color, Content, ItemId, LaneId, Title, WordLook};
use concat_host::captions::{
    CAPTION_OFFSETS, CAPTION_SIZES, CaptionRow, Heard, HeardWord, caption_rows, heard_cues,
    place_captions,
};

use crate::doc_view::{self, Kind};
use crate::panes::caption_tools;
use crate::srt;
use concat_host::caption_styles::CaptionPackage;
use concat_host::captions::{Layout, LayoutChange};
use concat_speech::JobStage;
use concat_speech::transcribe::Segment;
use concat_speech::words::captions;

use crate::host::{on_ui_in_project, spawn_long_in_project};
use crate::i18n::{t, tf};
use crate::panes::Msg;
use crate::panes::pace::{Pace, Stage, Timings};
use crate::panes::settings::installed;
use crate::prefs::{KeywordLookPref, Preferences, SavedKeywordLook};
use crate::studio::Studio;
use crate::ui::{CaptionRowData, CaptionsSheetData, FillerChip, KeywordChip, KeywordLookSwatch};

/// A rough speaking rate, for a script's timing and the speech sheet's
/// estimate.
pub const CHARS_PER_SECOND: f32 = 14.0;

/// Which caption lanes the list shows: every lane, the originals' lane,
/// or the translations' lane.
const LANE_ALL: usize = 0;
const LANE_SOURCE: usize = 1;
const LANE_TRANSLATION: usize = 2;

/// The keyword looks the caption list offers, in the order its panel
/// lists them: what a word marked as a keyword is drawn in.
pub fn keyword_look(index: usize) -> WordLook {
    let gold = Color::rgb(0xff, 0xd6, 0x0a);
    let red = Color::rgb(0xff, 0x45, 0x3a);
    let blue = Color::rgb(0x0a, 0x84, 0xff);
    let ink = Color::rgb(0x11, 0x11, 0x11);
    match index {
        1 => WordLook {
            color: Some(red),
            font_weight: Some(800.0),
            ..WordLook::default()
        },
        2 => WordLook {
            color: Some(ink),
            plate: Some(gold),
            ..WordLook::default()
        },
        3 => WordLook {
            color: Some(ink),
            plate: Some(gold),
            scale: Some(1.15),
            ..WordLook::default()
        },
        4 => WordLook {
            color: Some(blue),
            font_weight: Some(800.0),
            ..WordLook::default()
        },
        // 5: the caption's own look, as it was before any keyword was
        // marked.
        5 => WordLook::default(),
        _ => WordLook {
            color: Some(gold),
            font_weight: Some(800.0),
            ..WordLook::default()
        },
    }
}

/// The look index the panel's custom keyword look sits at, after the six
/// built-ins [`keyword_look`] numbers.
pub const CUSTOM_KEYWORD_LOOK: usize = 6;
/// Where the keyword looks saved by name start in the panel's list.
pub const SAVED_KEYWORD_LOOK_BASE: usize = 7;

impl KeywordLookPref {
    /// The look a marked keyword is drawn in.
    fn to_word_look(&self) -> WordLook {
        WordLook {
            color: doc_view::parse_hex(&self.color),
            plate: doc_view::parse_hex(&self.plate),
            scale: (self.scale > 1.001).then_some(self.scale),
            font_weight: self.bold.then_some(800.0),
            ..WordLook::default()
        }
    }
}

/// The look the panel's look `index` wears: the six built-ins as
/// [`keyword_look`] numbers them, [`CUSTOM_KEYWORD_LOOK`] the custom one
/// and [`SAVED_KEYWORD_LOOK_BASE`] and up the ones saved by name, oldest
/// first.
pub fn keyword_look_at(prefs: &Preferences, index: usize) -> WordLook {
    match index {
        CUSTOM_KEYWORD_LOOK => prefs.keyword_look_custom.to_word_look(),
        n if n >= SAVED_KEYWORD_LOOK_BASE => prefs
            .keyword_look_saved
            .get(n - SAVED_KEYWORD_LOOK_BASE)
            .map(|saved| saved.look.to_word_look())
            .unwrap_or_else(|| keyword_look(n)),
        n => keyword_look(n),
    }
}

/// One keyword look as the panel's swatch draws it.
fn keyword_swatch(look: &WordLook, name: &str) -> KeywordLookSwatch {
    let ink = look
        .color
        .map(doc_view::to_slint)
        .unwrap_or_else(|| doc_view::to_slint(Color::rgb(0xff, 0xd6, 0x0a)));
    let plate = look
        .plate
        .map(doc_view::to_slint)
        .unwrap_or_else(|| slint::Color::from_argb_u8(0, 0, 0, 0));
    KeywordLookSwatch {
        ink,
        plate,
        plain: false,
        heavy: look.font_weight.is_some_and(|weight| weight >= 600.0),
        big: look.scale.is_some_and(|scale| scale > 1.01),
        saved: !name.is_empty(),
        name: name.into(),
    }
}

/// Where `word` sits in `text` as character offsets, non-overlapping, with
/// ASCII case folded so a typed English word matches however it was said.
fn char_matches(text: &str, word: &str) -> Vec<(usize, usize)> {
    let hay: Vec<char> = text.chars().map(|c| c.to_ascii_lowercase()).collect();
    let needle: Vec<char> = word.chars().map(|c| c.to_ascii_lowercase()).collect();
    if needle.is_empty() || needle.len() > hay.len() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut at = 0;
    while at + needle.len() <= hay.len() {
        if hay[at..at + needle.len()] == needle[..] {
            out.push((at, at + needle.len()));
            at += needle.len();
        } else {
            at += 1;
        }
    }
    out
}

/// The byte offset of the character `chars` along `text`, which is where
/// a text field's caret and selection are counted from.
fn byte_at(text: &str, chars: usize) -> i32 {
    text.char_indices()
        .nth(chars)
        .map(|(byte, _)| byte as i32)
        .unwrap_or(text.len() as i32)
}

/// What the caption list's tools show, as the window draws it.
pub struct CaptionTools {
    /// How many the find bar's words match, and which one it is on.
    pub match_count: i32,
    pub match_index: i32,
    /// The row the match is in, and the bytes of it in the row's words;
    /// -1 for no row.
    pub match_row: i32,
    pub match_from: i32,
    pub match_to: i32,
    /// Bumped with every step, so the row takes the match in.
    pub find_revision: i32,
    /// The row last brought into view, and how many times one was.
    pub reveal_row: i32,
    pub reveal_revision: i32,
    /// The row the caret is to be put in after a split, a join or a new
    /// caption, where in its bytes, whether its words are all selected to
    /// type over, and how many times the list was asked.
    pub focus_row: i32,
    pub focus_caret: i32,
    pub focus_select_all: bool,
    pub focus_revision: i32,
    /// The keywords marked, each with how many of it there are and the
    /// first row it is in.
    pub keywords: Vec<KeywordChip>,
    /// Which look the captions' lane wears: the six built-ins, the custom
    /// one or one saved by name; see [`keyword_look_at`].
    pub keyword_look: i32,
    /// The keyword looks the panel offers, as its swatches draw them: the
    /// six built-ins, the custom one and the ones saved by name.
    pub keyword_looks: Vec<KeywordLookSwatch>,
    /// The custom look being edited: its fill and plate as `#rrggbb`
    /// (empty plate for none), the size and whether the word is bold.
    pub keyword_custom_color: slint::SharedString,
    pub keyword_custom_plate: slint::SharedString,
    pub keyword_custom_scale: f32,
    pub keyword_custom_bold: bool,
    /// The fillers found, each with how many of it there are and whether
    /// it is to be taken out.
    pub fillers: Vec<FillerChip>,
    /// How many fillers are to be taken out, and in how many captions.
    pub filler_total: i32,
    pub filler_rows: i32,
    /// The captions have a translation lane beside them.
    pub has_translation: bool,
    /// Which lanes the list shows: see [`LANE_ALL`].
    pub lane: i32,
    /// The languages the bilingual captions are made in, each in its own
    /// tongue, as the picker lists them.
    pub languages: Vec<slint::SharedString>,
    /// A translation is being made, what it says, and why the last one
    /// failed when it did.
    pub translating: bool,
    pub translate_stage: slint::SharedString,
    pub translate_message: slint::SharedString,
}

/// Everything that can happen to the captions sheet.
#[derive(Clone, Debug)]
pub enum CaptionsMsg {
    /// The tray's Captions tool: the selected clip's voice when it has
    /// sound, the script otherwise.
    Open,
    /// A clip's menu: the sheet on that clip's voice.
    OpenOnClip(String),
    Close,
    /// The library's Captions page came into view, or left it: a desk's
    /// home for what the phone's sheet shows.
    Shown(bool),
    /// The "Use Sample Voice" switch.
    VoiceToggled(bool),
    /// Row in the list of clips with sound.
    SourceChanged(i32),
    TextEdited(String),
    ModelChanged(i32),
    /// Row in the language list: 0 is "Auto-detect", then
    /// [`concat_speech::transcribe::LANGUAGES`] in its order.
    LanguageChanged(i32),
    /// Row in the words-on-screen choice: see [`CaptionsPane::split`].
    SplitChanged(i32),
    /// Run the pass the sheet describes.
    Begin,
    Cancel,
    /// The transcriber's worker reporting the stage it is in.
    Progress(JobStage),
    /// The transcriber's worker is done: what was said, or why not.
    Finished(Result<Vec<Segment>, Halt>),
    /// Asks for a SubRip file to read in.
    ImportSrt,
    /// The SubRip file chosen: its cues as captions.
    ImportSrtFrom(PathBuf),
    /// Asks where to write the captions as SubRip.
    ExportSrt,
    /// Where they go.
    ExportSrtTo(PathBuf),
    /// A row of the caption list clicked: with `range`, every row from the
    /// last one clicked; with `toggle`, the row added or taken out.
    ListClicked {
        /// The row.
        index: usize,
        /// Shift was held.
        range: bool,
        /// Ctrl or Cmd was held.
        toggle: bool,
    },
    /// A row's words taken up to type in: the playhead to its start.
    ListFocused(usize),
    /// A caption's words, edited in its row.
    ListText {
        /// The caption.
        item: ItemId,
        /// Its words.
        text: String,
    },
    /// Find and replace over every caption.
    ListReplace {
        /// What to find.
        find: String,
        /// What to put in its place.
        with: String,
        /// Upper and lower case told apart.
        match_case: bool,
        /// Only whole words.
        whole_word: bool,
    },
    /// The row holding the caret cut in two at the caret, the caret a
    /// byte offset into its words; `text` is what the row's field holds,
    /// typed but not yet committed. A caret at the end puts a new caption
    /// after the row.
    ListSplit {
        /// The row.
        index: usize,
        /// The caret.
        caret: usize,
        /// The row's words as its field holds them.
        text: String,
    },
    /// The row at `index` joined onto the caption before it on its lane,
    /// the row's field text taken up first; the caret ends where the
    /// second caption's words start.
    ListJoinPrev {
        /// The row.
        index: usize,
        /// The row's words as its field holds them.
        text: String,
    },
    /// A new caption put after the row at `index`, on the same lane.
    ListAdd {
        /// The row.
        index: usize,
    },
    /// The caption at the row taken away.
    ListDeleteRow {
        /// The row.
        index: usize,
    },
    /// The selected captions joined, or the one holding the caret with the
    /// next.
    ListMerge {
        /// The row holding the caret, if one does.
        caret_row: Option<usize>,
    },
    /// The selected captions taken away.
    ListDelete,
    /// The selected captions moved by this many seconds.
    ListNudge(f64),
    /// Every row of the list chosen.
    ListSelectAll,
    /// Nothing in the list chosen.
    ListClearSelection,
    /// A caption's start and end set outright, in seconds.
    ListRetime {
        /// The caption.
        item: ItemId,
        /// Where it starts.
        start: f64,
        /// Where it ends.
        end: f64,
    },
    /// Long captions (the selected ones, or all when none are selected)
    /// broken into balanced lines no longer than this many characters.
    ListReflow {
        /// Most characters to a line.
        max_chars: usize,
    },
    /// The selected captions' look put back to the default, or every
    /// caption when none are selected.
    ListResetStyle,
    /// The word at the caret marked as a keyword, or not.
    ListKeyword {
        /// The row.
        index: usize,
        /// The caret.
        caret: usize,
    },
    /// The words selected in a row marked as a keyword, or not: `from` and
    /// `to` are byte offsets into the row's words.
    ListKeywordRange {
        /// The row.
        index: usize,
        /// Where the selection starts.
        from: usize,
        /// Where it ends.
        to: usize,
    },
    /// The find bar's words changed: count what they match.
    ListFindCount {
        /// What to find.
        find: String,
        /// Upper and lower case told apart.
        match_case: bool,
        /// Only whole words.
        whole_word: bool,
    },
    /// The find bar's next match, or its previous one.
    ListFindStep {
        /// What to find.
        find: String,
        /// Upper and lower case told apart.
        match_case: bool,
        /// Only whole words.
        whole_word: bool,
        /// The match before the one the bar is on.
        backwards: bool,
    },
    /// The one match the find bar is on replaced.
    ListReplaceOne {
        /// What to find.
        find: String,
        /// What to put in its place.
        with: String,
        /// Upper and lower case told apart.
        match_case: bool,
        /// Only whole words.
        whole_word: bool,
    },
    /// The words the rules pick marked as the points of their lines.
    ListAutoKeywords,
    /// Every keyword unmarked.
    ListClearKeywords,
    /// The keyword look picked: which of the panel's looks it is.
    ListKeywordLook(usize),
    /// A keyword's row brought into view and chosen.
    ListKeywordJump(usize),
    /// Words typed in the manual keyword field marked everywhere they are
    /// said in the captions the list shows; several may come at once, apart
    /// by spaces, 、 or commas.
    ListKeywordMark(String),
    /// The custom keyword look edited: its fill and plate as `#rrggbb`
    /// (empty plate for none), its size and whether the word is bold.
    ListKeywordCustom {
        color: String,
        plate: String,
        scale: f64,
        bold: bool,
    },
    /// The custom keyword look saved by this name for next time.
    ListKeywordSaveLook(String),
    /// A saved keyword look taken off the list.
    ListKeywordRemoveLook(usize),
    /// The fillers said in the captions looked for.
    ListFillersDetect,
    /// One filler switched off, or back on.
    ListFillerToggle(usize),
    /// The fillers found taken out of the captions, and optionally the
    /// matching picture/sound spans cut out with them.
    ListFillersApply {
        cut_media: bool,
    },
    /// The captions translated into another language.
    ListTranslate {
        /// Row in [`caption_tools::LANGUAGES`].
        language: usize,
        /// The translations above the originals, not below them.
        above: bool,
    },
    /// How far the translation has got.
    ListTranslateProgress {
        /// Which translation this is of.
        generation: u64,
        /// How many captions are translated.
        done: usize,
        /// How many there are.
        all: usize,
    },
    /// The translation came back, or why it did not.
    ListTranslated {
        /// Which translation this is of.
        generation: u64,
        /// The translations above the originals, not below them.
        above: bool,
        /// Where each caption starts and ends, in seconds, in the order
        /// the captions were sent.
        plan: Vec<(f64, f64)>,
        /// The translations, one a caption, or why there are none.
        result: Result<Vec<String>, String>,
    },
    /// A SubRip file of translations asked for.
    ListTranslateImport,
    /// The SubRip file chosen: its cues as the translations of the
    /// captions they sit over.
    ListTranslateFrom(PathBuf),
    /// Which caption lanes the list shows: 0 every lane, 1 the originals'
    /// lane, 2 the translations' lane.
    ListLane(usize),
}

/// The clip a transcription is running over, as the finished segments
/// need it: where it starts on the timeline and how fast it plays.
#[derive(Clone, Debug)]
struct Subject {
    /// The clip, which the captions are heard in.
    clip: Option<ItemId>,
    start: f64,
    speed: f64,
    /// The transcriber model, and the thirty-second windows whisper reads
    /// the sound in: what the run's timing is kept by.
    model: String,
    windows: f32,
}

/// Seconds whisper takes over one thirty-second window, per megabyte of
/// model, before a run on the model has been timed: about a second for
/// base and ten for medium on eight cores of a recent CPU.
const WINDOW_SECONDS_PER_MB: f32 = 1.0 / 160.0;
/// Seconds the fast model takes over thirty seconds of speech, before a
/// run has timed it: measured at 0.7 on an M5's CPU, and kept generous
/// for older machines.
const FAST_WINDOW_SECONDS: f32 = 1.5;

/// The captions sheet's state.
#[derive(Default)]
pub struct CaptionsPane {
    /// The sheet is up: a phone's, or a window too narrow for the library.
    pub open: bool,
    /// The library's Captions page is up, on a desk.
    pub shown: bool,
    /// "Use Sample Voice": the words come from [`Self::clip`]'s sound
    /// when on, from [`Self::text`] when off.
    pub from_voice: bool,
    /// The clip whose voice is transcribed: one with sound, chosen from the
    /// timeline's. Kept while the switch is off, so turning it back on
    /// returns to the same clip. The panel floats over a live editor, so
    /// a clip with sound selected since is the one shown and run instead;
    /// see [`Self::subject_clip`].
    pub clip: Option<String>,
    /// The sole selection when [`Self::clip`] was chosen - opened on, or
    /// picked from the list - so a later selection can be told from it.
    chosen_with: Option<String>,
    /// The list's first row is chosen: every clip with sound. It is offered
    /// when the timeline has more than one, and a clip with sound selected
    /// since is still the one meant; see [`Self::every_now`].
    pub every: bool,
    /// The script's words.
    pub text: String,
    /// Optional per-session guidance for the local Qwen engine.
    pub mandarin_context: String,
    /// Row in the installed transcriber list.
    pub model: usize,
    /// The language the voice speaks, by whisper's code; `None` is
    /// whisper's to hear. Remembered across runs as
    /// `Preferences::caption_language`, so a person who captions in
    /// Indonesian says so once. An English-only model ignores it.
    pub language: Option<String>,
    /// How heard words are laid on screen: 0 as the style lays them, 1 a
    /// short line, 2 two lines, 3 one word.
    pub split: usize,
    pub running: bool,
    /// How far the running transcription looks.
    pub pace: Pace,
    /// Why the last run failed, when it did.
    pub message: String,
    /// The clip under the running transcription.
    subject: Option<Subject>,
    /// The clips a run over several has still to hear, in the order they
    /// play.
    queue: VecDeque<String>,
    /// What the run has heard so far. Laid on the timeline together when
    /// its last clip is done, so a run over twelve clips is one lane and
    /// one undo step, as a run over one is.
    cues: Vec<Cue>,
    /// The run's clips: how many, how many are finished, and how many of
    /// those could not be heard.
    total: usize,
    done: usize,
    missed: usize,
    /// The thirty-second windows in the run's clips, all of them and those
    /// in the clips finished: where one clip's bar sits in the run's.
    windows_all: f32,
    windows_done: f32,
    /// How long each model took this session, for the next run's bar.
    timings: Timings,
    /// The caption styles' cards as painted, by style id and language:
    /// painted once, and the same card handed to every publish after, so
    /// the grid is not rebuilt each time.
    pub cards: std::cell::RefCell<std::collections::HashMap<String, crate::ui::CaptionStyleCard>>,
    /// The captions selected in the caption list.
    list_selected: Vec<ItemId>,
    /// The row last clicked in it, which a Shift-click selects from.
    list_anchor: Option<usize>,
    /// The match the find bar is on: the row, and the characters of the
    /// match in its words.
    find_at: Option<(usize, usize, usize)>,
    /// What the bar's matches were last looked for: the words, whether
    /// case is told apart and whether only whole words count.
    find_key: (String, bool, bool),
    /// Bumped with every step of the find bar, so the row it lands on
    /// takes the match in.
    find_revision: i32,
    /// The row last brought into view, and how many times one was: a
    /// keyword's row, or a caption the tools went to.
    reveal_row: i32,
    reveal_revision: i32,
    /// The row the caret is to be put in after a split, a join or a new
    /// caption; -1 for none.
    focus_row: i32,
    focus_caret: i32,
    focus_select_all: bool,
    focus_revision: i32,
    /// The fillers found in the captions the list shows, each with how
    /// many of it there are, and those switched off.
    fillers: Vec<(String, usize)>,
    fillers_off: Vec<String>,
    /// How many fillers the switched-on ones make, and in how many
    /// captions.
    filler_total: usize,
    filler_rows: usize,
    /// Which of [`keyword_look`]'s looks the captions' lane wears.
    keyword_look: usize,
    /// The lane the translations were put on, when this session made
    /// them; found again by where its captions sit when it did not.
    translation_lane: Option<LaneId>,
    /// Which caption lanes the list shows: 0 every lane, 1 the
    /// originals' lane, 2 the translations' lane.
    list_lane: usize,
    /// A translation is being made, which one it is of, how far it has
    /// got in words, and why the last one failed when it did.
    translating: bool,
    translate_generation: u64,
    translate_stage: String,
    translate_message: String,
}

impl CaptionsPane {
    /// Applies one message. The studio is the rest of the window; while
    /// this runs the studio's copy of the pane is a blank it must not read.
    pub fn update(&mut self, msg: CaptionsMsg, studio: &mut Studio) {
        match msg {
            // A run in progress is shown as it is, however the panel is
            // asked for again: closing it never stopped the run.
            CaptionsMsg::Open | CaptionsMsg::OpenOnClip(_) if self.running => {
                self.open = true;
                self.show_in_library(studio);
                if let Some(id) = studio.sole_selection() {
                    self.follow_clip(studio, &id);
                }
            }
            CaptionsMsg::Open => {
                studio.refresh_speech_models();
                let selected = studio.sole_selection();
                self.open_on(studio, selected, false);
                self.show_in_library(studio);
                if let Some(id) = studio.sole_selection() {
                    self.follow_clip(studio, &id);
                }
            }
            CaptionsMsg::OpenOnClip(id) => {
                studio.refresh_speech_models();
                self.open_on(studio, Some(id), true);
                self.show_in_library(studio);
                if let Some(id) = studio.sole_selection() {
                    self.follow_clip(studio, &id);
                }
            }
            CaptionsMsg::Close => self.open = false,
            CaptionsMsg::Shown(shown) => {
                if shown {
                    self.restore_keyword_look(studio);
                }
                // First shown with nothing asked for yet: the panel as the
                // tray's button would set it up, without the sheet.
                if shown
                    && !self.shown
                    && !self.open
                    && !self.running
                    && self.clip.is_none()
                    && self.text.is_empty()
                {
                    studio.refresh_speech_models();
                    let selected = studio.sole_selection();
                    self.open_on(studio, selected, false);
                    self.open = false;
                }
                if shown
                    && !self.shown
                    && let Some(id) = studio.sole_selection()
                {
                    self.follow_clip(studio, &id);
                }
                self.shown = shown;
            }
            CaptionsMsg::VoiceToggled(on) => {
                self.from_voice = on;
                self.message.clear();
                let sources = sources(studio);
                if on
                    && !self
                        .clip
                        .as_ref()
                        .is_some_and(|id| sources.iter().any(|s| &s.id == id))
                {
                    self.clip = sources.first().map(|source| source.id.clone());
                    self.chosen_with = studio.sole_selection();
                }
            }
            CaptionsMsg::SourceChanged(index) => {
                let sources = sources(studio);
                let first = every_row(sources.len());
                let Ok(index) = usize::try_from(index) else {
                    return;
                };
                if index < first {
                    self.every = true;
                } else if let Some(source) = sources.into_iter().nth(index - first) {
                    self.every = false;
                    self.clip = Some(source.id);
                } else {
                    return;
                }
                self.chosen_with = studio.sole_selection();
                self.message.clear();
            }
            CaptionsMsg::TextEdited(text) => self.text = text,
            CaptionsMsg::ModelChanged(index) => self.model = index.max(0) as usize,
            CaptionsMsg::LanguageChanged(index) => {
                self.language = language_at(index);
                studio.prefs.caption_language = self.language.clone();
                studio.prefs.save(&studio.host.dirs);
            }
            CaptionsMsg::SplitChanged(index) => self.split = (index.max(0) as usize).min(3),
            CaptionsMsg::Begin => {
                if self.from_voice {
                    self.run_sound(studio);
                } else {
                    self.run_script(studio);
                }
            }
            CaptionsMsg::Cancel => {
                studio.host.transcriber.cancel();
                self.running = false;
                self.queue.clear();
                self.cues.clear();
                self.open = false;
            }
            CaptionsMsg::Progress(stage) => self.pace.report(stage),
            CaptionsMsg::Finished(result) => {
                let subject = self.subject.take();
                if let (Ok(_), Some(subject)) = (&result, &subject) {
                    self.timings
                        .keep(&subject.model, self.pace.learned(subject.windows));
                }
                let windows = subject.as_ref().map_or(0.0, |subject| subject.windows);
                match result {
                    Ok(segments) => {
                        let Some(subject) = subject else {
                            self.running = false;
                            return;
                        };
                        // Each caption with its words timed, where they
                        // were heard.
                        let layout = caption_layout(studio, self.split);
                        // Preserve Mandarin punctuation and character boundaries. The generic
                        // reflow inserts spaces between every pair of aligned characters.
                        let segments = if subject.model == concat_speech::chinese::ASR
                            && layout.words_per_line != Some(1)
                        {
                            segments
                        } else {
                            in_split(segments, layout)
                        };
                        let heard: Vec<Heard> = segments
                            .into_iter()
                            .map(|segment| Heard {
                                start: segment.start,
                                end: segment.end,
                                text: segment.text,
                                words: segment
                                    .words
                                    .into_iter()
                                    .map(|word| HeardWord {
                                        start: word.start,
                                        end: word.end,
                                        text: word.text,
                                        keyword: word.keyword,
                                    })
                                    .collect(),
                            })
                            .collect();
                        let cues = heard_cues(&heard, subject.clip, subject.start, subject.speed);
                        log::info!(
                            "captions: heard {} captions in the clip at {:.2} s",
                            cues.len(),
                            subject.start
                        );
                        self.cues.extend(cues);
                    }
                    // Asked for: the sheet is already on its way down, and
                    // what the run had heard goes with it.
                    Err(Halt::Cancelled) => {
                        self.running = false;
                        self.queue.clear();
                        self.cues.clear();
                        self.open = false;
                        return;
                    }
                    // One clip that cannot be heard costs the run that
                    // clip: the others are still wanted.
                    Err(Halt::Failed(error)) => {
                        log::warn!("captions: a clip was not heard: {error}");
                        self.missed += 1;
                        self.message = error;
                    }
                }
                self.done += 1;
                self.windows_done += windows;
                self.advance(studio);
            }
            // Asked with the studio unborrowed, on a turn of its own; see
            // `host::after_dialog`.
            CaptionsMsg::ImportSrt => crate::host::pick_files_then(
                t("captions.importSrt"),
                Some((t("captions.subRipSubtitles"), &["srt"])),
                |studio, _, _, paths| {
                    if let Some(path) = paths.into_iter().next() {
                        studio.handle(Msg::Captions(CaptionsMsg::ImportSrtFrom(path)));
                    }
                },
            ),
            CaptionsMsg::ImportSrtFrom(path) => self.import_srt(studio, &path),
            CaptionsMsg::ExportSrt => self.ask_export_srt(studio),
            CaptionsMsg::ExportSrtTo(path) => self.export_srt(studio, &path),
            CaptionsMsg::ListClicked {
                index,
                range,
                toggle,
            } => self.list_click(studio, index, range, toggle),
            CaptionsMsg::ListFocused(index) => {
                if let Some(row) = self.rows(studio).into_iter().nth(index) {
                    if !self.list_selected.contains(&row.id) {
                        self.list_selected = vec![row.id];
                        self.list_anchor = Some(index);
                        self.sync_selection(studio);
                    }
                    studio.seek(row.start as f32);
                }
            }
            CaptionsMsg::ListText { item, text } => {
                if let Some(row) = self.rows(studio).into_iter().find(|row| row.id == item) {
                    if text.trim().is_empty() {
                        edit_captions(studio, vec![CaptionEdit::Delete { items: vec![item] }]);
                    } else if text != row.text {
                        edit_captions(studio, vec![CaptionEdit::SetText { item, text }]);
                    }
                }
            }
            CaptionsMsg::ListReplace {
                find,
                with,
                match_case,
                whole_word,
            } => {
                let count: usize = self
                    .rows(studio)
                    .iter()
                    .map(|row| {
                        concat_doc::commands::caption_matches(
                            &row.text, &find, match_case, whole_word,
                        )
                        .len()
                    })
                    .sum();
                if count == 0 {
                    studio.notify(&t("captions.nothingMatched"), false);
                    return;
                }
                edit_captions(
                    studio,
                    vec![CaptionEdit::Replace {
                        find,
                        with,
                        match_case,
                        whole_word,
                        lane: None,
                    }],
                );
                studio.notify(&tf("captions.replacedCount", &[&count]), false);
            }
            CaptionsMsg::ListSplit { index, caret, text } => {
                self.split_row(studio, index, caret, text);
            }
            CaptionsMsg::ListJoinPrev { index, text } => {
                self.join_row_prev(studio, index, text);
            }
            CaptionsMsg::ListAdd { index } => {
                self.add_caption_after(studio, index);
            }
            CaptionsMsg::ListDeleteRow { index } => {
                let rows = self.rows(studio);
                if let Some(row) = rows.get(index) {
                    let id = row.id;
                    edit_captions(studio, vec![CaptionEdit::Delete { items: vec![id] }]);
                    self.list_selected.retain(|other| *other != id);
                    self.sync_selection(studio);
                    studio.notify(&t("captions.deletedCaption"), false);
                }
            }
            CaptionsMsg::ListMerge { caret_row } => {
                let rows = self.rows(studio);
                let chosen: Vec<&CaptionRow> = rows
                    .iter()
                    .filter(|row| self.list_selected.contains(&row.id))
                    .collect();
                let edits: Vec<CaptionEdit> = match chosen.as_slice() {
                    [first, rest @ ..] if !rest.is_empty() => rest
                        .iter()
                        .map(|_| CaptionEdit::Merge { item: first.id })
                        .collect(),
                    [only] => vec![CaptionEdit::Merge { item: only.id }],
                    _ => caret_row
                        .and_then(|index| rows.get(index))
                        .map(|row| vec![CaptionEdit::Merge { item: row.id }])
                        .unwrap_or_default(),
                };
                if !edits.is_empty() {
                    edit_captions(studio, edits);
                }
            }
            CaptionsMsg::ListDelete => {
                let items = self.chosen(studio);
                if !items.is_empty() {
                    edit_captions(studio, vec![CaptionEdit::Delete { items }]);
                    self.list_selected.clear();
                }
            }
            CaptionsMsg::ListNudge(seconds) => {
                let items = self.chosen(studio);
                if let Some(by) = concat_doc::TickDur::from_display_seconds(seconds)
                    && !items.is_empty()
                {
                    edit_captions(studio, vec![CaptionEdit::Shift { items, by }]);
                }
            }
            CaptionsMsg::ListSelectAll => {
                let rows = self.rows(studio);
                self.list_selected = rows.iter().map(|row| row.id).collect();
                self.list_anchor = Some(0);
                self.sync_selection(studio);
            }
            CaptionsMsg::ListClearSelection => {
                self.list_selected.clear();
                self.list_anchor = None;
                self.sync_selection(studio);
            }
            CaptionsMsg::ListRetime { item, start, end } => {
                let start = start.max(0.0);
                let Some(at) = concat_doc::Tick::from_display_seconds(start) else {
                    studio.notify(&t("captions.invalidTime"), false);
                    return;
                };
                let len = concat_doc::TickDur::from_display_seconds(end - start)
                    .and_then(|dur| dur.to_len());
                let Some(len) = len else {
                    studio.notify(&t("captions.invalidTime"), false);
                    return;
                };
                edit_captions(
                    studio,
                    vec![CaptionEdit::Retime {
                        item,
                        start: at,
                        len,
                    }],
                );
            }
            CaptionsMsg::ListReflow { max_chars } => {
                let rows = self.rows(studio);
                let chosen = self.chosen(studio);
                let ids = if chosen.is_empty() {
                    rows.iter().map(|row| row.id).collect::<Vec<_>>()
                } else {
                    chosen
                };
                let limit = max_chars.clamp(4, 60);
                let long: Vec<ItemId> = rows
                    .iter()
                    .filter(|row| ids.contains(&row.id) && row.text.chars().count() > limit)
                    .map(|row| row.id)
                    .collect();
                if long.is_empty() {
                    studio.notify(&t("captions.nothingReflow"), false);
                    return;
                }
                let edits = long
                    .iter()
                    .map(|item| CaptionEdit::SplitLong {
                        item: *item,
                        max_chars: limit,
                    })
                    .collect();
                edit_captions(studio, edits);
                studio.notify(
                    &tf(
                        "captions.reflowed",
                        &[&long.len().to_string(), &limit.to_string()],
                    ),
                    false,
                );
            }
            CaptionsMsg::ListResetStyle => {
                let rows = self.rows(studio);
                let chosen = self.chosen(studio);
                let ids = if chosen.is_empty() {
                    rows.iter().map(|row| row.id).collect::<Vec<_>>()
                } else {
                    chosen
                };
                if ids.is_empty() {
                    return;
                }
                self.list_selected = ids;
                self.sync_selection(studio);
                let _ = studio.apply_saved_style(concat_doc::model::Title::default(), false);
            }
            CaptionsMsg::ListKeyword { index, caret } => {
                if let Some(row) = self.rows(studio).into_iter().nth(index)
                    && let Some(word) = word_at(&row.text, caret)
                {
                    let on = !row.words.get(word).is_some_and(|w| w.keyword);
                    edit_captions(
                        studio,
                        vec![CaptionEdit::SetKeyword {
                            item: row.id,
                            word,
                            on,
                        }],
                    );
                    if on {
                        self.ensure_keyword_look(studio, Some(row.lane));
                    }
                }
            }
            CaptionsMsg::ListKeywordRange { index, from, to } => {
                let Some(row) = self.rows(studio).into_iter().nth(index) else {
                    return;
                };
                let chars = row.text.chars().count();
                // Byte offsets, as the text field counts them, into characters.
                let at = |byte: usize| {
                    row.text
                        .get(..byte.min(row.text.len()))
                        .map(|head| head.chars().count())
                        .unwrap_or(chars)
                };
                let (mut from, mut to) = (at(from), at(to));
                if from > to {
                    std::mem::swap(&mut from, &mut to);
                }
                if from >= to {
                    return;
                }
                // Every one of them already a keyword: the press takes them off.
                let marked = {
                    let doc = studio.doc();
                    let Some(item) = doc.items.get(row.id) else {
                        return;
                    };
                    let Content::Title(title) = &item.content else {
                        return;
                    };
                    (from..to).all(|at| {
                        title
                            .words
                            .iter()
                            .any(|w| w.keyword && (w.from as usize) <= at && (w.to as usize) > at)
                    })
                };
                edit_captions(
                    studio,
                    vec![CaptionEdit::SetKeywordRange {
                        item: row.id,
                        from: u32::try_from(from).unwrap_or(u32::MAX),
                        to: u32::try_from(to).unwrap_or(u32::MAX),
                        on: !marked,
                    }],
                );
                if !marked {
                    self.ensure_keyword_look(studio, Some(row.lane));
                }
            }
            CaptionsMsg::ListFindCount {
                find,
                match_case,
                whole_word,
            } => {
                let hits = self.find_hits(studio, &find, match_case, whole_word);
                self.find_key = (find, match_case, whole_word);
                if self.find_at.is_some_and(|want| !hits.contains(&want)) {
                    self.find_at = None;
                }
                // The bar goes on at the first match as soon as there is
                // one, and shows it: the playhead stays where it is.
                if self.find_at.is_none()
                    && let Some(first) = hits.first().copied()
                {
                    self.find_at = Some(first);
                    self.find_revision += 1;
                }
            }
            CaptionsMsg::ListFindStep {
                find,
                match_case,
                whole_word,
                backwards,
            } => {
                let hits = self.find_hits(studio, &find, match_case, whole_word);
                self.find_key = (find, match_case, whole_word);
                self.find_revision += 1;
                if hits.is_empty() {
                    self.find_at = None;
                    studio.notify(&t("captions.nothingMatched"), false);
                    return;
                }
                let next = match self
                    .find_at
                    .and_then(|want| hits.iter().position(|hit| *hit == want))
                {
                    Some(at) if backwards => (at + hits.len() - 1) % hits.len(),
                    Some(at) => (at + 1) % hits.len(),
                    None if backwards => hits.len() - 1,
                    None => 0,
                };
                self.find_at = hits.get(next).copied();
                if let Some((row, _, _)) = self.find_at
                    && let Some(caption) = self
                        .rows(studio)
                        .get(row)
                        .map(|caption| (caption.id, caption.start))
                {
                    self.list_selected = vec![caption.0];
                    self.list_anchor = Some(row);
                    studio.seek(caption.1 as f32);
                    self.sync_selection(studio);
                }
            }
            CaptionsMsg::ListReplaceOne {
                find,
                with,
                match_case,
                whole_word,
            } => {
                let hits = self.find_hits(studio, &find, match_case, whole_word);
                self.find_key = (find.clone(), match_case, whole_word);
                let Some((row_index, from, to)) = self
                    .find_at
                    .and_then(|want| hits.iter().position(|hit| *hit == want))
                    .and_then(|at| hits.get(at).copied())
                    .or_else(|| hits.first().copied())
                else {
                    studio.notify(&t("captions.nothingMatched"), false);
                    return;
                };
                let Some(caption) = self
                    .rows(studio)
                    .get(row_index)
                    .map(|caption| (caption.id, caption.text.clone()))
                else {
                    return;
                };
                let chars: Vec<char> = caption.1.chars().collect();
                if from >= to || to > chars.len() {
                    return;
                }
                let mut text = String::new();
                text.extend(&chars[..from]);
                text.push_str(&with);
                text.extend(&chars[to..]);
                if text.trim().is_empty() {
                    edit_captions(
                        studio,
                        vec![CaptionEdit::Delete {
                            items: vec![caption.0],
                        }],
                    );
                } else {
                    edit_captions(
                        studio,
                        vec![CaptionEdit::SetText {
                            item: caption.0,
                            text,
                        }],
                    );
                }
                // The bar goes on to the match after the one replaced.
                let after = from + with.chars().count();
                let hits = self.find_hits(studio, &find, match_case, whole_word);
                let next = hits
                    .iter()
                    .position(|(row, at, _)| {
                        (*row == row_index && *at >= after) || *row > row_index
                    })
                    .unwrap_or(0);
                self.find_at = hits.get(next).copied();
                self.find_revision += 1;
            }
            CaptionsMsg::ListAutoKeywords => {
                let rows = self.rows(studio);
                let context: Vec<String> = self
                    .mandarin_context
                    .split(['、', '，', ',', ' ', '　'])
                    .map(str::trim)
                    .filter(|name| name.chars().count() >= 2)
                    .map(str::to_owned)
                    .collect();
                let mut edits = Vec::new();
                for row in &rows {
                    for pick in caption_tools::keywords(&row.text, &context, 3) {
                        edits.push(CaptionEdit::SetKeywordRange {
                            item: row.id,
                            from: pick.from,
                            to: pick.to,
                            on: true,
                        });
                    }
                }
                if edits.is_empty() {
                    studio.notify(&t("captions.noKeywordsFound"), false);
                    return;
                }
                let count = edits.len();
                edit_captions(studio, edits);
                let lane = self.source_lane(studio);
                self.ensure_keyword_look(studio, lane);
                studio.notify(&tf("captions.keywordsMarked", &[&count.to_string()]), false);
            }
            CaptionsMsg::ListClearKeywords => {
                let doc = studio.doc();
                let mut edits = Vec::new();
                for row in self.rows(studio) {
                    let Some(item) = doc.items.get(row.id) else {
                        continue;
                    };
                    let Content::Title(title) = &item.content else {
                        continue;
                    };
                    for word in title.words.iter().filter(|word| word.keyword) {
                        edits.push(CaptionEdit::SetKeywordRange {
                            item: row.id,
                            from: word.from,
                            to: word.to,
                            on: false,
                        });
                    }
                }
                if !edits.is_empty() {
                    edit_captions(studio, edits);
                }
            }
            CaptionsMsg::ListKeywordLook(index) => {
                if index > CUSTOM_KEYWORD_LOOK + studio.prefs.keyword_look_saved.len() {
                    return;
                }
                let look = keyword_look_at(&studio.prefs, index);
                self.keyword_look = index;
                studio.prefs.keyword_look = Some(index);
                studio.prefs.save(&studio.host.dirs);
                self.apply_keyword_look(studio, &look);
            }
            CaptionsMsg::ListKeywordJump(index) => {
                if let Some(caption) = self
                    .rows(studio)
                    .get(index)
                    .map(|caption| (caption.id, caption.start))
                {
                    self.list_selected = vec![caption.0];
                    self.list_anchor = Some(index);
                    self.reveal_row = index as i32;
                    self.reveal_revision += 1;
                    studio.seek(caption.1 as f32);
                    self.sync_selection(studio);
                }
            }
            CaptionsMsg::ListKeywordMark(words) => {
                let words: Vec<String> = words
                    .split(['、', ',', '，', ';', '；', ' ', '　', '/'])
                    .map(str::trim)
                    .filter(|word| !word.is_empty())
                    .map(str::to_owned)
                    .collect();
                if words.is_empty() {
                    return;
                }
                let rows = self.rows(studio);
                let mut edits = Vec::new();
                let mut missed: Vec<String> = Vec::new();
                for word in &words {
                    let mut found = false;
                    for row in &rows {
                        for (from, to) in char_matches(&row.text, word) {
                            found = true;
                            edits.push(CaptionEdit::SetKeywordRange {
                                item: row.id,
                                from: from as u32,
                                to: to as u32,
                                on: true,
                            });
                        }
                    }
                    if !found {
                        missed.push(word.clone());
                    }
                }
                if edits.is_empty() {
                    let what = missed.first().cloned().unwrap_or_default();
                    studio.notify(&tf("captions.manualKeywordNotFound", &[&what]), false);
                    return;
                }
                let count = edits.len();
                edit_captions(studio, edits);
                let lane = self.source_lane(studio);
                self.ensure_keyword_look(studio, lane);
                studio.notify(
                    &tf("captions.manualKeywordMarked", &[&count.to_string()]),
                    false,
                );
            }
            CaptionsMsg::ListKeywordCustom {
                color,
                plate,
                scale,
                bold,
            } => {
                let look = KeywordLookPref {
                    color: color.trim().to_owned(),
                    plate: plate.trim().to_owned(),
                    scale: scale.clamp(0.8, 2.0),
                    bold,
                };
                let word = look.to_word_look();
                studio.prefs.keyword_look_custom = look;
                studio.prefs.keyword_look = Some(CUSTOM_KEYWORD_LOOK);
                studio.prefs.save(&studio.host.dirs);
                self.keyword_look = CUSTOM_KEYWORD_LOOK;
                self.apply_keyword_look(studio, &word);
            }
            CaptionsMsg::ListKeywordSaveLook(name) => {
                let name = name.trim();
                let name = if name.is_empty() {
                    t("captions.keywordStyleDefaultName")
                } else {
                    name.to_owned()
                };
                let saved = SavedKeywordLook {
                    name: name.clone(),
                    look: studio.prefs.keyword_look_custom.clone(),
                };
                if let Some(existing) = studio
                    .prefs
                    .keyword_look_saved
                    .iter_mut()
                    .find(|one| one.name == name)
                {
                    *existing = saved;
                } else {
                    studio.prefs.keyword_look_saved.push(saved);
                }
                let index = CUSTOM_KEYWORD_LOOK + studio.prefs.keyword_look_saved.len();
                studio.prefs.keyword_look = Some(index);
                studio.prefs.save(&studio.host.dirs);
                self.keyword_look = index;
                studio.notify(&tf("captions.keywordStyleSaved", &[&name]), false);
            }
            CaptionsMsg::ListKeywordRemoveLook(index) => {
                if index >= studio.prefs.keyword_look_saved.len() {
                    return;
                }
                studio.prefs.keyword_look_saved.remove(index);
                let removed = SAVED_KEYWORD_LOOK_BASE + index;
                let left = studio.prefs.keyword_look_saved.len();
                self.keyword_look = match self.keyword_look {
                    at if at == removed => 0,
                    at if at > removed && at >= SAVED_KEYWORD_LOOK_BASE => at - 1,
                    at if at >= SAVED_KEYWORD_LOOK_BASE && at - SAVED_KEYWORD_LOOK_BASE >= left => {
                        0
                    }
                    at => at,
                };
                studio.prefs.keyword_look = Some(self.keyword_look);
                studio.prefs.save(&studio.host.dirs);
                let look = keyword_look_at(&studio.prefs, self.keyword_look);
                self.apply_keyword_look(studio, &look);
            }
            CaptionsMsg::ListFillersDetect => {
                self.recount_fillers(studio);
                if self.fillers.is_empty() {
                    studio.notify(&t("captions.noFillersFound"), false);
                }
            }
            CaptionsMsg::ListFillerToggle(index) => {
                if let Some((word, _)) = self.fillers.get(index).cloned() {
                    if self.fillers_off.contains(&word) {
                        self.fillers_off.retain(|off| *off != word);
                    } else {
                        self.fillers_off.push(word);
                    }
                    self.recount_fillers(studio);
                }
            }
            CaptionsMsg::ListFillersApply { cut_media } => {
                let rows = self.rows(studio);
                let active = caption_tools::active_fillers(&self.fillers_off);
                let mut cuts_applied = 0usize;
                if cut_media {
                    use concat_doc::model::{Content as PieceContent, TimeMap};
                    let ticks = concat_doc::TICKS_PER_SECOND as f64;
                    let mut cut_commands: Vec<Command> = Vec::new();
                    let mut cut_spans_by_clip: std::collections::BTreeMap<
                        ItemId,
                        Vec<concat_doc::commands::CutSpan>,
                    > = std::collections::BTreeMap::new();
                    for row in &rows {
                        let Some(clip_id) = row.heard_in else {
                            continue;
                        };
                        let Some(clip) = doc_view::item(studio.doc(), clip_id).cloned() else {
                            continue;
                        };
                        let PieceContent::Media(cut) = &clip.content else {
                            continue;
                        };
                        let TimeMap::Linear { src_in, speed } = &cut.time else {
                            continue;
                        };
                        if speed.num() <= 0 || speed.den() == 0 {
                            continue;
                        }
                        let speed_f = f64::from(speed.num()) / f64::from(speed.den());
                        let clip_start = clip.start.get() as f64 / ticks;
                        let clip_end = clip_start + clip.len.get() as f64 / ticks;
                        let edge = 0.06;
                        let mut add_span = |start: f64, end: f64| {
                            if start < clip_start + edge
                                || end > clip_end - edge
                                || end - start < 0.06
                            {
                                return;
                            }
                            let content_from =
                                clip.offset.get() as f64 + (start - clip_start) * ticks;
                            let content_to = clip.offset.get() as f64 + (end - clip_start) * ticks;
                            let from = src_in.get() as f64 + content_from * speed_f;
                            let to = src_in.get() as f64 + content_to * speed_f;
                            if to > from {
                                cut_spans_by_clip.entry(clip_id).or_default().push(
                                    concat_doc::commands::CutSpan {
                                        from: concat_doc::Tick::new(from.round() as i64),
                                        to: concat_doc::Tick::new(to.round() as i64),
                                    },
                                );
                            }
                        };
                        let mut timed = 0usize;
                        for word in &row.words {
                            if caption_tools::filler_spans(&word.text, &active).is_empty() {
                                continue;
                            }
                            if let (Some(start), Some(end)) = (word.start, word.end) {
                                add_span(start, end);
                                timed += 1;
                            }
                        }
                        if timed == 0
                            && caption_tools::strip(&row.text, &active).0.trim().is_empty()
                        {
                            add_span(row.start, row.end);
                        }
                    }
                    for (clip_id, spans) in cut_spans_by_clip {
                        if !spans.is_empty() {
                            cut_commands.push(Command::RoughCut {
                                item: clip_id,
                                spans,
                            });
                        }
                    }
                    if !cut_commands.is_empty() {
                        let planned: usize = cut_commands
                            .iter()
                            .map(|command| match command {
                                Command::RoughCut { spans, .. } => spans.len(),
                                _ => 0,
                            })
                            .sum();
                        let before = studio.session.as_ref().map(|session| session.document());
                        let _ = studio.apply(Command::Batch {
                            commands: cut_commands,
                        });
                        let after = studio.session.as_ref().map(|session| session.document());
                        if let (Some(before), Some(after)) = (before, after)
                            && !concat_doc::Document::ptr_eq(&before, &after)
                        {
                            cuts_applied = planned;
                        }
                    }
                }
                let rows = self.rows(studio);
                let mut edits = Vec::new();
                let mut removed = 0usize;
                for row in &rows {
                    let (text, found) = caption_tools::strip(&row.text, &active);
                    if found == 0 {
                        continue;
                    }
                    removed += found;
                    if text.trim().is_empty() {
                        edits.push(CaptionEdit::Delete {
                            items: vec![row.id],
                        });
                    } else if text != row.text {
                        edits.push(CaptionEdit::SetText { item: row.id, text });
                    }
                }
                if edits.is_empty() && !cut_media {
                    studio.notify(&t("captions.noFillersFound"), false);
                    return;
                }
                if !edits.is_empty() {
                    edit_captions(studio, edits);
                }
                self.recount_fillers(studio);
                if cut_media && cuts_applied > 0 {
                    studio.notify(
                        &tf(
                            "captions.fillersCutApplied",
                            &[&cuts_applied.to_string(), &removed.to_string()],
                        ),
                        false,
                    );
                    return;
                }
                studio.notify(
                    &tf("captions.fillersRemoved", &[&removed.to_string()]),
                    false,
                );
            }
            CaptionsMsg::ListTranslate { language, above } => {
                let translations = self.translation_lane(studio);
                let source: Vec<CaptionRow> = self
                    .rows(studio)
                    .into_iter()
                    .filter(|row| Some(row.lane) != translations)
                    .collect();
                let Some(language) = caption_tools::LANGUAGES.get(language).copied() else {
                    return;
                };
                if source.is_empty() {
                    studio.notify(&t("captions.nothingToTranslate"), false);
                    return;
                }
                let config = crate::copilot::stored_config();
                if let Err(why) = config.check() {
                    self.translate_message = why.clone();
                    studio.notify(&why, true);
                    return;
                }
                // A remote model needs its key; a local one does not.
                let local =
                    config.base_url.contains("localhost") || config.base_url.contains("127.0.0.1");
                if config.api_key.trim().is_empty() && !local {
                    let why = t("captions.translationNeedsCopilot");
                    self.translate_message = why.clone();
                    studio.notify(&why, true);
                    return;
                }
                let texts: Vec<String> = source.iter().map(|row| row.text.clone()).collect();
                let plan: Vec<(f64, f64)> = source.iter().map(|row| (row.start, row.end)).collect();
                self.translating = true;
                self.translate_message.clear();
                self.translate_stage = t("captions.translating");
                self.translate_generation += 1;
                let generation = self.translate_generation;
                let epoch = crate::host::project_epoch();
                spawn_long_in_project(
                    move || {
                        caption_tools::translate(&config, &texts, language, |done, all| {
                            on_ui_in_project(epoch, move |studio, _, _| {
                                studio.handle(Msg::Captions(CaptionsMsg::ListTranslateProgress {
                                    generation,
                                    done,
                                    all,
                                }));
                            });
                        })
                    },
                    move |studio, _, _, result| {
                        studio.handle(Msg::Captions(CaptionsMsg::ListTranslated {
                            generation,
                            above,
                            plan,
                            result,
                        }));
                    },
                );
            }
            CaptionsMsg::ListTranslateProgress {
                generation,
                done,
                all,
            } => {
                if generation == self.translate_generation && self.translating {
                    self.translate_stage = tf(
                        "captions.translatingProgress",
                        &[&done.to_string(), &all.to_string()],
                    );
                }
            }
            CaptionsMsg::ListTranslated {
                generation,
                above,
                plan,
                result,
            } => {
                if generation != self.translate_generation {
                    return;
                }
                self.translating = false;
                self.translate_stage.clear();
                match result {
                    Ok(texts) => {
                        self.translate_message.clear();
                        self.place_translations(studio, &plan, &texts, above);
                    }
                    Err(why) => {
                        self.translate_message = why.clone();
                        studio.notify(&why, true);
                    }
                }
            }
            CaptionsMsg::ListTranslateImport => crate::host::pick_files_then(
                t("captions.importTranslations"),
                Some((t("captions.subRipSubtitles"), &["srt"])),
                |studio, _, _, paths| {
                    if let Some(path) = paths.into_iter().next() {
                        studio.handle(Msg::Captions(CaptionsMsg::ListTranslateFrom(path)));
                    }
                },
            ),
            CaptionsMsg::ListTranslateFrom(path) => {
                let cues = std::fs::read(&path)
                    .map_err(|error| error.to_string())
                    .map(|bytes| srt::parse(&String::from_utf8_lossy(&bytes)));
                let cues = match cues {
                    Ok(cues) => cues,
                    Err(error) => {
                        self.translate_message = tf("captions.couldNotReadSubtitles", &[&error]);
                        return;
                    }
                };
                let translations = self.translation_lane(studio);
                let source: Vec<CaptionRow> = self
                    .rows(studio)
                    .into_iter()
                    .filter(|row| Some(row.lane) != translations)
                    .collect();
                if source.is_empty() {
                    studio.notify(&t("captions.nothingToTranslate"), false);
                    return;
                }
                // Each caption takes the cue that sits over it; where the
                // file's cues are as many as the captions, they are taken
                // in order instead.
                let by_time = cues.len() != source.len();
                let mut texts: Vec<String> = Vec::with_capacity(source.len());
                for (index, row) in source.iter().enumerate() {
                    let cue = if by_time {
                        cues.iter()
                            .max_by(|a, b| {
                                let over = |cue: &srt::Cue| {
                                    let (from, to) =
                                        (cue.start.display_seconds(), cue.end.display_seconds());
                                    (to.min(row.end) - from.max(row.start)).max(0.0)
                                };
                                over(a).total_cmp(&over(b))
                            })
                            .filter(|cue| {
                                let (from, to) =
                                    (cue.start.display_seconds(), cue.end.display_seconds());
                                to.min(row.end) - from.max(row.start) > 0.0
                            })
                    } else {
                        cues.get(index)
                    };
                    texts.push(cue.map(|cue| cue.text.clone()).unwrap_or_default());
                }
                let plan: Vec<(f64, f64)> = source.iter().map(|row| (row.start, row.end)).collect();
                self.place_translations(studio, &plan, &texts, false);
            }
            CaptionsMsg::ListLane(which) => {
                self.list_lane = if which == LANE_SOURCE || which == LANE_TRANSLATION {
                    which
                } else {
                    LANE_ALL
                };
                self.list_selected.clear();
                self.list_anchor = None;
                self.sync_selection(studio);
                self.recount_fillers(studio);
            }
        }
    }

    /// The rows the caption list shows: every caption lane, the lane the
    /// originals are on, or the lane their translations are on.
    fn rows(&self, studio: &Studio) -> Vec<CaptionRow> {
        let all = all_rows(studio);
        match self.list_lane {
            LANE_SOURCE => {
                let translations = self.translation_lane(studio);
                all.into_iter()
                    .filter(|row| Some(row.lane) != translations)
                    .collect()
            }
            LANE_TRANSLATION => {
                let translations = self.translation_lane(studio);
                all.into_iter()
                    .filter(|row| Some(row.lane) == translations)
                    .collect()
            }
            _ => all,
        }
    }

    /// The lane the originals are on: the caption lane with the most
    /// captions, the translations' lane this session made left out.
    fn source_lane(&self, studio: &Studio) -> Option<LaneId> {
        let doc = studio.doc();
        let sequence = doc.view.showing?;
        let mut best: Option<(LaneId, usize)> = None;
        for (lane, _) in doc.lanes.index().of(sequence) {
            if doc.lanes.get(lane).is_none_or(|l| l.captions.is_none()) {
                continue;
            }
            if self.translation_lane == Some(lane) {
                continue;
            }
            let count = doc.items.index().on_lane(lane).count();
            if best.is_none_or(|(_, most)| count > most) {
                best = Some((lane, count));
            }
        }
        best.map(|(lane, _)| lane)
    }

    /// The lane the translations are on: the one this session put them
    /// on while it still is a caption lane, or, in a project opened with
    /// them already there, the caption lane beside the originals whose
    /// captions start where the originals' do.
    fn translation_lane(&self, studio: &Studio) -> Option<LaneId> {
        let doc = studio.doc();
        if let Some(lane) = self.translation_lane
            && doc.lanes.get(lane).is_some_and(|l| l.captions.is_some())
        {
            return Some(lane);
        }
        let sequence = doc.view.showing?;
        let source = self.source_lane(studio)?;
        let starts = |lane: LaneId| -> Vec<concat_doc::Tick> {
            let mut out: Vec<concat_doc::Tick> = doc
                .items
                .index()
                .on_lane(lane)
                .filter_map(|(id, _, _)| doc.items.get(id).map(|item| item.start))
                .collect();
            out.sort();
            out
        };
        let originals = starts(source);
        if originals.is_empty() {
            return None;
        }
        doc.lanes
            .index()
            .of(sequence)
            .map(|(lane, _)| lane)
            .filter(|lane| *lane != source)
            .filter(|lane| doc.lanes.get(*lane).is_some_and(|l| l.captions.is_some()))
            .find(|lane| starts(*lane) == originals)
    }

    /// Every match of the find bar's words over the rows shown, in order:
    /// the row, and the characters the match runs from and up to.
    fn find_hits(
        &self,
        studio: &Studio,
        find: &str,
        match_case: bool,
        whole_word: bool,
    ) -> Vec<(usize, usize, usize)> {
        if find.is_empty() {
            return Vec::new();
        }
        self.rows(studio)
            .iter()
            .enumerate()
            .flat_map(|(index, row)| {
                concat_doc::commands::caption_matches(&row.text, find, match_case, whole_word)
                    .into_iter()
                    .map(move |(from, to)| (index, from, to))
            })
            .collect()
    }

    /// The fillers said in the captions the list shows, each with how
    /// many of it there are, and how many of the switched-on ones make
    /// and in how many captions.
    fn recount_fillers(&mut self, studio: &Studio) {
        let rows = self.rows(studio);
        let texts: Vec<&str> = rows.iter().map(|row| row.text.as_str()).collect();
        let active = caption_tools::active_fillers(&self.fillers_off);
        self.fillers = caption_tools::tally(&texts, &caption_tools::every_filler());
        let (mut total, mut touched) = (0usize, 0usize);
        for text in &texts {
            let found = caption_tools::filler_spans(text, &active).len();
            if found > 0 {
                total += found;
                touched += 1;
            }
        }
        self.filler_total = total;
        self.filler_rows = touched;
    }

    /// Every keyword marked in the captions the list shows, each with how
    /// many of it there are and the first row it is in.
    fn keyword_chips(&self, studio: &Studio) -> Vec<KeywordChip> {
        let doc = studio.doc();
        let mut out: Vec<KeywordChip> = Vec::new();
        for (index, row) in self.rows(studio).iter().enumerate() {
            let Some(item) = doc.items.get(row.id) else {
                continue;
            };
            let Content::Title(title) = &item.content else {
                continue;
            };
            for word in title.words.iter().filter(|word| word.keyword) {
                let text: String = title
                    .content
                    .chars()
                    .skip(word.from as usize)
                    .take((word.to - word.from) as usize)
                    .collect();
                if text.trim().is_empty() {
                    continue;
                }
                match out.iter_mut().find(|chip| chip.word == text) {
                    Some(chip) => chip.count += 1,
                    None => out.push(KeywordChip {
                        word: text.into(),
                        count: 1,
                        row: index as i32,
                    }),
                }
            }
        }
        out
    }

    /// The lane's keyword look, where it has none to draw marked words
    /// in, given the one the panel has picked: a mark shows as soon as
    /// it is made, whatever the lane was imported with.
    fn ensure_keyword_look(&self, studio: &mut Studio, lane: Option<LaneId>) {
        // 5 is the caption's own look, as it was before any mark.
        if self.keyword_look == 5 {
            return;
        }
        let Some(lane) = lane else {
            return;
        };
        let Some(mut look) = studio
            .doc()
            .lanes
            .get(lane)
            .and_then(|lane| lane.captions.clone())
        else {
            return;
        };
        let has = look
            .title
            .word_looks
            .as_ref()
            .is_some_and(|looks| looks.keyword != WordLook::default());
        if has {
            return;
        }
        let mut looks = look.title.word_looks.clone().unwrap_or_default();
        looks.keyword = keyword_look_at(&studio.prefs, self.keyword_look);
        look.title.word_looks = Some(looks);
        studio.apply(Command::SetCaptionLook {
            lane,
            look: Some(look),
        });
    }

    /// The captions' lane given `word` as the look its marked keywords
    /// wear; nothing when the list shows no captions lane.
    fn apply_keyword_look(&self, studio: &mut Studio, word: &WordLook) {
        let Some(lane) = self.source_lane(studio) else {
            return;
        };
        let Some(mut look) = studio
            .doc()
            .lanes
            .get(lane)
            .and_then(|lane| lane.captions.clone())
        else {
            return;
        };
        let mut looks = look.title.word_looks.clone().unwrap_or_default();
        looks.keyword = *word;
        look.title.word_looks = Some(looks);
        studio.apply(Command::SetCaptionLook {
            lane,
            look: Some(look),
        });
    }

    /// The keyword look the panel picked last, as the settings kept it;
    /// a look the list no longer has is the first built-in.
    fn restore_keyword_look(&mut self, studio: &Studio) {
        let top = CUSTOM_KEYWORD_LOOK + studio.prefs.keyword_look_saved.len();
        self.keyword_look = studio
            .prefs
            .keyword_look
            .filter(|&index| index <= top)
            .unwrap_or(0);
    }

    /// The keyword looks the panel offers: the six built-ins, the custom
    /// one and the ones saved by name.
    fn keyword_looks(&self, studio: &Studio) -> Vec<KeywordLookSwatch> {
        let mut out = Vec::new();
        for index in 0..=5 {
            let mut one = keyword_swatch(&keyword_look(index), "");
            one.plain = index == 5;
            out.push(one);
        }
        out.push(keyword_swatch(
            &studio.prefs.keyword_look_custom.to_word_look(),
            "",
        ));
        for saved in &studio.prefs.keyword_look_saved {
            out.push(keyword_swatch(&saved.look.to_word_look(), &saved.name));
        }
        out
    }

    /// The look the translations take: the originals' lane look, a little
    /// smaller and set under it, or over it when asked or when there is
    /// no room under it.
    fn translation_look(&self, studio: &Studio, above: bool) -> CaptionLook {
        let doc = studio.doc();
        let base = self
            .source_lane(studio)
            .and_then(|lane| doc.lanes.get(lane))
            .and_then(|lane| lane.captions.clone());
        let mut look = base.unwrap_or_default();
        look.title.font_size = (look.title.font_size * 0.82).clamp(0.02, 0.2);
        const STEP: f64 = 0.09;
        let under = look.offset_y + STEP;
        look.offset_y = if !above && under <= 0.44 {
            under
        } else {
            look.offset_y - STEP
        };
        look.offset_y = look.offset_y.clamp(-0.44, 0.44);
        look
    }

    /// The translations laid on a caption lane of their own, over the
    /// times of the captions they were made from; an earlier translation
    /// lane is emptied first, so making them again does not pile lanes
    /// up. One edit, one undo step.
    fn place_translations(
        &mut self,
        studio: &mut Studio,
        plan: &[(f64, f64)],
        texts: &[String],
        above: bool,
    ) {
        let cues: Vec<Cue> = plan
            .iter()
            .zip(texts)
            .filter_map(|((start, end), text)| {
                let text = text.trim();
                if text.is_empty() {
                    return None;
                }
                let at = concat_doc::Tick::from_display_seconds(start.max(0.0))?;
                let len = concat_doc::TickLen::try_from(
                    concat_doc::Tick::from_display_seconds((end - start).max(0.2))?.get(),
                )
                .ok()?;
                Some(Cue {
                    start: at,
                    len,
                    words: text.to_owned(),
                    times: Vec::new(),
                    heard: None,
                })
            })
            .collect();
        if cues.is_empty() {
            studio.notify(&t("captions.nothingTranslated"), false);
            return;
        }
        let look = self.translation_look(studio, above);
        let mut commands = Vec::new();
        if let Some(lane) = self.translation_lane(studio) {
            let items: Vec<ItemId> = studio
                .doc()
                .items
                .index()
                .on_lane(lane)
                .map(|(id, _, _)| id)
                .collect();
            if !items.is_empty() {
                commands.push(Command::EditCaptions {
                    edits: vec![CaptionEdit::Delete { items }],
                });
            }
        }
        let count = cues.len();
        commands.push(Command::PlaceCaptions {
            lane: None,
            look,
            cues,
        });
        let created = studio.apply(Command::Batch { commands });
        if let Some(lane) = created.and_then(|id| id.typed::<LaneId>()) {
            self.translation_lane = Some(lane);
        }
        studio.notify(
            &tf("captions.translatedCount", &[&count.to_string()]),
            false,
        );
    }

    /// What the caption list's tools show, as the window draws it.
    pub fn tools(&self, studio: &Studio) -> CaptionTools {
        let rows = self.rows(studio);
        let (find, match_case, whole_word) = self.find_key.clone();
        let hits: Vec<(usize, usize, usize)> = if find.is_empty() {
            Vec::new()
        } else {
            rows.iter()
                .enumerate()
                .flat_map(|(index, row)| {
                    concat_doc::commands::caption_matches(&row.text, &find, match_case, whole_word)
                        .into_iter()
                        .map(move |(from, to)| (index, from, to))
                })
                .collect()
        };
        let at = self
            .find_at
            .and_then(|want| hits.iter().position(|hit| *hit == want));
        let (match_row, match_from, match_to) = at
            .and_then(|index| hits.get(index).copied())
            .and_then(|(row, from, to)| rows.get(row).map(|caption| (row, from, to, &caption.text)))
            .map(|(row, from, to, text)| (row as i32, byte_at(text, from), byte_at(text, to)))
            .unwrap_or((-1, 0, 0));
        CaptionTools {
            match_count: hits.len() as i32,
            match_index: at.map(|index| index as i32 + 1).unwrap_or(0),
            match_row,
            match_from,
            match_to,
            find_revision: self.find_revision,
            reveal_row: self.reveal_row,
            reveal_revision: self.reveal_revision,
            focus_row: self.focus_row,
            focus_caret: self.focus_caret,
            focus_select_all: self.focus_select_all,
            focus_revision: self.focus_revision,
            keywords: self.keyword_chips(studio),
            keyword_look: self.keyword_look as i32,
            keyword_looks: self.keyword_looks(studio),
            keyword_custom_color: studio.prefs.keyword_look_custom.color.as_str().into(),
            keyword_custom_plate: studio.prefs.keyword_look_custom.plate.as_str().into(),
            keyword_custom_scale: studio.prefs.keyword_look_custom.scale as f32,
            keyword_custom_bold: studio.prefs.keyword_look_custom.bold,
            fillers: self
                .fillers
                .iter()
                .map(|(word, count)| FillerChip {
                    word: word.clone().into(),
                    count: *count as i32,
                    on: !self.fillers_off.iter().any(|off| off == word),
                })
                .collect(),
            filler_total: self.filler_total as i32,
            filler_rows: self.filler_rows as i32,
            has_translation: self.translation_lane(studio).is_some(),
            lane: self.list_lane as i32,
            languages: caption_tools::LANGUAGE_NAMES
                .iter()
                .map(|name| (*name).into())
                .collect(),
            translating: self.translating,
            translate_stage: self.translate_stage.clone().into(),
            translate_message: self.translate_message.clone().into(),
        }
    }

    /// The captions the list's edits act on: those selected that are still
    /// there.
    fn chosen(&self, studio: &Studio) -> Vec<ItemId> {
        self.rows(studio)
            .into_iter()
            .map(|row| row.id)
            .filter(|id| self.list_selected.contains(id))
            .collect()
    }

    /// Follow a timeline press without seeking or giving the field keyboard focus.
    pub(crate) fn follow_clip(&mut self, studio: &Studio, id: &str) {
        let Some(target) = doc_view::parse::<ItemId>(id) else {
            return;
        };
        if !studio.selection.iter().any(|held| held == id) {
            self.list_selected.retain(|other| *other != target);
            return;
        }
        let Some(item) = doc_view::item(studio.doc(), target) else {
            return;
        };
        if doc_view::lane(studio.doc(), item.lane).is_none_or(|lane| lane.captions.is_none()) {
            if studio.selection.len() == 1 {
                self.list_selected.clear();
                self.list_anchor = None;
            }
            return;
        }
        let mut rows = self.rows(studio);
        if self.list_lane != LANE_ALL && !rows.iter().any(|row| row.id == target) {
            self.list_lane = LANE_ALL;
            self.recount_fillers(studio);
            rows = self.rows(studio);
        }
        let Some(index) = rows.iter().position(|row| row.id == target) else {
            return;
        };
        self.list_selected = studio
            .selection
            .iter()
            .filter_map(|s| doc_view::parse(s))
            .filter(|id| rows.iter().any(|row| row.id == *id))
            .collect();
        self.list_anchor = Some(index);
        self.focus_row = -1;
        self.reveal_row = index as i32;
        self.reveal_revision += 1;
    }

    /// A row clicked: the playhead to where the caption starts, and the
    /// selection as the keys held say.
    fn list_click(&mut self, studio: &mut Studio, index: usize, range: bool, toggle: bool) {
        let rows = self.rows(studio);
        let Some(row) = rows.get(index) else {
            return;
        };
        if range && let Some(anchor) = self.list_anchor.filter(|a| *a < rows.len()) {
            let (from, to) = (anchor.min(index), anchor.max(index));
            self.list_selected = rows[from..=to].iter().map(|row| row.id).collect();
        } else if toggle {
            if let Some(at) = self.list_selected.iter().position(|id| *id == row.id) {
                self.list_selected.remove(at);
            } else {
                self.list_selected.push(row.id);
            }
            self.list_anchor = Some(index);
        } else {
            self.list_selected = vec![row.id];
            self.list_anchor = Some(index);
        }
        studio.seek(row.start as f32);
        self.sync_selection(studio);
    }

    /// The timeline's selection follows the caption list's, so the text
    /// inspector edits every selected caption as one batch, the way the
    /// caption list of Jianying does.
    fn sync_selection(&self, studio: &mut Studio) {
        studio.selection = self.list_selected.iter().map(|id| id.to_string()).collect();
    }

    /// Puts the caret in `row` at the byte `caret`, all of its words
    /// selected when `select_all` is set, so typing goes on there.
    fn focus_in(&mut self, row: usize, caret: i32, select_all: bool) {
        self.focus_row = row as i32;
        self.focus_caret = caret;
        self.focus_select_all = select_all;
        self.focus_revision += 1;
    }

    /// The row's field text taken up and the row cut in two at the caret:
    /// the second part becomes a new caption after it, and the caret moves
    /// to the new caption's first character. A caret at the end of the
    /// words puts a new caption after the row instead.
    fn split_row(&mut self, studio: &mut Studio, index: usize, caret: usize, text: String) {
        if text.trim().is_empty() {
            return;
        }
        let rows = self.rows(studio);
        let Some(row) = rows.get(index) else {
            return;
        };
        let id = row.id;
        let old = row.text.clone();
        let at = text
            .char_indices()
            .take_while(|(byte, _)| *byte < caret)
            .count() as u32;
        let total = text.chars().count() as u32;
        let mut edits = Vec::new();
        if text != old {
            edits.push(CaptionEdit::SetText { item: id, text });
        }
        if at == 0 {
            if !edits.is_empty() {
                edit_captions(studio, edits);
            }
            return;
        }
        if at >= total {
            if !edits.is_empty() {
                edit_captions(studio, edits);
            }
            self.add_caption_after(studio, index);
            return;
        }
        edits.push(CaptionEdit::SplitAt {
            item: id,
            at_char: at,
        });
        let tail = studio
            .apply(Command::EditCaptions { edits })
            .and_then(|any| any.typed::<ItemId>());
        let Some(tail) = tail else {
            return;
        };
        let rows = self.rows(studio);
        if let Some(index) = rows.iter().position(|row| row.id == tail) {
            self.list_selected = vec![tail];
            self.list_anchor = Some(index);
            self.sync_selection(studio);
            self.focus_in(index, 0, false);
        }
    }

    /// The row joined onto the caption before it on the same lane: the
    /// row's field text is taken up first, and the caret ends where that
    /// second caption's words begin in the joined caption.
    fn join_row_prev(&mut self, studio: &mut Studio, index: usize, text: String) {
        let rows = self.rows(studio);
        let Some(row) = rows.get(index) else {
            return;
        };
        let Some(prev) = rows[..index]
            .iter()
            .rev()
            .find(|other| other.lane == row.lane)
        else {
            return;
        };
        let (prev_id, row_id) = (prev.id, row.id);
        let old = row.text.clone();
        let second_text = if !text.trim().is_empty() && text != old {
            text.clone()
        } else {
            old.clone()
        };
        let mut edits = Vec::new();
        if !text.trim().is_empty() && text != old {
            edits.push(CaptionEdit::SetText { item: row_id, text });
        }
        edits.push(CaptionEdit::Merge { item: prev_id });
        edit_captions(studio, edits);
        let rows = self.rows(studio);
        if let Some(index) = rows.iter().position(|other| other.id == prev_id) {
            let merged = &rows[index].text;
            // The second caption's words come last in the joined text.
            let second_chars = second_text.trim_start().chars().count();
            let lead = merged.chars().count().saturating_sub(second_chars);
            let caret = byte_at(merged, lead);
            self.list_selected = vec![prev_id];
            self.list_anchor = Some(index);
            self.sync_selection(studio);
            self.focus_in(index, caret, false);
        }
    }

    /// A new caption put after the row at `index`, on the same lane: in
    /// the free gap after it when one is wide enough, at the end of the
    /// lane otherwise; its words are selected so typing replaces them.
    fn add_caption_after(&mut self, studio: &mut Studio, index: usize) {
        let rows = self.rows(studio);
        let Some(row) = rows.get(index).cloned() else {
            return;
        };
        if studio.lane_locked(row.lane) {
            studio.notify(&t("captions.laneLocked"), true);
            return;
        }
        let next_start = rows
            .iter()
            .filter(|other| {
                other.lane == row.lane && other.id != row.id && other.start > row.end + 0.05
            })
            .map(|other| other.start)
            .fold(f64::INFINITY, f64::min);
        let (start, len) = if next_start.is_finite() && next_start - row.end >= 0.4 {
            (row.end, (next_start - row.end).min(1.5))
        } else {
            let last = rows
                .iter()
                .filter(|other| other.lane == row.lane)
                .map(|other| other.end)
                .fold(row.end, f64::max);
            (last, 1.5)
        };
        let Some(at) = concat_doc::Tick::from_display_seconds(start) else {
            return;
        };
        let Some(len) = concat_doc::Tick::from_display_seconds(len)
            .and_then(|t| concat_doc::TickLen::try_from(t.get()).ok())
        else {
            return;
        };
        let look = studio
            .doc()
            .lanes
            .get(row.lane)
            .and_then(|lane| lane.captions.clone())
            .unwrap_or_else(|| {
                let (base, scale) = caption_base(studio);
                let placed = self.look();
                concat_host::captions::caption_look((placed.0, placed.1 * scale), base.as_ref())
            });
        let cue = Cue {
            start: at,
            len,
            words: t("captions.newCaption"),
            times: Vec::new(),
            heard: None,
        };
        let created = studio
            .apply(Command::PlaceCaptions {
                cues: vec![cue],
                look,
                lane: Some(row.lane),
            })
            .and_then(|any| any.typed::<ItemId>());
        let rows = self.rows(studio);
        let at = created
            .and_then(|id| rows.iter().position(|other| other.id == id))
            .or_else(|| rows.iter().rposition(|other| other.lane == row.lane));
        if let Some(index) = at {
            let id = rows[index].id;
            self.list_selected = vec![id];
            self.list_anchor = Some(index);
            self.sync_selection(studio);
            studio.seek(rows[index].start as f32);
            self.focus_in(index, 0, true);
        }
        studio.notify(&t("captions.addedOne"), false);
    }

    /// The caption list's rows as the window draws them.
    pub fn list_data(&self, studio: &Studio) -> Vec<CaptionRowData> {
        self.rows(studio)
            .into_iter()
            .map(|row| CaptionRowData {
                id: row.id.to_string().into(),
                time: caption_time(row.start).into(),
                start: row.start as f32,
                end: row.end as f32,
                text: row.text.as_str().into(),
                selected: self.list_selected.contains(&row.id),
            })
            .collect()
    }

    /// How many rows of the caption list are selected and still there.
    pub fn selected_count(&self, studio: &Studio) -> usize {
        self.list_data(studio)
            .iter()
            .filter(|row| row.selected)
            .count()
    }

    /// A SubRip file's cues as captions where the file times them, with
    /// the sheet's look: one batch, one undo step. A file that is not
    /// UTF-8 is read as best it can be.
    fn import_srt(&mut self, studio: &mut Studio, path: &Path) {
        let cues = std::fs::read(path)
            .map_err(|error| error.to_string())
            .map(|bytes| srt::parse(&String::from_utf8_lossy(&bytes)));
        let cues = match cues {
            Ok(cues) => cues,
            Err(error) => {
                log::warn!(
                    "captions: reading the subtitles in {} failed: {error}; no captions were placed",
                    crate::studio::file_name_of(&path.to_string_lossy())
                );
                self.message = tf("captions.couldNotReadSubtitles", &[&error]);
                return;
            }
        };
        let (base, scale) = caption_base(studio);
        let look = (self.look().0, self.look().1 * scale);
        let count = cues
            .iter()
            .filter(|cue| !cue.text.trim().is_empty())
            .count();
        let commands = srt_commands(cues, look, base.as_ref());
        if commands.is_empty() {
            self.message = t("captions.noSubtitlesInFile");
            return;
        }
        self.open = false;
        log::info!(
            "captions: placed {count} captions from the subtitles in {}",
            crate::studio::file_name_of(&path.to_string_lossy())
        );
        let _told = crate::studio::Asked::told();
        studio.apply(Command::Batch { commands });
        studio.notify(&tf("captions.addedCaptions", &[&count]), false);
    }

    /// Asks where to write the captions, offering the project's folder
    /// and its name. A phone has no such dialog: the file is written
    /// beside the project under a name nothing there has, and handed to
    /// the phone to put where its file manager shows it.
    fn ask_export_srt(&mut self, studio: &mut Studio) {
        if export_lane(studio).is_none() {
            self.message = t("captions.noCaptionsToExport");
            return;
        }
        let name = format!("{}.srt", file_stem(studio));
        // No project, no project folder: Documents, as anywhere else a
        // file is written with nothing better to offer.
        let folder = studio
            .session
            .as_ref()
            .map(|session| PathBuf::from(session.path()))
            .unwrap_or_else(|| PathBuf::from(crate::studio::home_folder("Documents")));
        let title = t("captions.exportSrt");
        let family = t("captions.subRipSubtitles");
        crate::host::after_dialog(
            move || {
                let chosen = crate::platform::save_file(
                    &title,
                    &folder,
                    &name,
                    (family.as_str(), &["srt"]),
                )?;
                Some(
                    if chosen
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("srt"))
                    {
                        chosen
                    } else {
                        chosen.with_extension("srt")
                    },
                )
            },
            |studio, _, _, path| studio.handle(Msg::Captions(CaptionsMsg::ExportSrtTo(path))),
        );
    }

    /// Writes the captions to `path` as SubRip, and says how many and
    /// where.
    fn export_srt(&mut self, studio: &mut Studio, path: &Path) {
        let Some(lane) = export_lane(studio) else {
            self.message = t("captions.noCaptionsToExport");
            return;
        };
        let cues = srt::title_cues(studio.doc(), Some(lane.lane));
        if let Err(error) = std::fs::write(path, srt::write(&cues)) {
            log::warn!(
                "captions: writing the subtitles to {} failed: {error}; nothing was exported",
                crate::studio::file_name_of(&path.to_string_lossy())
            );
            self.message = tf("captions.couldNotWriteSubtitles", &[&error]);
            return;
        }
        log::info!(
            "captions: exported {} captions to {}",
            cues.len(),
            crate::studio::file_name_of(&path.to_string_lossy())
        );
        self.open = false;
        let count = cues.len();
        // Which lane was written goes without saying when it was the
        // selected title's, or the only lane with titles; otherwise the
        // notice says it was the busiest, and how to pick another.
        let busiest = lane.busiest && srt::title_lanes(studio.doc()) > 1;
        // Each key spelled out where it is used: scripts/locales.py finds
        // the strings the source asks for by reading it.
        let place = path.display().to_string();
        let said = if busiest {
            tf("captions.exportedBusiestLane", &[&count, &place])
        } else {
            tf("captions.exportedCaptions", &[&count, &place])
        };
        studio.notify(&said, false);
    }

    /// The sheet opened afresh. `clip` is the clip it was opened on, if
    /// any: the switch starts on when that clip has sound, or when a clip's
    /// menu asked for its voice (`voice`), in which case a clip without
    /// sound falls to the first clip that has some.
    /// On a desk the panel is the library's Captions page, not a sheet:
    /// the library is put in the dock if it was taken out, and turned to
    /// that page. A window too narrow for the library beside the work
    /// keeps the sheet.
    fn show_in_library(&mut self, studio: &mut Studio) {
        if studio.compact {
            return;
        }
        self.open = false;
        if !studio.dock.contains(crate::ui::PaneKind::Media) {
            crate::add_pane(studio, crate::ui::PaneKind::Media);
            studio.remember_layout_soon();
        }
        studio.captions_jump += 1;
    }

    fn open_on(&mut self, studio: &Studio, clip: Option<String>, voice: bool) {
        let installed = installed(&studio.settings.transcribers);
        let model = installed.iter().position(|model| model.active).unwrap_or(0);
        let sources = sources(studio);
        let sounding = clip.filter(|id| sources.iter().any(|source| &source.id == id));
        // A timeline with sound is captioned from its sound: the script is
        // for one that has none, or for whoever turns the switch off.
        let from_voice = voice || !sources.is_empty();
        // No one clip was meant, so all of them are.
        let every = sounding.is_none();
        let clip = sounding.or_else(|| {
            from_voice
                .then(|| sources.first().map(|source| source.id.clone()))
                .flatten()
        });
        *self = CaptionsPane {
            open: true,
            from_voice,
            clip,
            every,
            chosen_with: studio.sole_selection(),
            model,
            // A code the list no longer has is heard instead.
            language: studio
                .prefs
                .caption_language
                .clone()
                .filter(|code| language_row(Some(code)) > 0),
            timings: std::mem::take(&mut self.timings),
            shown: self.shown,
            focus_row: self.focus_row,
            focus_caret: self.focus_caret,
            focus_select_all: self.focus_select_all,
            focus_revision: self.focus_revision,
            ..CaptionsPane::default()
        };
    }

    /// The clip the panel transcribes, and the one its list shows - the
    /// same answer for both, so it never runs a clip it is not showing.
    /// The editor stays live under the panel: a clip with sound selected
    /// since the panel's clip was chosen is the one meant now, and is
    /// taken. Otherwise the chosen clip while it is still on the timeline
    /// with sound, and none - nothing to run - when it is not.
    fn subject_clip(&self, studio: &Studio, sources: &[Source]) -> Option<String> {
        follow_selection(
            studio.sole_selection(),
            self.chosen_with.as_deref(),
            self.clip.as_deref(),
            |id| sources.iter().any(|source| source.id == id),
        )
    }

    /// Whether the run is over every clip with sound: the first row is
    /// chosen, the timeline has more than one, and no clip with sound has
    /// been selected since - that one is the one meant, as it is for a
    /// chosen clip.
    fn every_now(&self, studio: &Studio, sources: &[Source]) -> bool {
        self.every
            && every_row(sources.len()) == 1
            && newly_selected(studio.sole_selection(), self.chosen_with.as_deref(), |id| {
                sources.iter().any(|source| source.id == id)
            })
            .is_none()
    }

    /// Where a caption sits and its size, before its style's own: low on
    /// the frame, at the middle size. Moved and sized after on the canvas.
    fn look(&self) -> (f64, f64) {
        (CAPTION_OFFSETS[0], CAPTION_SIZES[1])
    }

    /// The script as titles, one after another from the playhead.
    fn run_script(&mut self, studio: &mut Studio) {
        let lines = script_captions(&self.text);
        if lines.is_empty() {
            self.message = t("captions.nothingToCaptionYet");
            return;
        }
        let (base, scale) = caption_base(studio);
        let look = (self.look().0, self.look().1 * scale);
        let mut at = f64::from(studio.playhead);
        let cues: Vec<Cue> = lines
            .into_iter()
            .map(|(text, seconds)| {
                let cue = Cue {
                    start: doc_view::tick(at),
                    len: doc_view::len(seconds),
                    words: text,
                    times: Vec::new(),
                    heard: None,
                };
                at += seconds;
                cue
            })
            .collect();
        let count = cues.len();
        let commands: Vec<Command> = place_captions(cues, look, base.as_ref())
            .into_iter()
            .collect();
        self.open = false;
        log::info!(
            "captions: placed {count} captions from a script, from {:.2} s",
            studio.playhead
        );
        let _told = crate::studio::Asked::told();
        studio.apply(Command::Batch { commands });
        studio.notify(&tf("captions.addedCaptions", &[&count]), false);
    }

    /// The sheet's clip through the transcriber on a worker, reporting into
    /// the sheet as it goes.
    /// Begins a run over the timeline's sound: every clip with sound, or
    /// the one the panel shows.
    fn run_sound(&mut self, studio: &mut Studio) {
        let sources = sources(studio);
        let queue: VecDeque<String> = if self.every_now(studio, &sources) {
            sources.iter().map(|source| source.id.clone()).collect()
        } else {
            // The clip the panel shows, and no other: see `subject_clip`.
            self.subject_clip(studio, &sources).into_iter().collect()
        };
        if queue.is_empty() {
            self.message = t("captions.clipNoLongerTimeline");
            return;
        }
        if installed(&studio.settings.transcribers)
            .get(self.model)
            .is_none()
        {
            self.message = t("captions.downloadTranscriberModelFirst");
            return;
        }
        self.cues.clear();
        self.total = queue.len();
        self.done = 0;
        self.missed = 0;
        self.windows_done = 0.0;
        self.windows_all = queue
            .iter()
            .filter_map(|id| studio.clip(id))
            .map(|clip| windows_in(heard_seconds(clip)))
            .sum();
        self.queue = queue;
        self.message.clear();
        self.advance(studio);
    }

    /// Starts on the next clip of the run that can be started, and when
    /// there is none left lays down what the run heard.
    fn advance(&mut self, studio: &mut Studio) {
        while let Some(id) = self.queue.pop_front() {
            match self.run_clip(studio, &id) {
                Ok(()) => return,
                Err(why) => {
                    log::warn!("captions: a clip was not started on: {why}");
                    self.missed += 1;
                    self.done += 1;
                    self.message = why;
                }
            }
        }
        self.running = false;
        let (base, scale) = caption_base(studio);
        let look = self.look();
        let look = (look.0, look.1 * scale);
        let cues = std::mem::take(&mut self.cues);
        let count = cues
            .iter()
            .filter(|cue| !cue.words.trim().is_empty())
            .count();
        let Some(command) = place_captions(cues, look, base.as_ref()) else {
            if self.missed > 0 {
                // Nothing to show for the run, and a reason: the panel
                // says it, and the notice when the panel is not there to.
                if !self.open {
                    studio.notify(&self.message, true);
                }
            } else {
                self.open = false;
                log::info!("captions: placed none · nothing was said");
                studio.notify(&t("captions.nothingSaidClip"), true);
            }
            return;
        };
        self.open = false;
        self.message.clear();
        log::info!(
            "captions: placed {count} captions from {} of {} clips",
            self.total - self.missed,
            self.total
        );
        let _told = crate::studio::Asked::told();
        studio.apply(command);
        if self.missed > 0 {
            studio.notify(
                &tf("captions.addedCaptionsMissed", &[&count, &self.missed]),
                true,
            );
        } else {
            studio.notify(&tf("captions.addedCaptions", &[&count]), false);
        }
    }

    /// Starts the transcriber on one clip, or says why it cannot be.
    fn run_clip(&mut self, studio: &mut Studio, id: &str) -> Result<(), String> {
        let Some(clip) = studio.clip(id).cloned() else {
            return Err(t("captions.clipNoLongerTimeline"));
        };
        let Some(media) = doc_view::media_of(studio.committed(), &clip).cloned() else {
            return Err(t("captions.clipHasNoFile"));
        };
        let stream = match &clip.content {
            concat_doc::model::Content::Media(cut) => cut.stream,
            _ => None,
        };
        let speed = doc_view::speed(&clip);
        let window = heard_seconds(&clip);
        let Some((model, megabytes)) = installed(&studio.settings.transcribers)
            .get(self.model)
            .map(|model| (model.id.clone(), model.megabytes))
        else {
            return Err(t("captions.downloadTranscriberModelFirst"));
        };
        let request = concat_speech::transcribe::TranscribeRequest {
            mandarin_context: self.mandarin_context.clone(),
            path: media.path.clone(),
            audio_stream: stream,
            source_start: doc_view::in_point_s(&clip),
            window,
            model_id: model.clone(),
            language: if model == concat_speech::chinese::ASR {
                Some("zh".into())
            } else if concat_speech::transcribe::english_only(&model) {
                None
            } else {
                self.language.clone()
            },
        };
        let dirs = studio.host.dirs.clone();
        let transcriber = Arc::clone(&studio.host.transcriber);
        // The run as the bar lays it out: the sound read in at a few
        // hundred times its length, the model loaded unless it still is,
        // and whisper a window at a time - at the pace the last run on
        // this model measured, or the estimate by its size.
        let windows = windows_in(request.window);
        let learned = self.timings.get(&model);
        let loaded = studio.host.transcriber.loaded_model().as_deref() == Some(model.as_str());
        let load = if loaded {
            0.0
        } else {
            learned.load.unwrap_or(0.5 + megabytes / 400.0)
        };
        // The fast model hears thirty seconds in under a second on a
        // laptop's CPU, whatever its size on disk.
        let per_window = learned
            .per_unit
            .unwrap_or(if model == concat_speech::parakeet::ID {
                FAST_WINDOW_SECONDS
            } else {
                0.3 + megabytes * WINDOW_SECONDS_PER_MB
            });
        self.pace = Pace::new(vec![
            (Stage::Reading, 0.2 + request.window as f32 / 400.0),
            (Stage::Loading, load),
            (Stage::Working, windows * per_window),
        ]);
        self.subject = Some(Subject {
            clip: id.parse().ok(),
            start: doc_view::start_s(&clip),
            speed,
            model,
            windows,
        });
        self.running = true;
        self.message.clear();
        let epoch = crate::host::project_epoch();
        spawn_long_in_project(
            move || {
                let report = move |stage: JobStage| {
                    on_ui_in_project(epoch, move |studio, _, _| {
                        studio.handle(Msg::Captions(CaptionsMsg::Progress(stage)));
                    });
                };
                // In a process of its own where the machine can start one:
                // whisper failing there costs the captions one run and never
                // the editor (#673, #736, #715). CONCAT_TRANSCRIBE_IN_PROCESS
                // keeps it here.
                if std::env::var_os("CONCAT_TRANSCRIBE_IN_PROCESS").is_none()
                    && let Ok(program) = std::env::current_exe()
                    && let Some(heard) =
                        concat_speech::apart::transcribe(&program, &dirs, &request, report)
                {
                    return heard;
                }
                transcriber.transcribe(&dirs, &request, report)
            },
            |studio, _, _, result| studio.handle(Msg::Captions(CaptionsMsg::Finished(result))),
        );
        Ok(())
    }

    /// This worker always uses Mandarin, including mixed English phrases.
    fn mandarin(&self, studio: &Studio) -> bool {
        installed(&studio.settings.transcribers)
            .get(self.model)
            .is_some_and(|model| model.id == concat_speech::chinese::ASR)
    }

    fn english_only(&self, studio: &Studio) -> bool {
        installed(&studio.settings.transcribers)
            .get(self.model)
            .is_some_and(|model| concat_speech::transcribe::english_only(&model.id))
    }

    /// The sheet's language list: "Auto-detect", then every language
    /// whisper knows by its own name. An English-only model hears English
    /// and nothing else, so its list is English alone, and is not a choice.
    /// Empty while the sheet is closed, which is most of the time.
    pub fn language_rows(&self, studio: &Studio) -> Vec<slint::SharedString> {
        if !self.open && !self.shown {
            return Vec::new();
        }
        if self.mandarin(studio) {
            return vec!["中文".into()];
        }
        if self.english_only(studio) {
            return vec![ENGLISH.into()];
        }
        std::iter::once(t("captions.autoDetect").into())
            .chain(
                concat_speech::transcribe::LANGUAGES
                    .iter()
                    .map(|(_, name)| (*name).into()),
            )
            .collect()
    }

    /// The sheet as Slint shows it.
    pub fn data(&self, studio: &Studio) -> CaptionsSheetData {
        let sources = if self.open || self.shown {
            sources(studio)
        } else {
            Vec::new()
        };
        let first = every_row(sources.len());
        let source = if self.every_now(studio, &sources) {
            0
        } else {
            self.subject_clip(studio, &sources)
                .and_then(|id| sources.iter().position(|source| source.id == id))
                .map_or(-1, |index| (index + first) as i32)
        };
        let labels: Vec<slint::SharedString> = (first == 1)
            .then(|| t("captions.everyClip").into())
            .into_iter()
            .chain(sources.into_iter().map(|source| source.label.into()))
            .collect();
        // One clip's bar, where it sits in the run's.
        let windows = self.subject.as_ref().map_or(0.0, |subject| subject.windows);
        let (before, share) = within(self.windows_done, windows, self.windows_all);
        let rest = (self.windows_all - self.windows_done - windows).max(0.0);
        let left = match self.subject.as_ref() {
            _ if self.pace.left < 0.0 => -1.0,
            _ if rest <= 0.0 => self.pace.left,
            Some(subject) => match self.timings.get(&subject.model).per_unit {
                Some(per) => self.pace.left + rest * per,
                None => -1.0,
            },
            None => -1.0,
        };
        let language_fixed = self.english_only(studio) || self.mandarin(studio);
        CaptionsSheetData {
            open: self.open,
            from_voice: self.from_voice,
            sources: std::rc::Rc::new(slint::VecModel::from(labels)).into(),
            source,
            text: self.text.as_str().into(),
            mandarin: self.mandarin(studio),
            mandarin_context: self.mandarin_context.as_str().into(),
            model: self.model as i32,
            language: if language_fixed {
                0
            } else {
                language_row(self.language.as_deref()) as i32
            },
            language_fixed,
            split: self.split as i32,
            running: self.running,
            progress: before + share * self.pace.floor,
            ceiling: before + share * self.pace.ceiling,
            step: self.pace.step,
            left,
            stage: match self.pace.stage() {
                Some(Stage::Loading) => t("captions.loadingTheModel"),
                Some(Stage::Working) if self.total > 1 => tf(
                    "captions.transcribingClipOf",
                    &[&(self.done + 1).min(self.total), &self.total],
                ),
                Some(Stage::Working) => t("captions.transcribing"),
                _ => t("captions.readingTheSound"),
            }
            .into(),
            ready: !installed(&studio.settings.transcribers).is_empty(),
            message: self.message.as_str().into(),
        }
    }
}

/// English, as the language list names it.
const ENGLISH: &str = "English";

/// The language list's row for `code`: 0, "Auto-detect", for none and
/// for a code the list does not have.
fn language_row(code: Option<&str>) -> usize {
    code.and_then(|code| {
        concat_speech::transcribe::LANGUAGES
            .iter()
            .position(|(known, _)| *known == code)
    })
    .map_or(0, |index| index + 1)
}

/// The language at row `index` of the list; `None` for "Auto-detect" and
/// for a row past its end.
fn language_at(index: i32) -> Option<String> {
    usize::try_from(index)
        .ok()
        .and_then(|row| row.checked_sub(1))
        .and_then(|row| concat_speech::transcribe::LANGUAGES.get(row))
        .map(|(code, _)| (*code).to_owned())
}

/// Imported cues keep the file's timing, including captions shorter than
/// generated speech segments. The title command applies the engine's minimum
/// clip duration where needed.
fn srt_commands(cues: Vec<srt::Cue>, look: (f64, f64), base: Option<&Title>) -> Vec<Command> {
    place_captions(concat_host::srt::to_captions(cues), look, base)
        .into_iter()
        .collect()
}

/// The lane an SRT export writes out.
pub(crate) struct ExportLane {
    pub(crate) lane: LaneId,
    /// Chosen as the lane with the most titles, not by a selected title.
    pub(crate) busiest: bool,
}

/// The lane whose titles are written out as captions: the selected
/// title's; or with no title selected, the lane with the most titles -
/// captions come many to a lane, a title card one or two, and nothing
/// else in the document tells them apart (see `srt::busiest_title_lane`).
/// None when the timeline has no title.
pub(crate) fn export_lane(studio: &Studio) -> Option<ExportLane> {
    let selected = studio
        .sole_selection()
        .and_then(|id| studio.clip(&id))
        .filter(|clip| studio.kind(clip) == Kind::Text)
        .map(|clip| clip.lane);
    match selected {
        Some(lane) => Some(ExportLane {
            lane,
            busiest: false,
        }),
        None => srt::busiest_title_lane(studio.doc()).map(|lane| ExportLane {
            lane,
            busiest: true,
        }),
    }
}

/// The name an export is offered under: the project's, as one file name,
/// or "captions" with no project or no usable name.
fn file_stem(studio: &Studio) -> String {
    let name = studio
        .session
        .as_ref()
        .map(|session| session.name().to_owned())
        .unwrap_or_default();
    let stem: String = name
        .trim()
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let stem = stem.trim_matches(|c: char| c == '.' || c.is_whitespace());
    if stem.is_empty() {
        "captions".to_owned()
    } else {
        stem.to_owned()
    }
}

/// [`CaptionsPane::subject_clip`] with the studio taken out: `selected`
/// the sole selection, `chosen_with` the selection when `clip` was chosen,
/// and `sounds` whether a clip is on the timeline with sound.
fn follow_selection(
    selected: Option<String>,
    chosen_with: Option<&str>,
    clip: Option<&str>,
    sounds: impl Fn(&str) -> bool,
) -> Option<String> {
    if let Some(selected) = newly_selected(selected, chosen_with, &sounds) {
        return Some(selected);
    }
    clip.filter(|id| sounds(id)).map(str::to_owned)
}

/// The clip with sound selected since the panel's choice was made, when
/// one has been: `selected` the sole selection now, `chosen_with` what it
/// was then.
fn newly_selected(
    selected: Option<String>,
    chosen_with: Option<&str>,
    sounds: impl Fn(&str) -> bool,
) -> Option<String> {
    selected
        .filter(|id| sounds(id))
        .filter(|id| Some(id.as_str()) != chosen_with)
}

/// How many rows the clip list has before its clips: one, "Every clip
/// with sound", when there is more than one clip to mean by it.
fn every_row(clips: usize) -> usize {
    usize::from(clips > 1)
}

/// The seconds of its file a clip plays, which is what is heard of it.
fn heard_seconds(clip: &concat_doc::model::Item) -> f64 {
    doc_view::covered(clip).map_or_else(
        || doc_view::len_s(clip) * doc_view::speed(clip).abs(),
        |(_, span)| doc_view::dur_secs(span).abs(),
    )
}

/// The thirty-second windows the transcriber reads `seconds` of sound in.
fn windows_in(seconds: f64) -> f32 {
    (seconds / 30.0).ceil().max(1.0) as f32
}

/// Where one clip's bar sits in a run's: the part of the run before it,
/// and the part that is it, by their windows. The whole bar when the run
/// is the one clip.
fn within(done: f32, clip: f32, all: f32) -> (f32, f32) {
    if all <= 0.0 || clip >= all {
        return (0.0, 1.0);
    }
    ((done / all).clamp(0.0, 1.0), (clip / all).clamp(0.0, 1.0))
}

/// A clip on the timeline whose voice can be captioned, as the sheet's
/// list shows it.
struct Source {
    id: String,
    label: String,
}

/// The clips on the current timeline that have sound, in the order they
/// play: an audio clip, or a video whose file has an audio stream.
fn sources(studio: &Studio) -> Vec<Source> {
    let doc = studio.doc();
    let mut clips: Vec<_> = doc_view::items(doc)
        .into_iter()
        .filter(|(_, clip)| studio.clip_has_sound(clip))
        .map(|(id, clip)| {
            let name = doc_view::media_of(doc, clip)
                .map_or(clip.name.as_str(), |media| media.name.as_str());
            (clip.start, id, name.to_owned())
        })
        .collect();
    clips.sort_by_key(|(start, id, _)| (*start, *id));
    clips
        .into_iter()
        .map(|(start, id, name)| Source {
            id: id.to_string(),
            label: source_label(&name, doc_view::secs(start)),
        })
        .collect()
}

/// A clip as the list names it: its file and where it starts on the
/// timeline, so two clips of one file are told apart.
fn source_label(name: &str, start: f64) -> String {
    let seconds = start.max(0.0).floor() as u64;
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{name} · {hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{name} · {minutes}:{seconds:02}")
    }
}

/// The look captions are set in, before their own size and place: the
/// picked caption style's, with its words' looks, and the style's own
/// size as a multiple of the middle one.
pub(crate) fn caption_base(studio: &Studio) -> (Option<Title>, f64) {
    match picked_style(studio) {
        Some(style) => (Some(style.title(CAPTION_SIZES[1])), style.size),
        None => (None, 1.0),
    }
}

/// How heard words are laid on screen: the picked style's layout - a
/// short line for a text preset - or the one the sheet's words-on-screen
/// row picks over it.
fn caption_layout(studio: &Studio, row: usize) -> Layout {
    let base = picked_style(studio).map_or(Layout::SHORT, |style| style.layout);
    let over = match row {
        1 => Layout::SHORT,
        2 => Layout::TWO_LINES,
        3 => Layout::ONE_WORD,
        _ => return base,
    };
    base.with(LayoutChange::of(over))
}

/// The lines heard laid out afresh in `layout`: each run of lines that
/// carry their words cut again from the words, any line without kept as
/// it is.
fn in_split(segments: Vec<Segment>, split: Layout) -> Vec<Segment> {
    let mut out = Vec::new();
    let mut words = Vec::new();
    for segment in segments {
        if segment.words.is_empty() {
            out.extend(captions(&std::mem::take(&mut words), split));
            out.push(segment);
        } else {
            words.extend(segment.words);
        }
    }
    out.extend(captions(&words, split));
    out
}

/// The style captions are first set in, before one is picked.
const FIRST_STYLE: &str = "concat.classic";

/// The caption style the sheet shows as picked and captions are set in:
/// the one remembered, while it is still installed, else Classic.
pub fn caption_style_id(studio: &Studio) -> &str {
    studio
        .prefs
        .caption_look
        .as_deref()
        .filter(|id| concat_host::caption_styles::find(&studio.host.dirs, id).is_some())
        .unwrap_or(FIRST_STYLE)
}

/// The picked caption style itself.
fn picked_style(studio: &Studio) -> Option<CaptionPackage> {
    concat_host::caption_styles::find(&studio.host.dirs, caption_style_id(studio))
}

/// Longest a caption line gets before it is wrapped: about what two lines
/// of broadcast subtitle hold, and what a reader takes in at a glance.
const CAPTION_CHARS: usize = 42;

/// A script as caption lines, each with how long it stays up: a line's
/// reading time at [`CHARS_PER_SECOND`], held to one second at least so
/// a short word is not a flicker, and seven at most so a long line does
/// not hang. A line break in the script is a break the author asked for;
/// within a paragraph a sentence is a caption, and a long sentence wraps
/// at its words.
fn script_captions(text: &str) -> Vec<(String, f64)> {
    text.lines()
        .flat_map(sentences)
        .flat_map(|sentence| wrap_caption(&sentence))
        .map(|line| {
            let seconds =
                (line.chars().count() as f64 / f64::from(CHARS_PER_SECOND)).clamp(1.0, 7.0);
            (line, seconds)
        })
        .collect()
}

/// A paragraph's sentences. A full stop, question or exclamation mark ends
/// one when it is followed by space or by the end - so "3.5" and "e.g." hold
/// together - and the CJK marks end one on their own.
fn sentences(paragraph: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut chars = paragraph.chars().peekable();
    while let Some(ch) = chars.next() {
        current.push(ch);
        let ends = match ch {
            '。' | '！' | '？' => true,
            '.' | '!' | '?' => chars.peek().is_none_or(|next| next.is_whitespace()),
            _ => false,
        };
        if ends {
            let sentence = current.trim();
            if !sentence.is_empty() {
                out.push(sentence.to_owned());
            }
            current.clear();
        }
    }
    let rest = current.trim();
    if !rest.is_empty() {
        out.push(rest.to_owned());
    }
    out
}

/// A sentence in lines of at most [`CAPTION_CHARS`], broken between words;
/// a word longer than a line, or a run of CJK with no spaces, is broken
/// where it must be.
fn wrap_caption(sentence: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut line_chars = 0;
    for word in sentence.split_whitespace() {
        let word_chars = word.chars().count();
        if line_chars > 0 && line_chars + 1 + word_chars > CAPTION_CHARS {
            lines.push(std::mem::take(&mut line));
            line_chars = 0;
        }
        if word_chars > CAPTION_CHARS {
            let mut piece = String::new();
            for ch in word.chars() {
                piece.push(ch);
                if piece.chars().count() == CAPTION_CHARS {
                    lines.push(std::mem::take(&mut piece));
                }
            }
            line = piece;
            line_chars = line.chars().count();
            continue;
        }
        if line_chars > 0 {
            line.push(' ');
            line_chars += 1;
        }
        line.push_str(word);
        line_chars += word_chars;
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

/// Every caption of the timeline showing, in time order.
fn all_rows(studio: &Studio) -> Vec<CaptionRow> {
    let doc = studio.doc();
    doc.view
        .showing
        .map(|sequence| caption_rows(doc, sequence, None))
        .unwrap_or_default()
}

/// The caption list's edits as one step.
fn edit_captions(studio: &mut Studio, edits: Vec<CaptionEdit>) {
    studio.apply(Command::EditCaptions { edits });
}

/// The word of `text` a caret at byte `caret` is in, or the next one
/// when it is between words, counted as whitespace parts them.
fn word_at(text: &str, caret: usize) -> Option<usize> {
    let at = text
        .char_indices()
        .take_while(|(byte, _)| *byte < caret)
        .count() as u32;
    let spans = concat_doc::model::word_spans(text);
    spans
        .iter()
        .position(|(_, from, to)| at >= *from && at <= *to)
        .or_else(|| spans.iter().position(|(_, from, _)| *from >= at))
}

/// Where a caption starts, as the list shows it: minutes, seconds and
/// hundredths.
fn caption_time(seconds: f64) -> String {
    let hundredths = (seconds.max(0.0) * 100.0).round() as u64;
    format!(
        "{}:{:02}.{:02}",
        hundredths / 6000,
        hundredths / 100 % 60,
        hundredths % 100
    )
}

#[cfg(test)]
mod tests {
    use super::{every_row, newly_selected, script_captions, source_label, within};

    /// A file's cues land as one edit, a short one and a two-line one
    /// kept as they were, and the captions written out read back as the
    /// file's own cues.
    #[test]
    fn imported_srt_preserves_short_cues_and_multiline_text() {
        let cues = crate::srt::parse(
            "1\n00:00:01,000 --> 00:00:01,100\nOlá\nAção\n\n2\n00:00:02,000 --> 00:00:03,000\nFim\n",
        );
        let commands = super::srt_commands(cues.clone(), (0.35, 0.04), None);
        assert_eq!(commands.len(), 1, "one edit, so one undo takes them all");
        let mut bench = crate::doc_view::bench::Bench::new();
        bench.apply(&concat_doc::commands::Command::Batch { commands });
        let exported = crate::srt::write(&crate::srt::title_cues(bench.doc(), None));
        assert_eq!(crate::srt::parse(&exported), cues);
        assert_eq!(crate::srt::title_cues(bench.doc(), None).len(), 2);
    }

    /// The panel floats over a live editor: a clip with sound selected
    /// since the panel's clip was chosen is the one it shows and runs; a
    /// pick from its list holds until the selection moves again; and a
    /// chosen clip gone from the timeline is not run unseen.
    #[test]
    fn the_captioned_clip_follows_a_new_selection_of_a_clip_with_sound() {
        let sounds = |id: &str| ["a", "b", "c"].contains(&id);
        let follow = |selected: Option<&str>, chosen_with: Option<&str>, clip: Option<&str>| {
            super::follow_selection(selected.map(str::to_owned), chosen_with, clip, sounds)
        };
        // Opened on A, A still selected: A.
        assert_eq!(
            follow(Some("a"), Some("a"), Some("a")).as_deref(),
            Some("a")
        );
        // B selected on the timeline since: B.
        assert_eq!(
            follow(Some("b"), Some("a"), Some("a")).as_deref(),
            Some("b")
        );
        // C picked from the list with B selected: C, until the selection moves.
        assert_eq!(
            follow(Some("b"), Some("b"), Some("c")).as_deref(),
            Some("c")
        );
        // A title selected - no sound - leaves the choice alone.
        assert_eq!(
            follow(Some("t"), Some("b"), Some("c")).as_deref(),
            Some("c")
        );
        // The chosen clip deleted: nothing to run, rather than a clip unseen.
        assert_eq!(follow(None, None, Some("gone")), None);
    }

    /// Row 0 is "Auto-detect", and a language's row reads back as the
    /// same language; a code the list lacks, or a row past it, is heard.
    #[test]
    fn every_clip_is_offered_only_when_there_is_more_than_one() {
        assert_eq!(every_row(0), 0);
        assert_eq!(every_row(1), 0);
        assert_eq!(every_row(12), 1);
    }

    #[test]
    fn a_clip_selected_since_the_choice_is_the_one_meant_over_every_clip() {
        let sounds = |id: &str| id != "title";
        // Nothing selected since: the choice stands.
        assert_eq!(newly_selected(None, None, sounds), None);
        assert_eq!(newly_selected(Some("a".into()), Some("a"), sounds), None);
        // A clip with sound picked on the timeline since is meant instead.
        assert_eq!(
            newly_selected(Some("b".into()), Some("a"), sounds).as_deref(),
            Some("b")
        );
        // One without sound is not.
        assert_eq!(
            newly_selected(Some("title".into()), Some("a"), sounds),
            None
        );
    }

    #[test]
    fn a_clips_bar_sits_in_its_runs_by_the_sound_in_each() {
        // One clip is the whole bar.
        assert_eq!(within(0.0, 4.0, 4.0), (0.0, 1.0));
        assert_eq!(within(0.0, 0.0, 0.0), (0.0, 1.0));
        // The third of three, a long one after two short: the last half.
        assert_eq!(within(4.0, 4.0, 8.0), (0.5, 0.5));
        // A run's bar only goes forward from clip to clip.
        let (first, share) = within(0.0, 2.0, 8.0);
        let (second, _) = within(2.0, 2.0, 8.0);
        assert!((first + share - second).abs() < 1e-6);
    }

    #[test]
    fn a_language_row_reads_back_as_its_code() {
        assert_eq!(super::language_row(None), 0);
        assert_eq!(super::language_row(Some("klingon")), 0);
        assert_eq!(super::language_at(0), None);
        assert_eq!(super::language_at(-1), None);
        assert_eq!(super::language_at(100_000), None);
        let row = super::language_row(Some("id"));
        assert!(row > 0);
        assert_eq!(super::language_at(row as i32).as_deref(), Some("id"));
        assert_eq!(
            concat_speech::transcribe::LANGUAGES[row - 1].1,
            "Bahasa Indonesia"
        );
    }

    #[test]
    fn imported_srt_ignores_empty_captions() {
        let cues = vec![crate::srt::Cue {
            start: concat_doc::Tick::ZERO,
            end: crate::doc_view::tick(1.0),
            text: "  ".into(),
        }];
        assert!(super::srt_commands(cues, (0.35, 0.04), None).is_empty());
    }

    /// A clip in the voice list is its file and where it starts, in
    /// minutes and seconds, with hours once there are any.
    #[test]
    fn a_voice_is_named_by_its_file_and_where_it_starts() {
        assert_eq!(source_label("Interview.mp4", 0.0), "Interview.mp4 · 0:00");
        assert_eq!(source_label("Interview.mp4", 72.9), "Interview.mp4 · 1:12");
        assert_eq!(source_label("Talk.wav", 3_725.0), "Talk.wav · 1:02:05");
        assert_eq!(source_label("Talk.wav", -1.0), "Talk.wav · 0:00");
    }

    /// A script becomes one caption per sentence, a hand line break is
    /// kept, a long sentence wraps at its words, and each line is held for
    /// its reading time within one to seven seconds.
    #[test]
    fn a_script_is_cut_into_readable_lines() {
        let lines = script_captions(
            "Hello there. This is version 3.5, mind!\n\nA sentence that runs on for far \
             longer than a caption line has any business running on for. Ok?",
        );
        let text: Vec<&str> = lines.iter().map(|(line, _)| line.as_str()).collect();
        assert_eq!(
            text,
            [
                "Hello there.",
                "This is version 3.5, mind!",
                "A sentence that runs on for far longer",
                "than a caption line has any business",
                "running on for.",
                "Ok?",
            ]
        );
        assert!(
            lines
                .iter()
                .all(|(_, seconds)| (1.0..=7.0).contains(seconds))
        );
        assert_eq!(lines[0].1, 1.0);
        assert!(lines[2].1 > lines[0].1);
        assert!(script_captions("  \n ").is_empty());
        assert_eq!(script_captions("你好。再见！").len(), 2);
    }
}
