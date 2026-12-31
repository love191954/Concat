// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! Automatic sound effects from Wyzowl's SFX Kit.
//!
//! Third layer of the SFX Kit integration: instead of the person hunting the
//! shelf for every cut and title, this reads the showing timeline for the
//! moments that usually carry a sound - a hard cut, a transition, a title or
//! shape coming in or going out, a logo landing, a picture-in-picture
//! arriving, a keyframed push-in - picks a kit sound for each from its own
//! metadata, and lays the sound so its sync point meets that moment.
//!
//! Pure: nothing here edits the document or touches the disk. The caller
//! (the studio's button, Copilot, or the API's `autoSfx`) copies the files
//! in and lays the returned [`Placement`]s down.
//!
//! Rules, in the kit's own terms (`GUIDE.md` / `sounds.json`):
//! - size matches the move: a transition's length picks a fast, medium or
//!   slow whoosh; a hard cut gets a quick swish;
//! - intensity follows the style and whether speech is under it: soft under
//!   speech or in [`Style::Subtle`], medium or hard otherwise;
//! - a sound whose `avoid_for` says "on top of speech" is never laid over a
//!   voice: the logo sting falls back to a short shimmer instead;
//! - under speech the kit's `under_voiceover_db` lowers the sound;
//! - sounds are capped by a per-style density budget and a minimum gap, so a
//!   timeline with a cut every half second is not buried.

use concat_doc::model::{Content, Item, MediaKind, Model, SequenceId, Take};
use concat_doc::{TICKS_PER_SECOND, Tick};

use crate::sounds::{Catalogue, Listed};

/// The name every automatically laid clip carries: the prefix lets a second
/// run take the last run's clips away before laying new ones.
pub const AUTO_SFX_NAME_PREFIX: &str = "自动音效 · ";

/// Timing tolerance, seconds: clips touching within this make a cut.
const TOUCH: f64 = 0.08;

/// How much of an automatic pass to lay down.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Style {
    /// Fewest sounds, soft only: transitions, titles and logos.
    Subtle,
    /// The everyday mix: cuts, transitions, titles, shapes, overlays, zooms.
    #[default]
    Standard,
    /// Every cue, closer together and louder, hard hits where no one speaks.
    Energetic,
}

impl Style {
    /// Parses the style names the API and Copilot accept.
    pub fn parse(word: &str) -> Option<Style> {
        match word.trim().to_ascii_lowercase().as_str() {
            "" | "standard" | "normal" | "default" | "标准" | "默认" => Some(Style::Standard),
            "subtle" | "soft" | "calm" | "轻" | "轻柔" | "克制" => Some(Style::Subtle),
            "energetic" | "hype" | "punchy" | "strong" | "强" | "动感" | "热闹" => {
                Some(Style::Energetic)
            }
            _ => None,
        }
    }

    /// The style's API name.
    pub fn word(self) -> &'static str {
        match self {
            Style::Subtle => "subtle",
            Style::Standard => "standard",
            Style::Energetic => "energetic",
        }
    }

    /// The style in the interface's words.
    pub fn label(self) -> &'static str {
        match self {
            Style::Subtle => "轻柔",
            Style::Standard => "标准",
            Style::Energetic => "动感",
        }
    }
}

/// What one automatic pass is told.
#[derive(Clone, Debug, PartialEq)]
pub struct Options {
    /// How much to lay down.
    pub style: Style,
    /// Hard ceiling on placed sounds; none is the style's own density budget.
    pub max_count: Option<usize>,
    /// Lower sounds by the kit's `under_voiceover_db` where speech is under
    /// them (on by default).
    pub under_voiceover: bool,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            style: Style::Standard,
            max_count: None,
            under_voiceover: true,
        }
    }
}

/// What kind of moment a sound is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CueKind {
    Logo,
    TitleIn,
    ShapeIn,
    OverlayIn,
    Cut,
    Zoom,
    TitleOut,
}

impl CueKind {
    /// Higher wins when two cues land at one moment.
    fn priority(self) -> u8 {
        match self {
            CueKind::Logo => 100,
            CueKind::TitleIn => 90,
            CueKind::Cut => 80,
            CueKind::ShapeIn => 70,
            CueKind::OverlayIn => 65,
            CueKind::Zoom => 50,
            CueKind::TitleOut => 40,
        }
    }
}

/// One sound the plan lays down.
#[derive(Clone, Debug, PartialEq)]
pub struct Placement {
    /// The catalogue id, `pack-sfx-…`.
    pub sound_id: String,
    /// The catalogue's name (Chinese for the kit).
    pub name: String,
    /// The file's name in the bank, `sfx-….wav`.
    pub file: String,
    /// Where the clip starts on the timeline: the moment less `sync_at`,
    /// never below zero.
    pub start: f64,
    /// The moment on the timeline the sound's sync point meets.
    pub moment: f64,
    /// The file's length, seconds.
    pub duration: f64,
    /// Seconds from the file's start to its sync point.
    pub sync_at: f64,
    /// Gain in dB: 0, or the kit's `under_voiceover_db` under speech.
    pub gain_db: f64,
    /// Why the sound is here, for the report.
    pub reason: String,
    /// What kind of moment it answers.
    pub kind: CueKind,
}

/// What one automatic pass proposes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plan {
    /// Sounds in timeline order.
    pub placements: Vec<Placement>,
    /// Stretches (seconds) the plan treated as speech.
    pub voiceover: Vec<(f64, f64)>,
    /// Cues found before the density budget and spacing narrowed them.
    pub offered: usize,
    /// Why nothing was laid, when nothing was.
    pub note: Option<String>,
}

impl Plan {
    /// Sounds laid down.
    pub fn count(&self) -> usize {
        self.placements.len()
    }

    /// How many of them are lowered under speech.
    pub fn under_voice(&self) -> usize {
        self.placements.iter().filter(|p| p.gain_db < -0.01).count()
    }

    /// One line for a notice or a tool's answer.
    pub fn summary(&self) -> String {
        if let Some(note) = &self.note {
            return note.clone();
        }
        let count = self.count();
        let lowered = self.under_voice();
        if lowered > 0 {
            format!("已自动配音效：{count} 个（其中 {lowered} 个因人声压低音量）")
        } else {
            format!("已自动配音效：{count} 个")
        }
    }
}

/// A cue before a sound has been matched to it.
struct Candidate {
    kind: CueKind,
    moment: f64,
    /// The kit sound's short id (without `pack-sfx-`).
    sound: String,
    reason: String,
}

/// Plans the sound effects for one automatic pass over `sequence`.
pub fn plan(
    document: &Model,
    sequence: SequenceId,
    catalogue: &Catalogue,
    options: &Options,
) -> Plan {
    let mut plan = Plan::default();
    if !catalogue.sounds.iter().any(|sound| sound.is_sfx_kit()) {
        plan.note = Some(
            "SFX Kit 音效库未安装：先在 audio-bank 运行 tools/audio/sfx_kit.py 导入，再重启。".to_owned(),
        );
        return plan;
    }
    if !document.sequences.contains(sequence) {
        plan.note = Some("时间线上还没有可分析的画面或文字。".to_owned());
        return plan;
    }

    // Every lane bottom to top, then every enabled item of the sequence.
    let lanes: Vec<_> = document
        .lanes
        .index()
        .of(sequence)
        .filter_map(|(id, _)| Some((id, &**document.lanes.get(id)?)))
        .collect();
    let items: Vec<&Item> = lanes
        .iter()
        .flat_map(|(lane, _)| document.items.index().on_lane(*lane))
        .filter_map(|(id, _, _)| document.items.get(id))
        .map(|item| &**item)
        .filter(|item| !item.disabled)
        .collect();

    // How far the timeline runs.
    let end = items
        .iter()
        .filter_map(|item| item.end())
        .map(tick_seconds)
        .fold(0.0f64, f64::max);
    if end < 0.3 {
        plan.note = Some("时间线上还没有可分析的画面或文字。".to_owned());
        return plan;
    }

    let voiceover = voiceover_spans(document, &lanes, catalogue);
    plan.voiceover = voiceover.clone();

    let transitions: Vec<(f64, f64)> = items
        .iter()
        .filter_map(|item| {
            matches!(item.content, Content::Transition(_)).then(|| {
                let a = tick_seconds(item.start);
                (a, a + len_seconds(item.len))
            })
        })
        .collect();

    // The lowest lane that shows a video or still is the main picture lane:
    // cuts are read from it alone, so overlays starting later do not read
    // as cuts.
    let base_lane = lanes
        .iter()
        .filter(|(_, lane)| lane.visible && lane.captions.is_none())
        .find(|(lane_id, _)| {
            items.iter().any(|item| {
                item.lane == *lane_id
                    && matches!(role(document, item), Some(Role::Video | Role::Image))
            })
        })
        .map(|(id, _)| *id);

    let mut candidates: Vec<Candidate> = Vec::new();

    // Main picture lane: cuts, transitions and keyframed push-ins.
    if let Some(base) = base_lane {
        let mut shots: Vec<&Item> = items
            .iter()
            .copied()
            .filter(|item| item.lane == base)
            .filter(|item| matches!(role(document, item), Some(Role::Video | Role::Image)))
            .collect();
        shots.sort_by_key(|item| (item.start.get(), item.name.clone()));
        let mut previous_end: Option<f64> = None;
        for shot in &shots {
            let start = tick_seconds(shot.start);
            let shot_end = start + len_seconds(shot.len);
            if start > 0.05
                && let Some(before) = previous_end
                && (start - before).abs() <= TOUCH
            {
                let cut_in = shot
                    .cut_in
                    .as_ref()
                    .map(|cut| len_seconds(cut.len))
                    .or_else(|| {
                        transitions.iter().find_map(|(a, b)| {
                            (*a <= start + 0.06 && start <= *b + 0.06).then_some(b - a)
                        })
                    });
                let speech = speech_near(&voiceover, start);
                match cut_in {
                    Some(len) => {
                        let size = if len <= 0.46 {
                            "fast"
                        } else if len <= 0.82 {
                            "medium"
                        } else {
                            "slow"
                        };
                        candidates.push(Candidate {
                            kind: CueKind::Cut,
                            moment: start,
                            sound: whoosh(size, options.style, speech),
                            reason: format!("转场切换（{len:.2}s）"),
                        });
                    }
                    None => candidates.push(Candidate {
                        kind: CueKind::Cut,
                        moment: start,
                        sound: swish(options.style, speech),
                        reason: "镜头切换".to_owned(),
                    }),
                }
            }
            if let Some((sound, moment, reason)) = zoom_cue(shot) {
                candidates.push(Candidate {
                    kind: CueKind::Zoom,
                    moment: moment.clamp(start, shot_end),
                    sound,
                    reason,
                });
            }
            previous_end = Some(shot_end);
        }
    }

    // Every other visible lane: titles, shapes, overlays.
    for (lane_id, lane) in &lanes {
        if !lane.visible || lane.captions.is_some() {
            continue;
        }
        for item in items.iter().copied().filter(|item| item.lane == *lane_id) {
            let start = tick_seconds(item.start);
            let item_end = start + len_seconds(item.len);
            let is_base = base_lane == Some(*lane_id);
            match &item.content {
                Content::Title(title) => {
                    let logo = is_logo_text(item, &title);
                    if logo {
                        let speech = speech_near(&voiceover, start);
                        candidates.push(Candidate {
                            kind: CueKind::Logo,
                            moment: start,
                            sound: logo_sting(options.style, speech),
                            reason: "Logo 登场".to_owned(),
                        });
                    } else {
                        let (sound, offset, action) = entry_sound(
                            item,
                            pop_for_title(options.style),
                            options.style,
                            speech_near(&voiceover, start),
                        );
                        candidates.push(Candidate {
                            kind: CueKind::TitleIn,
                            moment: start + offset,
                            sound,
                            reason: format!("标题{action}"),
                        });
                    }
                    if options.style != Style::Subtle
                        && item_end < end - 0.05
                        && let Some(exit) = item.picture.motion.exit.as_ref()
                    {
                        let name = exit.name.to_ascii_lowercase();
                        if name.contains("pop")
                            || name.contains("shrink")
                            || name.contains("zoom-out")
                        {
                            candidates.push(Candidate {
                                kind: CueKind::TitleOut,
                                moment: item_end,
                                sound: pop_out(false).to_owned(),
                                reason: "标题退场".to_owned(),
                            });
                        }
                    }
                }
                Content::Shape(_) => {
                    if is_base {
                        continue;
                    }
                    let (sound, offset, action) = entry_sound(
                        item,
                        "pop-small-in",
                        options.style,
                        speech_near(&voiceover, start),
                    );
                    candidates.push(Candidate {
                        kind: CueKind::ShapeIn,
                        moment: start + offset,
                        sound,
                        reason: format!("图形{action}"),
                    });
                }
                Content::Media(cut) => {
                    if is_base {
                        continue;
                    }
                    // A picture laid over the shot: anything after zero.
                    if start <= 0.05 || !matches!(role(document, item), Some(Role::Video | Role::Image))
                    {
                        continue;
                    }
                    if options.style == Style::Subtle {
                        continue;
                    }
                    let file = document.media.get(cut.media);
                    let logo = file.is_some_and(|media| is_logo_name(&media.name))
                        || is_logo_name(&item.name);
                    if logo {
                        let speech = speech_near(&voiceover, start);
                        candidates.push(Candidate {
                            kind: CueKind::Logo,
                            moment: start,
                            sound: logo_sting(options.style, speech),
                            reason: "Logo 登场".to_owned(),
                        });
                    } else {
                        let (sound, offset, action) = entry_sound(
                            item,
                            "pop-medium-in",
                            options.style,
                            speech_near(&voiceover, start),
                        );
                        candidates.push(Candidate {
                            kind: CueKind::OverlayIn,
                            moment: start + offset,
                            sound,
                            reason: format!("画中画{action}"),
                        });
                    }
                }
                _ => {}
            }
        }
    }

    plan.offered = candidates.len();
    if candidates.is_empty() {
        plan.note = Some("没有找到适合自动配音效的镜头切换、转场或文字动画。".to_owned());
        return plan;
    }

    // Density budget and spacing: higher priority cues are placed first, then
    // the result is put back in timeline order.
    let (per_sound, min_gap) = match options.style {
        Style::Subtle => (4.0, 0.60),
        Style::Standard => (2.2, 0.32),
        Style::Energetic => (1.3, 0.18),
    };
    let mut budget = (end / per_sound).ceil().clamp(1.0, 80.0) as usize;
    if let Some(max) = options.max_count {
        budget = budget.min(max);
    }
    candidates.sort_by(|a, b| {
        b.kind
            .priority()
            .cmp(&a.kind.priority())
            .then(a.moment.total_cmp(&b.moment))
            .then(a.sound.cmp(&b.sound))
    });

    let mut taken: Vec<(f64, Placement)> = Vec::new();
    for candidate in candidates {
        if taken.len() >= budget {
            break;
        }
        if !candidate.moment.is_finite() || candidate.moment < 0.0 {
            continue;
        }
        let Some(listed) = find_sound(catalogue, &candidate.sound) else {
            continue;
        };
        let sync = listed.sync_offset();
        let start = (candidate.moment - sync).max(0.0);
        if start > end + 0.05 {
            continue;
        }
        let spoken = overlaps_any(&voiceover, start, start + listed.duration.max(0.0));
        if spoken && avoids_speech(listed) {
            continue;
        }
        if taken
            .iter()
            .any(|(moment, _)| (moment - candidate.moment).abs() < min_gap)
        {
            continue;
        }
        let gain_db = if spoken && options.under_voiceover {
            listed.under_voiceover_db.unwrap_or(0.0).min(0.0)
        } else {
            0.0
        };
        taken.push((
            candidate.moment,
            Placement {
                sound_id: listed.id.clone(),
                name: listed.name.clone(),
                file: listed.file.clone(),
                start,
                moment: candidate.moment,
                duration: listed.duration,
                sync_at: sync,
                gain_db,
                reason: candidate.reason,
                kind: candidate.kind,
            },
        ));
    }

    taken.sort_by(|a, b| a.0.total_cmp(&b.0));
    plan.placements = taken.into_iter().map(|(_, placement)| placement).collect();
    if plan.placements.is_empty() {
        plan.note = Some("没有找到适合自动配音效的镜头切换、转场或文字动画。".to_owned());
    }
    plan
}

/// What an item shows, for the planner's purposes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Video,
    Image,
    Audio,
}

fn role(document: &Model, item: &Item) -> Option<Role> {
    let Content::Media(cut) = &item.content else {
        return None;
    };
    let kind = document
        .media
        .get(cut.media)
        .map(|media| media.kind.clone())
        .unwrap_or_default();
    if cut.take == Take::Sound || matches!(kind, MediaKind::Audio) {
        return Some(Role::Audio);
    }
    if matches!(kind, MediaKind::Image) {
        return Some(Role::Image);
    }
    Some(Role::Video)
}

/// Speech stretches of the timeline: caption lanes, and sound clips named or
/// made as voiceover, minus SFX Kit clips already on the timeline.
fn voiceover_spans(
    document: &Model,
    lanes: &[(concat_doc::model::LaneId, &concat_doc::model::Lane)],
    catalogue: &Catalogue,
) -> Vec<(f64, f64)> {
    let mut spans: Vec<(f64, f64)> = Vec::new();
    for (lane_id, lane) in lanes {
        for (id, _, _) in document.items.index().on_lane(*lane_id) {
            let Some(item) = document.items.get(id) else {
                continue;
            };
            if item.disabled {
                continue;
            }
            let start = tick_seconds(item.start);
            let end = start + len_seconds(item.len);
            match &item.content {
                Content::Title(_) if lane.captions.is_some() => spans.push((start, end)),
                Content::Media(cut) => {
                    if lane.muted || item.sound.muted {
                        continue;
                    }
                    let Some(media) = document.media.get(cut.media) else {
                        continue;
                    };
                    if is_kit_clip(item, media, catalogue) {
                        continue;
                    }
                    let spoken = matches!(
                        media.origin.as_ref(),
                        Some(concat_doc::model::MediaOrigin::Speech)
                    )
                    || item.sound.voice.is_some()
                        || names_speech(&item.name)
                        || names_speech(&media.name);
                    if spoken {
                        spans.push((start, end));
                    }
                }
                _ => {}
            }
        }
    }
    merge_spans(spans)
}

fn names_speech(text: &str) -> bool {
    let lower = text.to_lowercase();
    const WORDS: [&str; 12] = [
        "配音",
        "旁白",
        "口播",
        "解说",
        "朗读",
        "人声",
        "语音",
        "voiceover",
        "voice-over",
        "narration",
        "speech",
        "tts",
    ];
    WORDS.iter().any(|word| lower.contains(word))
}

fn is_kit_clip(
    item: &Item,
    media: &concat_doc::model::Media,
    catalogue: &Catalogue,
) -> bool {
    if item.name.starts_with(AUTO_SFX_NAME_PREFIX) {
        return true;
    }
    let Some(file) = std::path::Path::new(&media.path)
        .file_name()
        .and_then(|name| name.to_str())
    else {
        return false;
    };
    catalogue
        .sounds
        .iter()
        .any(|sound| sound.is_sfx_kit() && sound.file == file)
}

fn merge_spans(mut spans: Vec<(f64, f64)>) -> Vec<(f64, f64)> {
    spans.retain(|(a, b)| b > a);
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut merged: Vec<(f64, f64)> = Vec::new();
    for (start, end) in spans {
        match merged.last_mut() {
            Some((_, last)) if start <= *last + 0.12 => *last = last.max(end),
            _ => merged.push((start, end)),
        }
    }
    merged
}

fn overlaps_any(spans: &[(f64, f64)], start: f64, end: f64) -> bool {
    spans
        .iter()
        .any(|(a, b)| *a < end - 0.005 && start < *b - 0.005)
}

/// Whether speech is in or right by this moment, which calls for the softer
/// variants.
fn speech_near(voiceover: &[(f64, f64)], moment: f64) -> bool {
    voiceover
        .iter()
        .any(|(a, b)| moment + 0.15 >= *a && moment - 0.10 <= *b)
}

fn avoids_speech(listed: &Listed) -> bool {
    listed
        .avoid_for
        .iter()
        .any(|line| line.to_lowercase().contains("on top of speech"))
}

fn find_sound<'a>(catalogue: &'a Catalogue, short: &str) -> Option<&'a Listed> {
    let full = format!("pack-sfx-{short}");
    catalogue
        .sounds
        .iter()
        .find(|sound| sound.is_sfx_kit() && (sound.id == full || sound.id == short))
}

fn level(style: Style, speech: bool) -> &'static str {
    match (style, speech) {
        (Style::Subtle, _) | (Style::Standard, true) => "soft",
        (Style::Standard, false) => "medium",
        (Style::Energetic, true) => "medium",
        (Style::Energetic, false) => "hard",
    }
}

fn whoosh(size: &str, style: Style, speech: bool) -> String {
    format!("whoosh-{size}-{}", level(style, speech))
}

fn swish(style: Style, speech: bool) -> String {
    format!("swish-{}", level(style, speech))
}

fn pop_for_title(style: Style) -> &'static str {
    match style {
        Style::Subtle | Style::Standard => "pop-medium-in",
        Style::Energetic => "pop-large-in",
    }
}

fn pop_out(small: bool) -> &'static str {
    if small {
        "pop-small-out"
    } else {
        "pop-medium-out"
    }
}

fn logo_sting(style: Style, speech: bool) -> String {
    if speech {
        // The stings all say "not on top of speech": a short bright shimmer
        // lands the logo without fighting the voice.
        return "shimmer-short-bright".to_owned();
    }
    match style {
        Style::Subtle => "sting-minimal-short",
        Style::Standard => "sting-bright-short",
        Style::Energetic => "sting-bold-short",
    }
    .to_owned()
}

fn is_logo_name(text: &str) -> bool {
    let lower = text.to_lowercase();
    ["logo", "标识", "标志", "logotype", "品牌标"]
        .iter()
        .any(|word| lower.contains(word))
}

fn is_logo_text(item: &Item, title: &concat_doc::model::Title) -> bool {
    is_logo_name(&item.name) || is_logo_name(&title.content)
}

/// The sound for an item coming in, how far after its start the moment sits,
/// and a word for what it did. `default_pop` is used when there is no enter
/// motion, or the motion is one the kit has no sound for.
fn entry_sound(
    item: &Item,
    default_pop: &'static str,
    style: Style,
    speech: bool,
) -> (String, f64, &'static str) {
    let Some(enter) = item.picture.motion.enter.as_ref() else {
        return (default_pop.to_owned(), 0.0, "出现");
    };
    let name = enter.name.to_ascii_lowercase();
    let len = len_seconds(enter.len);
    if name.is_empty() || name == "none" {
        return (default_pop.to_owned(), 0.0, "出现");
    }
    if name.contains("type") || name.contains("decrypt") || name.contains("keyboard") {
        let run = if len >= 1.2 {
            "keyboard-typing-steady-medium"
        } else {
            "keyboard-typing-steady-short"
        };
        return (run.to_owned(), 0.0, "打字出现");
    }
    if name.contains("pop") {
        let sound = if name.contains("small") {
            "pop-small-in"
        } else {
            default_pop
        };
        return (sound.to_owned(), 0.0, "弹出");
    }
    if name.contains("bounce") {
        return ("move-bounce".to_owned(), 0.0, "弹跳出现");
    }
    if name.contains("spring") || name.contains("elastic") {
        return ("move-spring".to_owned(), 0.0, "弹性出现");
    }
    if name.contains("spin") || name.contains("rotate") || name.contains("turn") {
        return ("move-spin".to_owned(), 0.0, "旋转出现");
    }
    if name.contains("flip") || name.contains("3d") {
        let (sound, offset) = if len <= 0.32 {
            ("appear-flip-quick", len)
        } else {
            ("appear-flip-slow", len)
        };
        return (sound.to_owned(), offset, "翻转入场");
    }
    if name.contains("zoom")
        || name.contains("scale")
        || name.contains("grow")
        || name.contains("expand")
        || name.contains("push")
    {
        if name.contains("out") || name.contains("shrink") || name.contains("suck") {
            return ("move-zoom-out".to_owned(), 0.0, "缩小出现");
        }
        let offset = if len > 0.05 { len } else { 0.45 };
        return ("move-zoom-in".to_owned(), offset, "放大出现");
    }
    if name.contains("slide")
        || name.contains("swipe")
        || name.contains("wipe")
        || name.contains("fly")
        || name.contains("roll")
        || name.contains("reveal")
        || name.contains("pan")
        || name.contains("shift")
    {
        let run = if len <= 0.0 { 0.35 } else { len };
        let size = if run <= 0.46 {
            "fast"
        } else if run <= 0.82 {
            "medium"
        } else {
            "slow"
        };
        return (whoosh(size, style, speech), run * 0.5, "滑入");
    }
    if name.contains("fade")
        || name.contains("blur")
        || name.contains("dissolve")
        || name.contains("appear")
        || name.contains("fade")
    {
        return ("shimmer-short-soft".to_owned(), 0.0, "淡入");
    }
    (default_pop.to_owned(), 0.0, "出现")
}

/// A keyframed scale change worth a zoom whoosh: `move-zoom-in` lands on the
/// last key as the push arrives; `move-zoom-out` starts with the pull.
fn zoom_cue(item: &Item) -> Option<(String, f64, String)> {
    let keys = &item.picture.scale.keys;
    if keys.len() < 2 || len_seconds(item.len) < 0.5 {
        return None;
    }
    let first = keys.first()?;
    let last = keys.last()?;
    if first.value <= 0.05 {
        return None;
    }
    let ratio = last.value / first.value;
    let to_timeline = |at: Tick| -> f64 {
        tick_seconds(item.start) + (tick_seconds(at) - tick_seconds(item.offset))
    };
    if ratio >= 1.15 {
        Some((
            "move-zoom-in".to_owned(),
            to_timeline(last.at),
            "镜头推近".to_owned(),
        ))
    } else if ratio <= 0.87 {
        Some((
            "move-zoom-out".to_owned(),
            to_timeline(first.at),
            "镜头拉远".to_owned(),
        ))
    } else {
        None
    }
}

fn tick_seconds(t: Tick) -> f64 {
    t.get() as f64 / TICKS_PER_SECOND as f64
}

fn len_seconds(l: concat_doc::TickLen) -> f64 {
    l.get() as f64 / TICKS_PER_SECOND as f64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sounds::Catalogue;
    use crate::test_doc::{Doc, at, long, video};
    use concat_doc::commands::{Command, ItemPatch};
    use concat_doc::model::{Media, MediaKind, MediaOrigin, Motion, Move, Title};

    fn kit_entry(short: &str, duration: f64, sync_at: f64, uv: Option<f64>, avoid: &[&str]) -> Listed {
        Listed {
            id: format!("pack-sfx-{short}"),
            name: format!("测试·{short}"),
            category: crate::sounds::SFX_KIT_CATEGORY.to_owned(),
            subcategory: "whooshes".to_owned(),
            file: format!("sfx-{short}.wav"),
            duration,
            license: "CC0-1.0".to_owned(),
            sync_at,
            sync_meets: "move-peak".to_owned(),
            under_voiceover_db: uv,
            avoid_for: avoid.iter().map(|s| (*s).to_owned()).collect(),
            ..Listed::default()
        }
    }

    fn catalogue() -> Catalogue {
        Catalogue {
            version: 1,
            sounds: vec![
                kit_entry("whoosh-fast-soft", 0.30, 0.099, Some(-2.0), &[]),
                kit_entry("whoosh-fast-medium", 0.31, 0.096, Some(-3.0), &[]),
                kit_entry("whoosh-fast-hard", 0.25, 0.092, Some(-4.0), &["On top of speech: use a softer one"]),
                kit_entry("whoosh-medium-soft", 0.55, 0.209, Some(-3.0), &[]),
                kit_entry("whoosh-medium-medium", 0.52, 0.209, Some(-3.0), &[]),
                kit_entry("whoosh-slow-soft", 1.05, 0.452, Some(-2.0), &[]),
                kit_entry("swish-soft", 0.22, 0.085, Some(-2.0), &[]),
                kit_entry("swish-medium", 0.20, 0.055, Some(-3.0), &[]),
                kit_entry("swish-hard", 0.17, 0.054, Some(-4.0), &[]),
                kit_entry("pop-small-in", 1.56, 0.144, Some(-2.0), &[]),
                kit_entry("pop-medium-in", 1.63, 0.169, Some(-3.0), &[]),
                kit_entry("pop-large-in", 1.70, 0.181, Some(-3.0), &[]),
                kit_entry("pop-medium-out", 1.44, 0.136, Some(-3.0), &[]),
                kit_entry("pop-small-out", 1.39, 0.122, Some(-2.0), &[]),
                kit_entry("move-zoom-in", 0.60, 0.52, Some(-3.0), &[]),
                kit_entry("move-zoom-out", 0.55, 0.0, Some(-3.0), &[]),
                kit_entry("move-bounce", 0.62, 0.58, Some(-3.0), &[]),
                kit_entry("move-spring", 0.90, 0.0, Some(-3.0), &[]),
                kit_entry("move-spin", 0.70, 0.0, Some(-3.0), &[]),
                kit_entry("shimmer-short-soft", 0.58, 0.18, Some(-2.0), &[]),
                kit_entry("shimmer-short-bright", 0.51, 0.013, Some(-3.0), &[]),
                kit_entry("sting-bright-short", 1.50, 0.30, Some(-6.0), &["On top of speech: time its hit to a pause in the voice"]),
                kit_entry("sting-minimal-short", 1.26, 0.10, Some(-6.0), &["On top of speech: time its hit to a pause in the voice"]),
                kit_entry("sting-bold-short", 1.71, 0.30, Some(-6.0), &["On top of speech: time its hit to a pause in the voice"]),
                kit_entry("appear-flip-quick", 0.40, 0.30, Some(-3.0), &[]),
                kit_entry("appear-flip-slow", 0.62, 0.50, Some(-3.0), &[]),
                kit_entry("keyboard-typing-steady-short", 0.79, 0.0, Some(-1.0), &[]),
                kit_entry("keyboard-typing-steady-medium", 1.40, 0.0, Some(-1.0), &[]),
                // A sound from the old shelves: never picked by the planner.
                Listed {
                    id: "music-bed".to_owned(),
                    name: "铺底".to_owned(),
                    category: "Music".to_owned(),
                    file: "music-bed.mp3".to_owned(),
                    duration: 30.0,
                    ..Listed::default()
                },
            ],
        }
    }

    fn title(text: &str) -> Title {
        Title {
            content: text.to_owned(),
            ..Title::default()
        }
    }

    fn title_item(
        doc: &mut Doc,
        start: f64,
        len: f64,
        text: &str,
        enter: Option<(&str, f64)>,
        exit: Option<(&str, f64)>,
    ) -> concat_doc::model::ItemId {
        let id = doc.item(Command::AddTextClip {
            start: at(start),
            len: Some(long(len)),
            lane: None,
            above: true,
            offset_y: None,
            title: Some(title(text)),
        });
        if enter.is_some() || exit.is_some() {
            let motion = Motion {
                enter: enter.map(|(name, len)| Move {
                    name: name.to_owned(),
                    len: long(len),
                }),
                exit: exit.map(|(name, len)| Move {
                    name: name.to_owned(),
                    len: long(len),
                }),
                repeat: None,
            };
            doc.apply(Command::UpdateClip {
                item: id,
                patch: ItemPatch {
                    motion: Some(motion),
                    ..ItemPatch::default()
                },
            });
        }
        id
    }

    fn sequence(doc: &Doc) -> SequenceId {
        doc.model().view.showing.expect("a timeline shows")
    }

    fn video_shot(doc: &mut Doc, path: &str, seconds: f64, start: f64) {
        let media = video(path, seconds);
        let id = doc.media(media);
        doc.apply(Command::AddClipRange {
            media: id,
            lane: None,
            start: at(start),
            source_from: concat_doc::TickDur::ZERO,
            source_to: None,
            sound_only: false,
            ripple: false,
        });
    }

    #[test]
    fn a_hard_cut_gets_a_swish_aimed_by_its_sync_point() {
        let mut doc = Doc::new();
        video_shot(&mut doc, "a.mp4", 3.0, 0.0);
        video_shot(&mut doc, "b.mp4", 3.0, 3.0);
        let plan = plan(&doc.0, sequence(&doc), &catalogue(), &Options::default());
        let cut = plan
            .placements
            .iter()
            .find(|p| p.kind == CueKind::Cut)
            .expect("the cut is heard");
        assert_eq!(cut.sound_id, "pack-sfx-swish-medium");
        assert!((cut.moment - 3.0).abs() < 1e-6);
        assert!((cut.start - (3.0 - 0.055)).abs() < 1e-6, "{}", cut.start);
        assert_eq!(cut.gain_db, 0.0);
    }

    #[test]
    fn a_transition_picks_a_whoosh_sized_by_its_length() {
        let mut doc = Doc::new();
        video_shot(&mut doc, "a.mp4", 3.0, 0.0);
        video_shot(&mut doc, "b.mp4", 3.0, 3.0);
        doc.item(Command::AddTransitionClip {
            start: at(3.0),
            len: Some(long(0.42)),
            package: "concat.dissolve".to_owned(),
            name: "叠化".to_owned(),
            lane: None,
        });
        let plan = plan(&doc.0, sequence(&doc), &catalogue(), &Options::default());
        let cut = plan
            .placements
            .iter()
            .find(|p| p.kind == CueKind::Cut)
            .expect("the transition is heard");
        assert_eq!(cut.sound_id, "pack-sfx-whoosh-fast-medium");
        assert!(cut.reason.contains("转场"));
    }

    #[test]
    fn a_title_with_a_slide_puts_its_whoosh_peak_in_the_middle_of_the_move() {
        let mut doc = Doc::new();
        video_shot(&mut doc, "a.mp4", 4.0, 0.0);
        title_item(&mut doc, 1.0, 2.0, "大标题", Some(("slide-left", 0.4)), None);
        let plan = plan(&doc.0, sequence(&doc), &catalogue(), &Options::default());
        let title = plan
            .placements
            .iter()
            .find(|p| p.kind == CueKind::TitleIn)
            .expect("the title is heard");
        assert_eq!(title.sound_id, "pack-sfx-whoosh-fast-medium");
        assert!((title.moment - 1.2).abs() < 1e-6, "{}", title.moment);
        assert!((title.start - (1.2 - 0.096)).abs() < 1e-6, "{}", title.start);
    }

    #[test]
    fn a_title_with_a_pop_gets_a_pop_and_a_pop_out_on_its_way_off() {
        let mut doc = Doc::new();
        video_shot(&mut doc, "a.mp4", 6.0, 0.0);
        title_item(&mut doc, 1.0, 2.0, "要点", Some(("pop", 0.3)), Some(("pop", 0.3)));
        let plan = plan(&doc.0, sequence(&doc), &catalogue(), &Options::default());
        let enter = plan
            .placements
            .iter()
            .find(|p| p.kind == CueKind::TitleIn)
            .expect("the title pops in");
        assert_eq!(enter.sound_id, "pack-sfx-pop-medium-in");
        assert!((enter.moment - 1.0).abs() < 1e-6);
        let exit = plan
            .placements
            .iter()
            .find(|p| p.kind == CueKind::TitleOut)
            .expect("the title pops out");
        assert_eq!(exit.sound_id, "pack-sfx-pop-medium-out");
        assert!((exit.moment - 3.0).abs() < 1e-6);
    }

    #[test]
    fn a_logo_sting_falls_back_to_a_shimmer_under_speech() {
        let mut doc = Doc::new();
        video_shot(&mut doc, "a.mp4", 8.0, 0.0);
        title_item(&mut doc, 3.0, 2.0, "品牌", Some(("zoom-in", 0.5)), None);
        // Rename the title so it reads as a logo.
        let logo_id = doc
            .model()
            .items
            .iter()
            .find_map(|(id, item)| {
                matches!(&item.content, Content::Title(t) if t.content == "品牌").then_some(id)
            })
            .unwrap();
        doc.apply(Command::UpdateClip {
            item: logo_id,
            patch: ItemPatch {
                name: Some("品牌 LOGO".to_owned()),
                ..ItemPatch::default()
            },
        });
        // A TTS clip, marked by the document as Speech, covers the logo.
        let speech = doc.media(Media {
            path: "tts-1.wav".to_owned(),
            name: "tts-1.wav".to_owned(),
            kind: MediaKind::Audio,
            origin: Some(MediaOrigin::Speech),
            length: Some(long(3.0)),
            has_sound: true,
            ..Media::default()
        });
        doc.apply(Command::AddAudioClip {
            media: speech,
            start: at(2.5),
        });
        let plan = plan(&doc.0, sequence(&doc), &catalogue(), &Options::default());
        let logo = plan
            .placements
            .iter()
            .find(|p| p.kind == CueKind::Logo)
            .expect("the logo is heard");
        assert_eq!(logo.sound_id, "pack-sfx-shimmer-short-bright");
        assert_eq!(logo.gain_db, -3.0);
    }

    #[test]
    fn speech_lowers_the_sound_and_forbids_hard_hits() {
        let mut doc = Doc::new();
        video_shot(&mut doc, "a.mp4", 3.0, 0.0);
        video_shot(&mut doc, "b.mp4", 3.0, 3.0);
        let speech = doc.media(Media {
            path: "voice.wav".to_owned(),
            name: "旁白.wav".to_owned(),
            kind: MediaKind::Audio,
            length: Some(long(5.0)),
            has_sound: true,
            ..Media::default()
        });
        doc.apply(Command::AddAudioClip {
            media: speech,
            start: at(0.5),
        });
        let options = Options {
            style: Style::Energetic,
            ..Options::default()
        };
        let plan = plan(&doc.0, sequence(&doc), &catalogue(), &options);
        assert!(!plan.voiceover.is_empty());
        let cut = plan
            .placements
            .iter()
            .find(|p| p.kind == CueKind::Cut)
            .expect("the cut is heard");
        // Hard hits are "not on top of speech"; energetic under speech drops
        // to medium swish, lowered by its under_voiceover_db.
        assert_eq!(cut.sound_id, "pack-sfx-swish-medium");
        assert_eq!(cut.gain_db, -3.0);
        assert!(plan.under_voice() >= 1);
    }

    #[test]
    fn a_busy_timeline_is_capped_by_the_style_budget() {
        let mut doc = Doc::new();
        let mut start = 0.0;
        for i in 0..20 {
            video_shot(&mut doc, &format!("s{i}.mp4"), 1.0, start);
            start += 1.0;
        }
        let options = Options {
            style: Style::Subtle,
            ..Options::default()
        };
        let plan = plan(&doc.0, sequence(&doc), &catalogue(), &options);
        // 20 s at a sound per 4 s: five at most.
        assert!(plan.count() <= 5, "{}", plan.count());
        assert!(plan.count() >= 3, "{}", plan.count());
        assert!(plan.offered > plan.count());
        // Every sound respects the style's spacing.
        for pair in plan.placements.windows(2) {
            assert!(pair[1].moment - pair[0].moment >= 0.60 - 1e-9);
        }
    }

    #[test]
    fn an_empty_catalogue_or_timeline_says_so() {
        let mut doc = Doc::new();
        video_shot(&mut doc, "a.mp4", 3.0, 0.0);
        let empty = Catalogue::default();
        let plan_empty = plan(&doc.0, sequence(&doc), &empty, &Options::default());
        assert_eq!(plan_empty.count(), 0);
        assert!(plan_empty.note.as_deref().unwrap_or("").contains("未安装"));

        let empty_doc = Doc::new();
        let none = plan(
            &empty_doc.0,
            sequence(&empty_doc),
            &catalogue(),
            &Options::default(),
        );
        assert_eq!(none.count(), 0);
        assert!(none.note.is_some());
    }
}
