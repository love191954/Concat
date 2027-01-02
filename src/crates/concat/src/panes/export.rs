// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! The export sheet: the form, the running render, and the result.
//!
//! The first pane cut out of the window's controller, and the shape every
//! later one follows. The pane owns its state; every way it can change -
//! a field edited, a button pressed, a worker reporting - is one
//! [`ExportMsg`]; [`ExportPane::update`] is the only code that changes the
//! state; and [`ExportPane::data`] is the one place its Slint rows are
//! built. The controller it needs for context - the session, the output
//! size, the job slots - is handed to `update` as the studio, which the
//! pane reads and asks things of but never reaches into for its own
//! fields.

use concat_core::Halt;
use concat_doc::Document;
use concat_doc::commands::Command;
use concat_doc::model::{ColorSpace, Frame, Model, SequenceId};
use concat_host::export::{self, ExportSpec};
use concat_media::ColorRange;
use std::collections::HashSet;

use crate::doc_view;

/// One timeline waiting in the batch export queue.
#[derive(Clone, Debug)]
pub(crate) struct BatchItem {
    pub(crate) sequence: SequenceId,
    /// The project snapshot taken when the batch was submitted, already
    /// switched to this item's timeline. Later edits or switches cannot
    /// change what a queued item renders.
    pub(crate) document: Document<Model>,
    /// Timeline name, shown in the batch progress line.
    label: String,
    /// Project folder the batch was submitted from, used by every queued
    /// item even if another project is opened before that item starts.
    pub(crate) project_dir: String,
    /// Destination folder chosen when the batch was submitted.
    folder: String,
    /// Final output path, already made unique.
    pub(crate) output: String,
    width: u32,
    height: u32,
    rate: (i64, i64),
    hdr: bool,
    deep: bool,
    codec: concat_media::VideoCodec,
    bitrate_kbps: u32,
}

/// Why a queued timeline could not get a trustworthy snapshot. The
/// timeline name is kept separately from the reason so the sheet can
/// name the target in every locale.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BatchSnapshotError {
    timeline: String,
    reason: String,
}

/// Build a queued item's document snapshot and prove the snapshot really
/// shows `sequence`. A timeline already showing needs no switch; any
/// other target must produce a real commit, and the resulting document's
/// showing id must equal the requested sequence. A silent no-op or a
/// refused command is an error, never a reason to queue the old view.
fn snapshot_timeline_with<F>(
    base: &Document<Model>,
    sequence: SequenceId,
    timeline: &str,
    switch: F,
) -> Result<Document<Model>, BatchSnapshotError>
where
    F: FnOnce(&Document<Model>, SequenceId) -> Result<Option<Document<Model>>, String>,
{
    let fail = |reason: String| BatchSnapshotError {
        timeline: timeline.to_owned(),
        reason,
    };
    if !base.sequences.contains(sequence) {
        return Err(fail("the timeline no longer exists".into()));
    }
    if doc_view::showing(base) == Some(sequence) {
        return Ok(base.clone());
    }
    let switched = switch(base, sequence).map_err(&fail)?;
    let Some(snapshot) = switched else {
        return Err(fail(
            "the switch was refused or made no change while another timeline was showing".into(),
        ));
    };
    if !snapshot.sequences.contains(sequence) || doc_view::showing(&snapshot) != Some(sequence) {
        return Err(fail("the snapshot still shows another timeline".into()));
    }
    Ok(snapshot)
}

/// Snapshot `sequence` using the document's real `SelectTimeline` command.
fn snapshot_timeline(
    base: &Document<Model>,
    sequence: SequenceId,
    timeline: &str,
) -> Result<Document<Model>, BatchSnapshotError> {
    snapshot_timeline_with(
        base,
        sequence,
        timeline,
        |doc, target| match concat_doc::commands::run(
            doc,
            &Command::SelectTimeline { sequence: target },
            concat_doc::Origin(0),
        ) {
            Ok(outcome) => Ok(outcome.commit.map(|commit| commit.into_document())),
            Err(error) => Err(error.to_string()),
        },
    )
}

/// Turn a timeline name into a safe file stem, keeping Chinese names readable.
fn safe_batch_stem(raw: &str) -> String {
    let refused = |c: char| c.is_control() || r#"/\:*?"<>|"#.contains(c);
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| if refused(c) { '_' } else { c })
        .collect();
    let cleaned = cleaned.trim_matches(|c| c == '.' || c == ' ').to_string();
    if cleaned.is_empty() {
        "时间线".to_owned()
    } else {
        cleaned.chars().take(80).collect()
    }
}

/// Pick a filename stem not already used in this batch or on disk, appending
/// `-2`, `-3` and so on instead of overwriting an existing export.
fn unique_batch_stem(
    raw: &str,
    folder: &str,
    extension: &str,
    taken: &mut HashSet<String>,
) -> (String, String) {
    let base = safe_batch_stem(raw);
    let mut number = 1u32;
    loop {
        let stem = if number == 1 {
            base.clone()
        } else {
            format!("{base}-{number}")
        };
        let key = format!("{}.{}", stem.to_lowercase(), extension.to_lowercase());
        let path = format!("{}/{stem}.{extension}", folder.trim_end_matches('/'));
        if !taken.contains(&key) && !std::path::Path::new(&path).exists() {
            taken.insert(key);
            return (stem, path);
        }
        number += 1;
    }
}

/// A queued batch item's destination was unique when the batch was built,
/// but another process can create that file before its turn. Never replace
/// it silently: move this item to the next free name while keeping every
/// other queued item's reserved target untouched.
fn retarget_occupied_batch_item(queue: &mut [BatchItem], index: usize) -> bool {
    let Some(item) = queue.get(index) else {
        return false;
    };
    if !std::path::Path::new(&item.output).exists() {
        return false;
    }
    let extension = item.codec.container();
    let folder = item.folder.clone();
    let label = item.label.clone();
    let mut taken = HashSet::new();
    for (at, other) in queue.iter().enumerate() {
        if at == index {
            continue;
        }
        if let Some(name) = std::path::Path::new(&other.output).file_name() {
            taken.insert(name.to_string_lossy().to_lowercase());
        }
    }
    let (_, path) = unique_batch_stem(&label, &folder, extension, &mut taken);
    log::debug!(
        "export: batch target {} was taken after queueing; using {} instead",
        item.output,
        path
    );
    queue[index].output = path;
    true
}

/// The frame of the sequence showing, as an export of it is made; HD when
/// nothing is showing.
fn showing_frame(studio: &Studio) -> Frame {
    doc_view::sequence(studio.doc()).map_or_else(Frame::hd, |sequence| sequence.frame.clone())
}

/// Whether a picture in this colour is HDR.
fn is_hdr(color: &ColorSpace) -> bool {
    matches!(color, ColorSpace::Hlg | ColorSpace::Pq)
}

/// Cut a scratch copy down to `[a, b)` seconds and verify it still holds
/// something. The live document is never touched.
fn trim_document_range(project: &mut Document<Model>, a: f32, b: f32) -> Result<(), String> {
    let command = concat_doc::commands::Command::KeepRange {
        from: doc_view::tick(f64::from(a)),
        to: doc_view::tick(f64::from(b)),
    };
    let outcome = concat_doc::commands::run(project, &command, concat_doc::Origin(0))
        .map_err(|error| error.to_string())?;
    if let Some(commit) = outcome.commit {
        *project = commit.into_document();
    }
    if doc_view::items(project).is_empty() {
        return Err(t("export.rangeEmpty"));
    }
    Ok(())
}

/// Cut the project down to the timeline's in/out range on a scratch copy
/// before an export, so the written file holds only that stretch and the
/// live timeline is untouched.
fn trim_project_range(
    project: &mut concat_doc::Document<concat_doc::model::Model>,
    studio: &Studio,
    range_only: bool,
) -> Result<(), String> {
    if !range_only {
        return Ok(());
    }
    let Some((a, b)) = studio.valid_range_bounds() else {
        return Err(t("export.rangeInvalid"));
    };
    trim_document_range(project, a, b)
}

use crate::format::{bytes, eta};
use crate::host::{on_ui, spawn_export};
use crate::i18n::{self, t, tf};
use crate::panes::Msg;
use crate::platform;
use crate::studio::{
    AUDIO_BPS, EXPORT_CRF, EXPORT_SHORT_SIDES, RATES, ReplaceExportTicket, Studio, home_folder,
};
use crate::ui::{ExportData, ExportPhase};
use slint::{ModelRc, SharedString, VecModel};

/// Smallest short side a GIF is written at when the timeline is larger;
/// a timeline already smaller keeps its own size.
const GIF_SHORT_SIDE: u32 = 480;
/// GIFs are written at this rate, which keeps files shareable and still
/// smooth enough for titles and short clips.
const GIF_RATE: (i64, i64) = (12, 1);
/// The video working copy behind a GIF: small, fast to encode and thrown
/// away once the palette-optimised GIF is written.
const GIF_BITRATE_KBPS: u32 = 2_500;

/// What the unified export sheet writes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExportKind {
    /// A normal video, with the chosen codec and container.
    #[default]
    Video,
    /// The timeline's mixed sound only, as M4A (AAC).
    Audio,
    /// SubRip subtitles from the chosen (or busiest) title lane.
    Srt,
    /// Plain UTF-8 words from the same title lane, one cue per line.
    Txt,
    /// An animated, endlessly looping GIF at up to 480px.
    Gif,
}

impl ExportKind {
    pub const ALL: [ExportKind; 5] = [
        ExportKind::Video,
        ExportKind::Audio,
        ExportKind::Srt,
        ExportKind::Txt,
        ExportKind::Gif,
    ];

    pub fn index(self) -> i32 {
        match self {
            ExportKind::Video => 0,
            ExportKind::Audio => 1,
            ExportKind::Srt => 2,
            ExportKind::Txt => 3,
            ExportKind::Gif => 4,
        }
    }

    pub fn from_index(index: i32) -> Self {
        usize::try_from(index)
            .ok()
            .and_then(|index| Self::ALL.get(index))
            .copied()
            .unwrap_or_default()
    }

    fn extension(self) -> &'static str {
        match self {
            ExportKind::Video => "mp4",
            ExportKind::Audio => "m4a",
            ExportKind::Srt => "srt",
            ExportKind::Txt => "txt",
            ExportKind::Gif => "gif",
        }
    }
}

/// Everything that can happen to the export sheet.
#[derive(Clone, Debug)]
pub enum ExportMsg {
    /// The sheet is asked for: the menu, the tray button or ⌘E.
    Open,
    /// The sheet is dismissed.
    Close,
    /// Which kind of file the sheet writes: see [`ExportKind`].
    KindChanged(i32),
    NameEdited(String),
    RateChanged(i32),
    CodecChanged(i32),
    /// One of the platform presets applied: a short side, rate, bitrate
    /// and H.264 chosen for a destination.
    PlatformPreset(usize),
    TenBitChanged(bool),
    /// For an HDR timeline: written HDR (true), or tone-mapped to SDR.
    HdrChanged(bool),
    /// Export only the timeline's in/out range (true) or the whole cut.
    RangeOnly(bool),
    /// Export every non-empty timeline in the project as one queue.
    BatchToggled(bool),
    /// The target bitrate field, in Mbps: the bitrate becomes a custom one.
    BitrateChanged(f32),
    /// Back to the form after a finished or failed render.
    Again,
    /// Pick the destination folder.
    Browse,
    /// The folder the picker answered with for this sheet generation and
    /// project. Carrying the sheet token means a delayed answer from a closed
    /// or replaced sheet (or another project) is ignored instead of changing
    /// the current destination and its remembered preference.
    FolderChosen {
        folder: String,
        open: u32,
        form: u64,
        project: Option<String>,
    },
    /// Show the finished file in the file manager.
    Reveal,
    Start,
    /// A legacy, unbound overwrite answer: never authorises a write.
    Overwrite,
    /// The confirmation sheet's answer, bound to the exact target it showed.
    OverwriteConfirmed(ReplaceExportTicket),
    Cancel,
    /// The render's worker reporting where it is.
    Progress {
        /// Of the whole, `0..=1`.
        fraction: f32,
        /// What it is doing, in the person's language.
        stage: String,
    },
    /// The render's worker is done: the file written, or why not.
    Finished(Result<String, Halt>),
}

/// The export sheet's state.
pub struct ExportPane {
    pub open: bool,
    pub kind: ExportKind,
    /// Every Open bumping this lets the sheet rebuild its kind picker, whose
    /// `Select.current` takes over its binding once the user picks an option.
    pub(crate) opens: u32,
    /// Bumped whenever the sheet's bound timeline/project or open state
    /// changes, so a confirmation from before the change cannot come back
    /// after switching away and returning to the same timeline.
    form_epoch: u64,
    pub name: String,
    pub folder: String,
    pub resolution: usize,
    pub rate: usize,
    /// The bitrate is the typed one, not the recommended one for the
    /// frame and the rate.
    pub custom: bool,
    /// Index into `VideoCodec::ALL`.
    pub codec: usize,
    pub ten_bit: bool,
    /// An HDR timeline written tone-mapped to SDR rather than as it is.
    pub sdr: bool,
    /// Write only the timeline's in/out range. Opened true whenever the
    /// timeline has both marks; the export sheet's range chips can switch
    /// to the whole timeline.
    pub range_only: bool,
    /// Whether the person has explicitly picked a range option on this
    /// open of the sheet. Until they do, marks that appear while the
    /// sheet is open default to range-only on their own.
    range_choice_made: bool,
    /// The timeline this sheet's range and settings belong to. Switching
    /// tabs or projects invalidates the old form so a stale Submit cannot
    /// export the wrong timeline's range.
    bound_sequence: Option<SequenceId>,
    /// The project path the bound timeline came from: two projects may both
    /// contain a timeline with the same id, and must not share a form.
    bound_project: Option<String>,
    /// Set when a switch reset the form under an open sheet: the next
    /// Submit is refused once so the person confirms the new timeline.
    needs_confirm: bool,
    /// The typed bitrate in kbps, the one written when `custom`.
    pub bitrate: u32,
    pub phase: ExportPhase,
    pub progress: f32,
    pub stage: String,
    pub message: String,
    /// Where the finished file is, for Reveal.
    pub written: String,
    /// How big the finished file came out, read off the disk: what the
    /// sheet says was written, never its own estimate.
    written_bytes: u64,
    /// How richly the footage on the timeline was recorded, as the bits
    /// H.264 would give each pixel of a frame to match it: the most of any
    /// one file. Read as the sheet opens; nothing when none can be read.
    footage_bpp: Option<f32>,
    /// When the render started, for a real ETA.
    started_at: Option<std::time::Instant>,
    /// Export every non-empty timeline in tab order instead of just the
    /// timeline showing.
    pub batch: bool,
    /// The queued timelines of the running (or last finished) batch.
    batch_queue: Vec<BatchItem>,
    batch_index: usize,
    batch_total: usize,
    batch_done: usize,
    batch_failed: usize,
    batch_first_error: Option<String>,
    batch_outputs: Vec<String>,
}

impl Default for ExportPane {
    fn default() -> Self {
        Self {
            open: false,
            kind: ExportKind::Video,
            opens: 0,
            form_epoch: 0,
            name: "Untitled".into(),
            folder: home_folder("Movies"),
            resolution: 2,
            rate: 0,
            custom: false,
            codec: 0,
            ten_bit: false,
            sdr: false,
            range_only: false,
            range_choice_made: false,
            bound_sequence: None,
            bound_project: None,
            needs_confirm: false,
            bitrate: 8000,
            phase: ExportPhase::Idle,
            progress: 0.0,
            stage: String::new(),
            message: String::new(),
            written: String::new(),
            written_bytes: 0,
            footage_bpp: None,
            started_at: None,
            batch: false,
            batch_queue: Vec::new(),
            batch_index: 0,
            batch_total: 0,
            batch_done: 0,
            batch_failed: 0,
            batch_first_error: None,
            batch_outputs: Vec::new(),
        }
    }
}

/// R2M test-only view of the export sheet's private fields. The stale-answer
/// tests in `studio/range.rs` compare the whole pane across a replayed
/// answer, including bookkeeping that is not part of the rendered form.
#[cfg(test)]
#[derive(Debug, PartialEq)]
pub(crate) struct R2mPrivateSnapshot {
    pub(crate) form_epoch: u64,
    pub(crate) needs_confirm: bool,
    pub(crate) bound_sequence: Option<SequenceId>,
    pub(crate) bound_project: Option<String>,
    pub(crate) range_choice_made: bool,
    pub(crate) written_bytes: u64,
    pub(crate) started_at_present: bool,
    pub(crate) batch_queue: Vec<(String, String)>,
    pub(crate) batch_index: usize,
    pub(crate) batch_total: usize,
    pub(crate) batch_done: usize,
    pub(crate) batch_failed: usize,
    pub(crate) batch_first_error: Option<String>,
    pub(crate) batch_outputs: Vec<String>,
}

impl ExportPane {
    /// Applies one of the destination presets: a short side, rate, bitrate
    /// and H.264, leaving the timeline's own aspect ratio alone. The exact
    /// 30 or 60 fps rung is picked when offered; otherwise the timeline's
    /// own rate stays.
    fn apply_platform_preset(&mut self, index: usize, studio: &Studio) {
        let (short_side, want_rate, bitrate_kbps) = match index {
            0 => (1080u32, 30i64, 10_000u32), // Douyin
            1 => (1080, 30, 8_000),           // Xiaohongshu
            2 => (1080, 30, 8_000),           // WeChat Channels
            3 => (1080, 60, 12_000),          // Bilibili
            4 => (1080, 30, 12_000),          // YouTube
            _ => return,
        };
        self.kind = ExportKind::Video;
        if self.phase == ExportPhase::Failed {
            self.phase = ExportPhase::Idle;
            self.message.clear();
        }
        let ladder = Self::ladder(studio);
        self.resolution = ladder
            .iter()
            .position(|rung| *rung == short_side)
            .or_else(|| {
                ladder
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, rung)| (**rung as i64 - short_side as i64).abs())
                    .map(|(at, _)| at)
            })
            .unwrap_or(0);
        let rates = Self::rates(studio);
        self.rate = rates
            .iter()
            .position(|&(num, den)| num == want_rate * den)
            .unwrap_or(0);
        self.bitrate = bitrate_kbps;
        self.custom = true;
        self.codec = concat_media::VideoCodec::ALL
            .iter()
            .position(|codec| *codec == concat_media::VideoCodec::H264)
            .unwrap_or(0);
        self.ten_bit = false;
        self.sdr = true;
    }

    /// Invalidate and close the export sheet when another project opens or
    /// the current one closes. The bound timeline id alone cannot identify
    /// a project (two projects can share `tl1`); the old panel must not
    /// carry its form, destination, or confirmation state across.
    pub fn reset_for_project(&mut self) {
        self.open = false;
        self.form_epoch = self.form_epoch.wrapping_add(1);
        if self.phase == ExportPhase::Running || self.is_batch_running() {
            return;
        }
        self.phase = ExportPhase::Idle;
        self.progress = 0.0;
        self.stage.clear();
        self.message.clear();
        self.written.clear();
        self.written_bytes = 0;
        self.started_at = None;
        self.bound_sequence = None;
        self.bound_project = None;
        self.range_only = false;
        self.range_choice_made = false;
        self.needs_confirm = false;
        self.reset_batch();
    }

    /// Tell an open sheet that the shown timeline or project may have
    /// changed. When it has, the old form is invalidated: range defaults
    /// are recomputed for the new timeline and the next Submit asks the
    /// person to confirm.
    pub fn sync_timeline(
        &mut self,
        current: Option<SequenceId>,
        project: Option<&str>,
        valid_range: bool,
        timeline_name: &str,
    ) {
        if !self.open || self.batch || self.is_batch_running() || self.phase == ExportPhase::Running
        {
            return;
        }
        if self.bound_sequence == current && self.bound_project.as_deref() == project {
            return;
        }
        self.form_epoch = self.form_epoch.wrapping_add(1);
        let had_bound = self.bound_sequence.is_some() || self.bound_project.is_some();
        self.bound_sequence = current;
        self.bound_project = project.map(str::to_owned);
        self.range_only = valid_range;
        self.range_choice_made = false;
        self.needs_confirm = had_bound;
        self.progress = 0.0;
        self.phase = ExportPhase::Idle;
        self.message.clear();
        if had_bound {
            self.phase = ExportPhase::Failed;
            self.message = tf("export.timelineChanged", &[&timeline_name]);
        }
    }

    #[cfg(test)]
    pub(crate) fn r2m_test_private_snapshot(&self) -> R2mPrivateSnapshot {
        R2mPrivateSnapshot {
            form_epoch: self.form_epoch,
            needs_confirm: self.needs_confirm,
            bound_sequence: self.bound_sequence,
            bound_project: self.bound_project.clone(),
            range_choice_made: self.range_choice_made,
            written_bytes: self.written_bytes,
            started_at_present: self.started_at.is_some(),
            batch_queue: self
                .batch_queue
                .iter()
                .map(|item| (item.label.clone(), item.output.clone()))
                .collect(),
            batch_index: self.batch_index,
            batch_total: self.batch_total,
            batch_done: self.batch_done,
            batch_failed: self.batch_failed,
            batch_first_error: self.batch_first_error.clone(),
            batch_outputs: self.batch_outputs.clone(),
        }
    }

    /// Put the sheet into a real batch-running shape for the stale-answer
    /// tests, using the same queue builder a batch export uses.
    #[cfg(test)]
    pub(crate) fn r2m_test_mark_batch_running(&mut self, studio: &Studio) {
        let items = self
            .batch_items(studio)
            .expect("R2M batch test needs a valid project snapshot");
        assert!(
            !items.is_empty(),
            "R2M batch test needs at least one non-empty timeline"
        );
        self.batch = true;
        self.phase = ExportPhase::Running;
        self.progress = 0.375;
        self.stage = format!("批量 1/{} · {} · 编码中", items.len(), items[0].label);
        self.message = "R2M batch export in progress".into();
        self.written = items[0].output.clone();
        self.written_bytes = 123_456;
        self.started_at = Some(std::time::Instant::now());
        self.batch_queue = items;
        self.batch_total = self.batch_queue.len();
        self.batch_index = 0;
        self.batch_done = 0;
        self.batch_failed = 0;
        self.batch_first_error = None;
        self.batch_outputs.clear();
        self.needs_confirm = false;
    }

    /// Applies one message. The studio is the rest of the window, for
    /// what the sheet needs to know and to start; the pane's own state is
    /// `self`, and while this runs the studio's copy of it is a blank the
    /// pane must not read.
    pub fn update(&mut self, msg: ExportMsg, studio: &mut Studio) {
        match msg {
            ExportMsg::Open => {
                self.open = true;
                self.opens = self.opens.wrapping_add(1);
                self.form_epoch = self.form_epoch.wrapping_add(1);
                self.phase = ExportPhase::Idle;
                self.message.clear();
                self.kind = ExportKind::Video;
                // The timeline's own size: the one rung that can be picked;
                // and its own rate, first on the rate list. Destination
                // folder is set when the project opens (#750 / #836): the
                // project folder, or a Browse pick remembered for it.
                self.resolution = Self::own_rung(studio);
                self.rate = 0;
                self.bound_sequence = doc_view::showing(studio.committed());
                self.bound_project = studio
                    .session
                    .as_ref()
                    .map(|session| session.path().to_owned());
                self.range_only = studio.valid_range_bounds().is_some();
                self.range_choice_made = false;
                self.needs_confirm = false;
                self.batch = false;
                self.reset_batch();
                self.footage_bpp = footage_bpp(studio);
                self.follow_canvas(studio);
            }
            ExportMsg::Close => {
                self.open = false;
                self.form_epoch = self.form_epoch.wrapping_add(1);
            }
            ExportMsg::RangeOnly(on) => {
                self.range_only = on;
                self.range_choice_made = true;
                self.needs_confirm = false;
            }
            ExportMsg::BatchToggled(on) => {
                if self.phase == ExportPhase::Running {
                    return;
                }
                self.batch = on && self.kind == ExportKind::Video;
                self.phase = ExportPhase::Idle;
                self.message.clear();
                self.written.clear();
                self.written_bytes = 0;
                self.progress = 0.0;
                self.reset_batch();
            }
            ExportMsg::KindChanged(index) => {
                self.kind = ExportKind::from_index(index);
                self.needs_confirm = false;
                if self.kind != ExportKind::Video {
                    self.batch = false;
                    self.reset_batch();
                }
                if self.phase == ExportPhase::Failed {
                    self.phase = ExportPhase::Idle;
                    self.message.clear();
                }
            }
            ExportMsg::NameEdited(name) => self.name = name,
            ExportMsg::RateChanged(index) => {
                self.rate = (index.max(0) as usize).min(Self::rates(studio).len() - 1);
            }
            // A codec this device cannot encode is not taken: the picker
            // says so under it, and the choice before stands.
            ExportMsg::CodecChanged(index) => {
                let index = (index.max(0) as usize).min(concat_media::VideoCodec::ALL.len() - 1);
                if writable(concat_media::VideoCodec::ALL[index]) {
                    self.codec = index;
                }
            }
            ExportMsg::TenBitChanged(on) => self.ten_bit = on,
            ExportMsg::PlatformPreset(index) => self.apply_platform_preset(index, studio),
            ExportMsg::HdrChanged(on) => self.sdr = !on,
            ExportMsg::BitrateChanged(mbps) => {
                if mbps.is_finite() {
                    self.bitrate = ((mbps * 1000.0).round() as u32).clamp(500, 400_000);
                    self.custom = true;
                }
            }
            ExportMsg::Again => {
                self.phase = ExportPhase::Idle;
                self.progress = 0.0;
                self.message.clear();
                self.written.clear();
                self.written_bytes = 0;
                self.reset_batch();
            }
            // The picker runs with the studio unborrowed and answers as a
            // message of its own; see `host::after_dialog`.
            ExportMsg::Browse => {
                let title = i18n::t("export.exportTo");
                let current = self.folder.clone();
                let open = self.opens;
                let form = self.form_epoch;
                let project = studio
                    .session
                    .as_ref()
                    .map(|session| session.path().to_owned());
                crate::host::after_dialog(
                    move || platform::pick_folder(&title, &current),
                    move |studio, _, _, folder| {
                        studio.handle(Msg::Export(ExportMsg::FolderChosen {
                            folder: folder.to_string_lossy().into_owned(),
                            open,
                            form,
                            project: project.clone(),
                        }));
                    },
                );
            }
            ExportMsg::FolderChosen {
                folder,
                open,
                form,
                project,
            } => {
                let current_project = studio
                    .session
                    .as_ref()
                    .map(|session| session.path().to_owned());
                if !self.open
                    || open != self.opens
                    || form != self.form_epoch
                    || project != current_project
                    || self.bound_project != current_project
                {
                    log::debug!("export: ignored a folder choice for a stale sheet or project");
                    return;
                }
                self.folder = folder;
                // Remember the Browse pick for this project so the next open
                // uses it instead of the project folder (#836).
                if let Some(session) = studio.session.as_ref() {
                    let path = session.path().to_string();
                    studio
                        .prefs
                        .export_folders
                        .insert(path, self.folder.clone());
                    studio.prefs.save(&studio.host.dirs);
                }
            }
            ExportMsg::Reveal => {
                if !self.written.is_empty()
                    && let Err(error) = platform::reveal(&self.written)
                {
                    studio.notify(&i18n::tf("export.couldNotShowFile", &[&error]), true);
                }
            }
            ExportMsg::Start => {
                if self.batch {
                    self.start_batch(studio);
                } else {
                    self.start(studio);
                }
            }
            ExportMsg::Overwrite => {
                // A ticketless answer is always stale relative to a live
                // export or a newer replace question. It must not fail the
                // running task, clobber its progress/target/message, or
                // consume the current question.
                if self.overwrite_answer_blocked() {
                    log::debug!(
                        "export: ignored a ticketless overwrite answer while a task is running"
                    );
                    return;
                }
                if matches!(
                    studio.confirm,
                    Some(crate::studio::Confirm::ReplaceExport { .. })
                ) {
                    log::debug!(
                        "export: ignored a ticketless overwrite answer while a replace question is pending"
                    );
                    return;
                }
                // An answer without the ticket of the confirmation it came
                // from cannot authorise replacing anything. It still retires
                // the one-time switch notice, since this refusal is that notice.
                self.needs_confirm = false;
                self.phase = ExportPhase::Failed;
                self.message = t("export.timelineChangedConfirm");
            }
            ExportMsg::OverwriteConfirmed(ticket) => self.confirm_overwrite(studio, ticket),
            ExportMsg::Cancel => {
                studio.host.exporter.cancel();
                self.phase = ExportPhase::Idle;
                self.progress = 0.0;
                self.batch_done = 0;
                self.batch_failed = 0;
                self.reset_batch();
            }
            ExportMsg::Progress { fraction, stage } => {
                if self.phase == ExportPhase::Running {
                    // Gone back: the export started again from its first
                    // frame on the slower encoder, and the time left is
                    // reckoned from there.
                    if fraction < self.progress && !self.is_batch_running() {
                        self.started_at = Some(std::time::Instant::now());
                    }
                    if self.is_batch_running() && self.batch_total > 0 {
                        let item_fraction = fraction.clamp(0.0, 1.0);
                        self.progress = ((self.batch_index as f32 + item_fraction)
                            / self.batch_total as f32)
                            .clamp(0.0, 1.0);
                        let label = self
                            .batch_queue
                            .get(self.batch_index)
                            .map(|item| item.label.as_str())
                            .unwrap_or("");
                        self.stage = format!(
                            "批量 {}/{} · {label} · {stage}",
                            self.batch_index + 1,
                            self.batch_total
                        );
                    } else {
                        self.progress = fraction.clamp(0.0, 1.0);
                        self.stage = stage;
                    }
                }
            }
            ExportMsg::Finished(Ok(written)) => {
                if self.is_batch_running() {
                    self.written = written.clone();
                    self.batch_outputs.push(written);
                    self.batch_done += 1;
                    self.batch_index += 1;
                    if self.batch_index < self.batch_total {
                        self.progress = self.batch_index as f32 / self.batch_total as f32;
                        self.launch_next_batch(studio);
                    } else {
                        self.finish_batch(studio, true);
                    }
                    return;
                }
                self.phase = ExportPhase::Done;
                self.progress = 1.0;
                self.written_bytes = std::fs::metadata(&written).map_or(0, |meta| meta.len());
                self.written = written;
                studio.notify(&t("export.exportFinished"), false);
            }
            // Cancelled: nothing to say. Asked for through the sheet, it
            // already went back to idle; stopped any other way, it does
            // so here rather than go on showing an export that has ended.
            ExportMsg::Finished(Err(Halt::Cancelled)) => {
                if self.phase == ExportPhase::Running {
                    self.phase = ExportPhase::Idle;
                    self.progress = 0.0;
                    self.reset_batch();
                }
            }
            // A failure is said whatever the sheet shows: Cancel pressed
            // as an export was failing does not make its failure a cancel.
            ExportMsg::Finished(Err(Halt::Failed(error))) => {
                if self.is_batch_running() {
                    if self.batch_first_error.is_none() {
                        self.batch_first_error = Some(error.clone());
                    }
                    self.batch_failed += 1;
                    self.batch_index += 1;
                    if self.batch_index < self.batch_total {
                        self.progress = self.batch_index as f32 / self.batch_total as f32;
                        self.launch_next_batch(studio);
                    } else {
                        self.finish_batch(studio, false);
                    }
                    return;
                }
                self.phase = ExportPhase::Failed;
                self.message = error.clone();
                studio.notify(&tf("export.exportFailed", &[&error]), true);
            }
        }
    }

    /// The resolution ladder for this project: the standard short sides,
    /// with the project's own among them where it is not already - a
    /// custom frame has its own rung - from largest to smallest.
    fn ladder(studio: &Studio) -> Vec<u32> {
        let mut rungs: Vec<u32> = EXPORT_SHORT_SIDES.to_vec();
        let own = Self::own_short(studio);
        if !rungs.contains(&own) {
            rungs.push(own);
        }
        rungs.sort_unstable_by(|a, b| b.cmp(a));
        rungs
    }

    /// The rates the sheet offers: the timeline's own first - what it is
    /// exported at unless the person picks another - then every other
    /// rate a project can be made at. A 25 fps cut used to export at 30
    /// unless someone noticed (audit 2026-10-04, #8).
    fn rates(studio: &Studio) -> Vec<(i64, i64)> {
        let rate = showing_frame(studio).rate;
        Self::rates_around((i64::from(rate.num()), i64::from(rate.den()).max(1)))
    }

    /// [`ExportPane::rates`] for a timeline at `own`.
    fn rates_around(own: (i64, i64)) -> Vec<(i64, i64)> {
        let same = |(num, den): (i64, i64)| num * own.1 == own.0 * den;
        std::iter::once(own)
            .chain(
                RATES
                    .iter()
                    .map(|&(_, num, den)| (num, den))
                    .filter(|&rate| !same(rate)),
            )
            .collect()
    }

    /// The rate the export renders at.
    fn rate(&self, studio: &Studio) -> (i64, i64) {
        let rates = Self::rates(studio);
        rates[self.rate.min(rates.len() - 1)]
    }

    /// A rate as the sheet names it: "23.976 fps", "25 fps".
    fn rate_name((num, den): (i64, i64)) -> String {
        let name = match RATES.iter().find(|&&(_, n, d)| n * den == num * d) {
            Some((name, _, _)) => (*name).to_owned(),
            None => {
                let fps = format!("{:.3}", crate::studio::fps_of(num, den));
                fps.trim_end_matches('0').trim_end_matches('.').to_owned()
            }
        };
        format!("{name} fps")
    }

    /// The project's short side, in pixels.
    fn own_short(studio: &Studio) -> u32 {
        let (width, height) = studio.output_size();
        width.min(height).max(2)
    }

    /// The short side a GIF is written at: the timeline's own when it is
    /// already small enough, else 480 pixels.
    fn gif_short(studio: &Studio) -> u32 {
        Self::own_short(studio).clamp(2, GIF_SHORT_SIDE)
    }

    /// The GIF's frame, along the project's aspect with even sides so its
    /// intermediate H.264 copy encodes cleanly.
    fn gif_size(&self, studio: &Studio) -> (u32, u32) {
        Self::frame_for(studio, Self::gif_short(studio))
    }

    /// The rung of the ladder that is the project's own size: the one
    /// the sheet lets be picked, since an edit exports at the size it was
    /// cut at. https://github.com/jub0t/Concat/issues/109
    fn own_rung(studio: &Studio) -> usize {
        let own = Self::own_short(studio);
        Self::ladder(studio)
            .iter()
            .position(|rung| *rung == own)
            .unwrap_or(0)
    }

    /// `short` scaled along the project's aspect and rounded to even
    /// dimensions, which is what the encoder's chroma subsampling needs.
    fn frame_for(studio: &Studio, short: u32) -> (u32, u32) {
        let (project_w, project_h) = studio.output_size();
        let (project_w, project_h) = (project_w.max(1) as f64, project_h.max(1) as f64);
        let even = |side: f64| ((side / 2.0).round() as u32 * 2).max(2);
        if project_w >= project_h {
            (even(short as f64 * project_w / project_h), short)
        } else {
            (short, even(short as f64 * project_h / project_w))
        }
    }

    /// The frame the export renders at: the sheet's rung of the ladder,
    /// along the project's aspect.
    pub fn size(&self, studio: &Studio) -> (u32, u32) {
        let ladder = Self::ladder(studio);
        let short = ladder[self.resolution.min(ladder.len() - 1)];
        Self::frame_for(studio, short)
    }

    /// The bitrate the file is written at, in kbps: the typed one, or the
    /// recommended one, which follows the frame, the rate, the codec and
    /// the footage until a bitrate is typed. Rounded to half a megabit,
    /// as a person would say it.
    ///
    /// The recommended one is never less than what YouTube asks uploads
    /// at for the frame - 5 Mbps at 720p, 8 at 1080p, 16 at 1440p and 40
    /// at 4K, half again above 30 fps - which every other platform takes
    /// too, less for HEVC and AV1, which spend fewer bits on the same
    /// picture, and a quarter more at ten bits. Nor is it less than the
    /// footage was recorded at, up to twice that: a phone's 1080p is
    /// about 16 Mbps, and an export of it at 8 would throw half of it
    /// away when nobody asked for a smaller file.
    pub fn target_kbps(&self, studio: &Studio) -> u32 {
        if self.custom {
            return self.bitrate;
        }
        let (width, height) = self.size(studio);
        let (num, den) = self.rate(studio);
        let fps = num as f32 / den.max(1) as f32;
        recommended_kbps(
            (width, height),
            fps,
            self.codec(studio).size_factor() * if self.deep(studio) { 1.25 } else { 1.0 },
            self.footage_bpp,
        )
    }

    /// Whether this sheet intends to export only a marked range. Once range
    /// export was chosen (or defaulted while a valid range exists), a range
    /// that becomes invalid is an error, never a silent fallback to whole.
    fn range_effective(&self, studio: &Studio) -> bool {
        !self.batch
            && (self.range_only
                || (!self.range_choice_made && studio.valid_range_bounds().is_some()))
    }

    /// Build the immutable project snapshot a queued render receives. This is
    /// the task boundary: edits, timeline switches or deletions after it can
    /// no longer change the export's media, range or duration.
    pub(crate) fn project_for_export(&self, studio: &Studio) -> Result<Document<Model>, String> {
        let Some(session) = studio.session.as_ref() else {
            return Err("no project is open".into());
        };
        let mut project = session.document();
        trim_project_range(&mut project, studio, self.range_effective(studio))?;
        Ok(project)
    }

    /// Why a range export cannot be written now, if it cannot.
    fn range_problem(&self, studio: &Studio) -> Option<String> {
        if !self.range_effective(studio) {
            return None;
        }
        if studio.valid_range_bounds().is_some() {
            return None;
        }
        Some(t("export.rangeInvalid"))
    }

    /// The stretch this export will actually write, in seconds: the in/out
    /// range when range export is on, otherwise the whole timeline. The
    /// marks are validated against the timeline's own length so the
    /// estimate and the summary match what KeepRange can keep.
    fn export_duration(&self, studio: &Studio) -> f32 {
        let duration = studio.duration().max(0.0);
        if self.range_effective(studio) {
            if let Some((a, b)) = studio.valid_range_bounds() {
                return (b - a).max(0.0);
            }
            return 0.0;
        }
        duration
    }

    /// The subtitles a text export will write. With range export on they
    /// come from a scratch trimmed copy, so cues outside the range are
    /// dropped and times inside it are shifted to start at zero, matching
    /// the video/audio export.
    fn text_cues(&self, studio: &Studio) -> Result<Vec<crate::srt::Cue>, String> {
        if !self.range_effective(studio) {
            return Ok(export_cues(studio));
        }
        let Some(session) = studio.session.as_ref() else {
            return Ok(export_cues(studio));
        };
        let mut project = session.document();
        trim_project_range(&mut project, studio, true)?;
        Ok(match crate::panes::captions::export_lane(studio) {
            Some(lane) => crate::srt::title_cues(&project, Some(lane.lane)),
            None => Vec::new(),
        })
    }

    /// The file's size, in bytes, before it is written: the bitrate is an
    /// average the encoder holds to, and comes in under on footage too
    /// calm to need it, so this is the most it should come to, about.
    pub fn size_bytes(&self, studio: &Studio) -> f32 {
        let video = self.target_kbps(studio) as f32 * 1000.0;
        (video + AUDIO_BPS) * self.export_duration(studio).max(1.0) / 8.0
    }

    /// The codec a sheet opens on follows the canvas (#456): a timeline
    /// that lets something show through opens on ProRes 4444, which every
    /// editor takes with its alpha (VP9 where ProRes cannot be written),
    /// and an opaque one leaves an alpha codec picked for an overlay
    /// before for H.264, rather than writing it hundreds of megabits it
    /// has no use for. Within the sheet the pick is the person's.
    fn follow_canvas(&mut self, studio: &Studio) {
        use concat_media::VideoCodec;
        let chosen = VideoCodec::ALL[self.codec.min(VideoCodec::ALL.len() - 1)];
        let see_through = showing_frame(studio).canvas.a < 255;
        let wanted = if see_through && !chosen.keeps_alpha() {
            [VideoCodec::ProRes4444, VideoCodec::Vp9Alpha]
                .into_iter()
                .find(|codec| writable(*codec))
        } else if !see_through && chosen.keeps_alpha() {
            Some(VideoCodec::H264)
        } else {
            None
        };
        if let Some(index) =
            wanted.and_then(|codec| VideoCodec::ALL.iter().position(|c| *c == codec))
        {
            self.codec = index;
        }
    }

    /// The codec the sheet has chosen, before any HDR upgrade.
    fn chosen_codec(&self) -> concat_media::VideoCodec {
        concat_media::VideoCodec::ALL[self.codec.min(concat_media::VideoCodec::ALL.len() - 1)]
    }

    /// The codec the sheet has chosen - HEVC for an HDR file where H.264
    /// was, since H.264 does not carry HDR.
    pub fn codec(&self, studio: &Studio) -> concat_media::VideoCodec {
        self.codec_for_frame(&showing_frame(studio))
    }

    fn codec_for_frame(&self, frame: &Frame) -> concat_media::VideoCodec {
        let codec = self.chosen_codec();
        if self.hdr_for_frame(frame) && codec == concat_media::VideoCodec::H264 {
            concat_media::VideoCodec::Hevc
        } else {
            codec
        }
    }

    /// Whether the file is written HDR: the timeline is, the sheet was
    /// not told to tone-map it to SDR, and the codec an HDR file would be
    /// written in can be written at ten bits here - on a phone it cannot,
    /// and the file is tone-mapped rather than failing.
    pub fn hdr(&self, studio: &Studio) -> bool {
        self.hdr_for_frame(&showing_frame(studio))
    }

    fn hdr_for_frame(&self, frame: &Frame) -> bool {
        let chosen = self.chosen_codec();
        let deep = match chosen {
            concat_media::VideoCodec::H264 => concat_media::VideoCodec::Hevc,
            codec => codec,
        };
        // An overlay that keeps its alpha is written SDR: the export
        // tone-maps an HDR timeline for it.
        !chosen.keeps_alpha()
            && is_hdr(&frame.color)
            && !self.sdr
            && deep.ten_bit_available()
            && writable(deep)
    }

    /// Whether the file is written at ten bits: HDR always, SDR when the
    /// switch asks and the codec can be written that deep here.
    pub fn deep(&self, studio: &Studio) -> bool {
        self.deep_for_frame(&showing_frame(studio))
    }

    fn deep_for_frame(&self, frame: &Frame) -> bool {
        self.hdr_for_frame(frame)
            || (self.ten_bit && self.codec_for_frame(frame).ten_bit_available())
    }

    fn is_batch_running(&self) -> bool {
        self.batch
            && self.phase == ExportPhase::Running
            && !self.batch_queue.is_empty()
            && self.batch_index < self.batch_total
    }

    /// Whether an overwrite answer is looking at a live single or batch
    /// job whose phase, progress, target, message and job slot must stay
    /// exactly as the worker reports them.
    fn overwrite_answer_blocked(&self) -> bool {
        self.phase == ExportPhase::Running || self.is_batch_running()
    }

    fn reset_batch(&mut self) {
        self.batch_queue.clear();
        self.batch_index = 0;
        self.batch_total = 0;
        self.batch_done = 0;
        self.batch_failed = 0;
        self.batch_first_error = None;
        self.batch_outputs.clear();
    }

    /// Count non-empty timelines in tab order: what a batch export will write.
    fn non_empty_timelines_in(doc: &Model) -> Vec<SequenceId> {
        doc.view
            .tabs
            .iter()
            .copied()
            .filter(|id| doc.sequences.contains(*id) && !doc_view::items_of(doc, *id).is_empty())
            .collect()
    }

    fn non_empty_timelines(studio: &Studio) -> Vec<SequenceId> {
        Self::non_empty_timelines_in(studio.committed())
    }

    /// Build the batch queue from the project's tabs, each timeline keeping
    /// its own frame and (unless a non-default fps was picked) its own rate.
    /// Every item's snapshot comes from the same committed document the
    /// queue was listed from, and its showing id is verified before it is
    /// queued.
    pub(crate) fn batch_items(
        &self,
        studio: &Studio,
    ) -> Result<Vec<BatchItem>, BatchSnapshotError> {
        let Some(session) = studio.session.as_ref() else {
            return Err(BatchSnapshotError {
                timeline: String::new(),
                reason: "no project is open".into(),
            });
        };
        let base = session.document();
        let project_dir = session.path().to_owned();
        let folder = self.folder.trim_end_matches('/');
        let picked_rate = (self.rate != 0).then(|| self.rate(studio));
        let mut taken: HashSet<String> = HashSet::new();
        let mut items = Vec::new();
        for sequence in Self::non_empty_timelines_in(&base) {
            let Some(entry) = base.sequences.get(sequence) else {
                continue;
            };
            let frame = &entry.frame;
            let width = frame.width.get().max(2);
            let height = frame.height.get().max(2);
            let hdr = self.hdr_for_frame(frame);
            let deep = self.deep_for_frame(frame);
            let codec = self.codec_for_frame(frame);
            let rate = picked_rate.unwrap_or((
                i64::from(frame.rate.num()),
                i64::from(frame.rate.den()).max(1),
            ));
            let fps = rate.0 as f32 / rate.1.max(1) as f32;
            let bitrate_kbps = if self.custom {
                self.bitrate
            } else {
                recommended_kbps(
                    (width, height),
                    fps,
                    codec.size_factor() * if deep { 1.25 } else { 1.0 },
                    self.footage_bpp,
                )
            };
            let extension = codec.container();
            let (_, output) = unique_batch_stem(&entry.name, folder, extension, &mut taken);
            let snapshot = snapshot_timeline(&base, sequence, &entry.name)?;
            if doc_view::showing(&snapshot) != Some(sequence) {
                return Err(BatchSnapshotError {
                    timeline: entry.name.clone(),
                    reason: "the snapshot still shows another timeline".into(),
                });
            }
            items.push(BatchItem {
                sequence,
                document: snapshot,
                label: entry.name.clone(),
                project_dir: project_dir.clone(),
                folder: folder.to_owned(),
                output,
                width,
                height,
                rate,
                hdr,
                deep,
                codec,
                bitrate_kbps,
            });
        }
        Ok(items)
    }

    fn start_batch(&mut self, studio: &mut Studio) {
        self.message.clear();
        self.written.clear();
        self.written_bytes = 0;
        if self.kind != ExportKind::Video {
            self.batch = false;
            self.phase = ExportPhase::Failed;
            self.message = "批量导出目前支持视频格式；请先切回视频。".into();
            return;
        }
        if studio.session.is_none() {
            return;
        }
        let items = match self.batch_items(studio) {
            Ok(items) => items,
            Err(error) => {
                self.reset_batch();
                self.phase = ExportPhase::Failed;
                self.message = tf(
                    "export.batchSnapshotFailed",
                    &[&error.timeline, &error.reason],
                );
                return;
            }
        };
        if items.is_empty() {
            self.phase = ExportPhase::Failed;
            self.message = "工程里没有可批量导出的非空时间线。".into();
            return;
        }
        self.batch_queue = items;
        self.batch_total = self.batch_queue.len();
        self.batch_index = 0;
        self.batch_done = 0;
        self.batch_failed = 0;
        self.batch_first_error = None;
        self.batch_outputs.clear();
        self.phase = ExportPhase::Running;
        self.progress = 0.0;
        self.started_at = Some(std::time::Instant::now());
        self.launch_next_batch(studio);
    }

    fn launch_next_batch(&mut self, studio: &mut Studio) {
        if let Some(item) = self.batch_queue.get(self.batch_index).cloned() {
            self.stage = format!(
                "批量 {}/{} · {} · {}",
                self.batch_index + 1,
                self.batch_total,
                item.label,
                t("export.preparing")
            );
        } else {
            self.finish_batch(studio, true);
            return;
        }
        // The queue names each file uniquely when it is built. If an
        // unrelated file has since taken that exact name, move this item to
        // the next unique name rather than overwriting it without asking.
        retarget_occupied_batch_item(&mut self.batch_queue, self.batch_index);
        self.begin(studio, true);
        if self.phase == ExportPhase::Failed {
            // Could not even claim the exporter slot: count it and move on.
            let error = self.message.clone();
            if self.batch_first_error.is_none() {
                self.batch_first_error = Some(error);
            }
            self.batch_failed += 1;
            self.batch_index += 1;
            if self.batch_index < self.batch_total {
                self.phase = ExportPhase::Running;
                self.progress = self.batch_index as f32 / self.batch_total as f32;
                self.launch_next_batch(studio);
            } else {
                self.finish_batch(studio, false);
            }
        }
    }

    fn finish_batch(&mut self, studio: &mut Studio, all_ok: bool) {
        self.written_bytes = self
            .batch_outputs
            .iter()
            .filter_map(|path| std::fs::metadata(path).ok())
            .map(|meta| meta.len())
            .sum();
        if let Some(first) = self.batch_outputs.first() {
            self.written = first.clone();
        } else {
            self.written = self.folder.trim_end_matches('/').to_owned();
        }
        self.progress = 1.0;
        let total = self.batch_total;
        let done = self.batch_done;
        let failed = self.batch_failed;
        self.phase = if failed == 0 && all_ok {
            ExportPhase::Done
        } else if done == 0 {
            ExportPhase::Failed
        } else {
            ExportPhase::Done
        };
        if self.phase == ExportPhase::Failed {
            self.message = if let Some(error) = &self.batch_first_error {
                format!("批量导出失败：0/{total} 条成功 · {error}")
            } else {
                format!("批量导出失败：0/{total} 条成功")
            };
            studio.notify(&self.message.clone(), true);
        } else if failed > 0 {
            studio.notify(
                &format!("批量导出结束：成功 {done}/{total} 条，失败 {failed} 条"),
                true,
            );
        } else {
            studio.notify(&format!("批量导出完成：{done} 条时间线已导出"), false);
        }
        self.batch_index = total;
    }

    /// The single-file output path the current form would write.
    fn current_single_output(&self, studio: &Studio) -> Option<String> {
        let extension = match self.kind {
            ExportKind::Video => self.codec(studio).container(),
            other => other.extension(),
        };
        let name = file_name(&self.name)?;
        Some(format!(
            "{}/{name}.{extension}",
            self.folder.trim_end_matches('/')
        ))
    }

    /// The exact intention a replace-export confirmation is being asked for.
    fn replace_ticket(&self, studio: &Studio, output: &str, question: u64) -> ReplaceExportTicket {
        ReplaceExportTicket {
            question,
            path: output.to_owned(),
            project: studio
                .session
                .as_ref()
                .map(|session| session.path().to_owned()),
            sequence: doc_view::showing(studio.committed()),
            open: self.opens,
            form: self.form_epoch,
            kind: self.kind,
            range: if self.range_effective(studio) {
                studio.valid_range_bounds()
            } else {
                None
            },
            batch: self.batch,
        }
    }

    /// Accept a replace confirmation only if every part of the form and the
    /// project still matches the ticket it was asked for. A stale answer
    /// stops with a retryable error; it never starts a write for a newer
    /// target.
    fn confirm_overwrite(&mut self, studio: &mut Studio, ticket: ReplaceExportTicket) {
        // A delayed/replayed answer must not fail a newer running task,
        // alter its progress/target/message, or consume the consent/slot
        // belonging to the current job or question.
        if self.overwrite_answer_blocked() {
            log::debug!("export: ignored an overwrite confirmation while a task is running");
            return;
        }
        if matches!(
            studio.confirm,
            Some(crate::studio::Confirm::ReplaceExport { .. })
        ) {
            log::debug!(
                "export: ignored an overwrite confirmation while a replace question is pending"
            );
            return;
        }
        if !studio.take_replace_consent(&ticket) {
            self.phase = ExportPhase::Failed;
            self.message = t("export.timelineChangedConfirm");
            return;
        }
        let current_path = self.current_single_output(studio);
        let current = ReplaceExportTicket {
            question: ticket.question,
            path: current_path.clone().unwrap_or_default(),
            project: studio
                .session
                .as_ref()
                .map(|session| session.path().to_owned()),
            sequence: doc_view::showing(studio.committed()),
            open: self.opens,
            form: self.form_epoch,
            kind: self.kind,
            range: if self.range_effective(studio) {
                studio.valid_range_bounds()
            } else {
                None
            },
            batch: self.batch,
        };
        if !self.open
            || self.batch
            || current_path.is_none()
            || ticket != current
            || self.bound_project
                != studio
                    .session
                    .as_ref()
                    .map(|session| session.path().to_owned())
            || self.bound_sequence != doc_view::showing(studio.committed())
        {
            self.phase = ExportPhase::Failed;
            self.message = t("export.timelineChangedConfirm");
            return;
        }
        self.begin(studio, true);
    }

    /// The token a Browse callback must carry back for this sheet state.
    #[cfg(test)]
    pub(crate) fn folder_choice_token(&self) -> (u32, u64) {
        (self.opens, self.form_epoch)
    }

    /// The project folder a single export or a queued batch item reads its
    /// media from: a batch item keeps the folder of the project it was
    /// submitted for, never the live session of whatever project is showing.
    pub(crate) fn project_dir_for_export(
        &self,
        batch_item: Option<&BatchItem>,
        studio: &Studio,
    ) -> Option<String> {
        match batch_item {
            Some(item) => Some(item.project_dir.clone()),
            None => studio
                .session
                .as_ref()
                .map(|session| session.path().to_owned()),
        }
    }

    /// Starts the render on a worker, once the name is a file's and no
    /// file is already there; its reports come back as messages.
    fn start(&mut self, studio: &mut Studio) {
        self.begin(studio, false);
    }

    /// [`ExportPane::start`], with `overwrite` saying the person has
    /// answered the sheet that asked about the file already there.
    fn begin(&mut self, studio: &mut Studio, overwrite: bool) {
        let batch_item = if self.is_batch_running() {
            self.batch_queue.get(self.batch_index).cloned()
        } else {
            None
        };
        if batch_item.is_none() && studio.session.is_none() {
            return;
        }
        if batch_item.is_none() {
            let showing = doc_view::showing(studio.committed());
            let project_changed = self.bound_project.as_deref()
                != studio.session.as_ref().map(|session| session.path());
            if self.bound_sequence != showing || project_changed {
                self.bound_sequence = showing;
                self.bound_project = studio
                    .session
                    .as_ref()
                    .map(|session| session.path().to_owned());
                self.range_only = studio.valid_range_bounds().is_some();
                self.range_choice_made = false;
                self.needs_confirm = false;
                self.phase = ExportPhase::Failed;
                self.message = t("export.timelineChangedConfirm");
                return;
            }
            if self.needs_confirm {
                self.needs_confirm = false;
                self.phase = ExportPhase::Failed;
                self.message = t("export.timelineChangedConfirm");
                return;
            }
            if let Some(problem) = self.range_problem(studio) {
                self.phase = ExportPhase::Failed;
                self.message = problem;
                return;
            }
        }
        if let Some(item) = &batch_item
            && doc_view::showing(&item.document) != Some(item.sequence)
        {
            self.phase = ExportPhase::Failed;
            self.message = tf(
                "export.batchSnapshotFailed",
                &[&item.label, &t("export.batchSnapshotWrongTimeline")],
            );
            return;
        }
        let has_items = match &batch_item {
            Some(item) => !doc_view::items_of(&item.document, item.sequence).is_empty(),
            None => !doc_view::items(studio.committed()).is_empty(),
        };
        if !has_items {
            self.phase = ExportPhase::Failed;
            self.message = if batch_item.is_some() {
                "该时间线没有可导出的内容".into()
            } else {
                t("export.nothingTimelineExport")
            };
            return;
        }
        let extension = match &batch_item {
            Some(item) => item.codec.container(),
            None => match self.kind {
                ExportKind::Video => self.codec(studio).container(),
                other => other.extension(),
            },
        };
        let output = if let Some(item) = &batch_item {
            item.output.clone()
        } else {
            // The name is a file's, or the sheet says what is wrong with it: an
            // empty one wrote a hidden `.mp4`, and a slash made folders (audit
            // 2026-10-09, finding 7).
            let Some(name) = file_name(&self.name) else {
                self.phase = ExportPhase::Failed;
                self.message = t("export.nameNeedsToBeAFileName");
                return;
            };
            format!("{}/{name}.{extension}", self.folder.trim_end_matches('/'))
        };
        // A file already there is replaced once the person has said so:
        // the confirmation sheet asks, and its answer comes back as
        // `Overwrite`. Nothing is written until then; the engine renders
        // beside the file and renames over it at the end. Batch items are
        // given unique names when the queue is built, so they never ask.
        if batch_item.is_none() && !overwrite && std::path::Path::new(&output).exists() {
            let question = studio.next_replace_question();
            let ticket = self.replace_ticket(studio, &output, question);
            studio.confirm = Some(crate::studio::Confirm::ReplaceExport {
                path: output,
                ticket,
            });
            return;
        }
        let job = match studio.host.exporter.begin() {
            Ok(job) => job,
            Err(error) => {
                self.phase = ExportPhase::Failed;
                self.message = error;
                return;
            }
        };
        if batch_item.is_none() && matches!(self.kind, ExportKind::Srt | ExportKind::Txt) {
            drop(job);
            self.finish_text_export(studio, &output);
            return;
        }
        if batch_item.is_none() && self.kind == ExportKind::Audio {
            let spec = ExportSpec {
                output: output.clone(),
                crf: EXPORT_CRF,
                preset: "veryfast".into(),
                codec: concat_media::VideoCodec::H264,
                ten_bit: false,
                rate_mode: concat_media::RateMode::Average,
                bitrate_kbps: AUDIO_BPS as u32,
                color_range: ColorRange::Limited,
                hdr: false,
            };
            self.spawn_audio(studio, job, spec);
            return;
        }
        if batch_item.is_none() && self.kind == ExportKind::Gif {
            let (gif_width, gif_height) = self.gif_size(studio);
            let working = gif_working_path(&output);
            let spec = ExportSpec {
                output: working.to_string_lossy().into_owned(),
                crf: EXPORT_CRF,
                preset: "veryfast".into(),
                codec: concat_media::VideoCodec::H264,
                ten_bit: false,
                rate_mode: concat_media::RateMode::Average,
                bitrate_kbps: GIF_BITRATE_KBPS,
                color_range: ColorRange::Limited,
                hdr: false,
            };
            self.spawn_gif(studio, job, spec, output, working, gif_width, gif_height);
            return;
        }
        let project = if let Some(item) = &batch_item {
            item.document.clone()
        } else {
            match self.project_for_export(studio) {
                Ok(project) => project,
                Err(error) => {
                    self.phase = ExportPhase::Failed;
                    self.message = error;
                    return;
                }
            }
        };
        let Some(project_dir) = self.project_dir_for_export(batch_item.as_ref(), studio) else {
            return;
        };
        let spec = if let Some(item) = &batch_item {
            ExportSpec {
                output: output.clone(),
                crf: EXPORT_CRF,
                preset: "veryfast".into(),
                codec: item.codec,
                ten_bit: item.deep,
                rate_mode: concat_media::RateMode::Average,
                bitrate_kbps: item.bitrate_kbps,
                color_range: ColorRange::Limited,
                hdr: item.hdr,
            }
        } else {
            ExportSpec {
                output: output.clone(),
                // Unused at an average bitrate; the quality the encoder falls
                // back on were it ever not given one.
                crf: EXPORT_CRF,
                preset: "veryfast".into(),
                codec: self.codec(studio),
                ten_bit: self.deep(studio),
                rate_mode: concat_media::RateMode::Average,
                bitrate_kbps: self.target_kbps(studio),
                // Video range, what every player and every platform expects.
                color_range: ColorRange::Limited,
                hdr: self.hdr(studio),
            }
        };
        let project_dir = std::path::PathBuf::from(project_dir);
        let (width, height) = match &batch_item {
            Some(item) => (item.width, item.height),
            None => self.size(studio),
        };
        let (num, den) = match &batch_item {
            Some(item) => item.rate,
            None => self.rate(studio),
        };
        let titles = std::sync::Arc::clone(&studio.host.titles);
        let monitor = studio.host.monitor.clone();

        studio.pause();
        self.phase = ExportPhase::Running;
        self.message.clear();
        if let Some(item) = &batch_item {
            self.stage = format!(
                "批量 {}/{} · {} · {}",
                self.batch_index + 1,
                self.batch_total,
                item.label,
                t("export.preparing")
            );
        } else {
            self.progress = 0.0;
            self.stage = t("export.preparing");
            self.written.clear();
            self.started_at = Some(std::time::Instant::now());
        }

        spawn_export(
            move || {
                let job = job;
                let cancel = job.cancel_flag();
                let stopped = || cancel.load(std::sync::atomic::Ordering::Relaxed);
                let mut report = |progress: export::Progress| {
                    let fraction = if progress.total > 0 {
                        progress.frame as f32 / progress.total as f32
                    } else {
                        0.0
                    };
                    let stage = match progress.stage {
                        "rendering" => t("export.renderingVideo"),
                        concat_export::RENDERING_IN_SOFTWARE => t("export.renderingInSoftware"),
                        "mixing audio" => t("export.mixingAudio"),
                        "muxing" => t("export.finalisingFile"),
                        other => other.to_owned(),
                    };
                    on_ui(move |studio, _, _| {
                        studio.handle(Msg::Export(ExportMsg::Progress { fraction, stage }));
                    });
                };
                // In a process of its own, on a device of its own, where
                // the machine can start one: a driver, decoder or encoder
                // that crashes there costs the export, and never the
                // editor (#868, #824); a crash in the driver costs one
                // try, drawn again on the CPU (#762). The
                // titles are painted there too. Where no helper starts - a
                // sandbox that forbids it - or when CONCAT_EXPORT_IN_PROCESS
                // is set, the export runs here.
                if std::env::var_os("CONCAT_EXPORT_IN_PROCESS").is_none()
                    && let Ok(program) = std::env::current_exe()
                {
                    let apart = concat_host::export_apart::Order::new(
                        &project,
                        project_dir.clone(),
                        &spec,
                        width,
                        height,
                        num,
                        den,
                    );
                    // The monitor's idle decoders let go first, as below:
                    // the chip has few decoder sessions, and the helper's
                    // own decoders need them.
                    concat_host::scheduler()
                        .pool()
                        .close_idle(std::time::Duration::ZERO);
                    if let Some(result) =
                        concat_host::export_apart::run(&program, &apart, cancel, &mut report)
                    {
                        return result;
                    }
                }
                // At the export's own frame, not the project's: a 4K export
                // of an HD edit was its captions painted at HD and scaled
                // up, soft. The API's export paints them so too.
                let Some(titles) = titles.clips_unless(&project, width, height, cancel) else {
                    return Err(Halt::Cancelled);
                };
                let titles = titles.into_iter().map(|title| title.clip).collect();
                let mut request = export::request_for(&project, &project_dir, &spec, titles);
                request.width = width;
                request.height = height;
                request.rate_num = num;
                request.rate_den = den;
                // The monitor's readers that sit idle are closed now rather
                // than ten seconds on by the sweep: on a phone up to three of
                // them hold MediaCodec decoder sessions, which the chip has
                // few of and its encoder and the export's own decoders need.
                // A reader comes back on the next frame the monitor asks of
                // it; the cached frames stay.
                let closed = concat_host::scheduler()
                    .pool()
                    .close_idle(std::time::Duration::ZERO);
                if closed > 0 {
                    log::debug!("export: closed {closed} idle preview decoder(s) before starting");
                }
                if stopped() {
                    return Err(Halt::Cancelled);
                }
                // The export draws on the window's device - a sibling of the
                // monitor's compositor - not on a second device opened
                // through the drivers for the export alone, which on Windows
                // laptops with NVIDIA chips took the whole app down at the
                // first frame with nothing in the log (issue #202). Not on
                // Vulkan, whose queue the window submits to from its own
                // thread (#324); see `Monitor::off_thread`. None there or
                // without a GPU, and the render then opens what it can.
                let compositor = monitor.off_thread();
                export::run_on(&request, compositor, cancel, &mut report)
            },
            |studio, _, _, result| studio.handle(Msg::Export(ExportMsg::Finished(result))),
        );
    }

    /// Writes an SRT or TXT export straight away. These are a few kilobytes
    /// of UTF-8 text, so no worker is needed; the sheet still reports Done or
    /// Failed through the same fields as a rendered export.
    fn finish_text_export(&mut self, studio: &mut Studio, output: &str) {
        let result = match self.text_cues(studio) {
            Err(error) => Err(error),
            Ok(cues) if cues.is_empty() => Err("时间线里没有可导出的文字或字幕".to_owned()),
            Ok(cues) => {
                let text = match self.kind {
                    ExportKind::Srt => crate::srt::write(&cues),
                    ExportKind::Txt => txt_text(&cues),
                    _ => String::new(),
                };
                if text.trim().is_empty() {
                    Err("字幕内容为空，没有可导出的文字".to_owned())
                } else {
                    write_export_text(output, &text)
                }
            }
        };
        self.progress = 0.0;
        self.stage = String::new();
        self.message.clear();
        self.written.clear();
        self.started_at = Some(std::time::Instant::now());
        match result {
            Ok(written) => {
                self.phase = ExportPhase::Done;
                self.progress = 1.0;
                self.written_bytes = std::fs::metadata(&written).map_or(0, |meta| meta.len());
                self.written = written;
                studio.notify(&t("export.exportFinished"), false);
            }
            Err(error) => {
                self.phase = ExportPhase::Failed;
                self.message = error.clone();
                studio.notify(&tf("export.exportFailed", &[&error]), true);
            }
        }
    }

    /// Renders the sound only on a worker: the same flattened edit, mix and
    /// AAC encoder as a video's soundtrack, stopping after the audio stream
    /// is written to M4A.
    fn spawn_audio(&mut self, studio: &mut Studio, job: concat_host::jobs::Job, spec: ExportSpec) {
        let Some(project_dir) = studio
            .session
            .as_ref()
            .map(|session| std::path::PathBuf::from(session.path()))
        else {
            return;
        };
        let project = match self.project_for_export(studio) {
            Ok(project) => project,
            Err(error) => {
                self.phase = ExportPhase::Failed;
                self.message = error;
                return;
            }
        };
        studio.pause();
        self.phase = ExportPhase::Running;
        self.progress = 0.0;
        self.stage = t("export.preparing");
        self.message.clear();
        self.written.clear();
        self.started_at = Some(std::time::Instant::now());
        spawn_export(
            move || {
                let job = job;
                let cancel = job.cancel_flag();
                let mut report = |progress: export::Progress| {
                    let fraction = if progress.total > 0 {
                        progress.frame as f32 / progress.total as f32
                    } else {
                        0.0
                    };
                    let stage = match progress.stage {
                        "mixing audio" => t("export.mixingAudio"),
                        "muxing" => t("export.finalisingFile"),
                        other => other.to_owned(),
                    };
                    on_ui(move |studio, _, _| {
                        studio.handle(Msg::Export(ExportMsg::Progress { fraction, stage }));
                    });
                };
                let request = export::request_for(&project, &project_dir, &spec, Vec::new());
                export::run_audio(&request, cancel, &mut report)
            },
            |studio, _, _, result| {
                studio.handle(Msg::Export(ExportMsg::Finished(result)));
            },
        );
    }

    /// Renders a short, silent H.264 working copy at the GIF's size and rate,
    /// then turns it into the looping GIF on the same export worker.
    fn spawn_gif(
        &mut self,
        studio: &mut Studio,
        job: concat_host::jobs::Job,
        spec: ExportSpec,
        output: String,
        working: std::path::PathBuf,
        width: u32,
        height: u32,
    ) {
        let Some(project_dir) = studio
            .session
            .as_ref()
            .map(|session| std::path::PathBuf::from(session.path()))
        else {
            return;
        };
        let project = match self.project_for_export(studio) {
            Ok(project) => project,
            Err(error) => {
                self.phase = ExportPhase::Failed;
                self.message = error;
                return;
            }
        };
        let titles = std::sync::Arc::clone(&studio.host.titles);
        let monitor = studio.host.monitor.clone();
        studio.pause();
        self.phase = ExportPhase::Running;
        self.progress = 0.0;
        self.stage = t("export.preparing");
        self.message.clear();
        self.written.clear();
        self.started_at = Some(std::time::Instant::now());
        spawn_export(
            move || {
                let job = job;
                let cancel = job.cancel_flag();
                let stopped = || cancel.load(std::sync::atomic::Ordering::Relaxed);
                let mut report = |progress: export::Progress| {
                    let fraction = if progress.total > 0 {
                        progress.frame as f32 / progress.total as f32
                    } else {
                        0.0
                    };
                    let stage = match progress.stage {
                        "rendering" => t("export.renderingVideo"),
                        concat_export::RENDERING_IN_SOFTWARE => t("export.renderingInSoftware"),
                        "mixing audio" => t("export.mixingAudio"),
                        "muxing" => t("export.finalisingFile"),
                        other => other.to_owned(),
                    };
                    on_ui(move |studio, _, _| {
                        studio.handle(Msg::Export(ExportMsg::Progress { fraction, stage }));
                    });
                };
                let rendered = (|| -> Result<String, Halt> {
                    if stopped() {
                        return Err(Halt::Cancelled);
                    }
                    if std::env::var_os("CONCAT_EXPORT_IN_PROCESS").is_none()
                        && let Ok(program) = std::env::current_exe()
                    {
                        let apart = concat_host::export_apart::Order::new(
                            &project,
                            project_dir.clone(),
                            &spec,
                            width,
                            height,
                            GIF_RATE.0,
                            GIF_RATE.1,
                        );
                        concat_host::scheduler()
                            .pool()
                            .close_idle(std::time::Duration::ZERO);
                        if let Some(result) =
                            concat_host::export_apart::run(&program, &apart, cancel, &mut report)
                        {
                            return result;
                        }
                    }
                    let Some(titles) = titles.clips_unless(&project, width, height, cancel) else {
                        return Err(Halt::Cancelled);
                    };
                    let titles = titles.into_iter().map(|title| title.clip).collect();
                    let mut request = export::request_for(&project, &project_dir, &spec, titles);
                    request.width = width;
                    request.height = height;
                    request.rate_num = GIF_RATE.0;
                    request.rate_den = GIF_RATE.1;
                    let closed = concat_host::scheduler()
                        .pool()
                        .close_idle(std::time::Duration::ZERO);
                    if closed > 0 {
                        log::debug!(
                            "export: closed {closed} idle preview decoder(s) before starting"
                        );
                    }
                    if stopped() {
                        return Err(Halt::Cancelled);
                    }
                    let compositor = monitor.off_thread();
                    export::run_on(&request, compositor, cancel, &mut report)
                })();
                match rendered {
                    Ok(working_path) => {
                        if stopped() {
                            let _ = std::fs::remove_file(&working_path);
                            return Err(Halt::Cancelled);
                        }
                        on_ui(|studio, _, _| {
                            studio.handle(Msg::Export(ExportMsg::Progress {
                                fraction: 0.94,
                                stage: "正在生成 GIF 动图".into(),
                            }));
                        });
                        let converted = super::gif::convert(
                            std::path::Path::new(&working_path),
                            std::path::Path::new(&output),
                        )
                        .map(|()| output.clone())
                        .map_err(Halt::Failed);
                        let _ = std::fs::remove_file(&working_path);
                        converted
                    }
                    Err(error) => {
                        let _ = std::fs::remove_file(&working);
                        Err(error)
                    }
                }
            },
            |studio, _, _, result| {
                studio.handle(Msg::Export(ExportMsg::Finished(result)));
            },
        );
    }

    /// The sheet as Slint shows it.
    pub fn data(&self, studio: &Studio) -> ExportData {
        let kind = self.kind;
        let (width, height) = if kind == ExportKind::Gif {
            self.gif_size(studio)
        } else {
            self.size(studio)
        };
        let (num, den) = if kind == ExportKind::Gif {
            GIF_RATE
        } else {
            self.rate(studio)
        };
        let rate = num as f32 / den as f32;
        let placed = doc_view::items(studio.doc());
        let clips = placed.len();
        let titles = placed
            .iter()
            .filter(|(_, item)| doc_view::title(item).is_some())
            .count();
        let frame = showing_frame(studio);
        let timeline_name = doc_view::sequence(studio.doc())
            .map(|sequence| sequence.name.clone())
            .unwrap_or_default();
        let container = match kind {
            ExportKind::Video => self.codec(studio).container(),
            other => other.extension(),
        };
        let cue_count = if matches!(kind, ExportKind::Srt | ExportKind::Txt) {
            self.text_cues(studio).map_or(0, |cues| cues.len())
        } else {
            0
        };
        let export_secs = self.export_duration(studio);
        let batch_count = if self.batch && self.batch_total > 0 {
            self.batch_total
        } else {
            Self::non_empty_timelines(studio).len()
        };
        let batch_note = if !self.batch {
            String::new()
        } else if self.is_batch_running() {
            format!(
                "队列中：第 {}/{} 条 · 已成功 {} 条 · 失败 {} 条",
                self.batch_index + 1,
                self.batch_total,
                self.batch_done,
                self.batch_failed
            )
        } else {
            format!(
                "将按顶部时间线标签顺序逐条导出 {batch_count} 条非空时间线；文件名取自时间线名称，同名或已存在自动加序号，不覆盖旧文件。"
            )
        };
        let format_line: String = match kind {
            ExportKind::Video => format!("{width} × {height} · {rate:.2} fps"),
            ExportKind::Audio => "纯音频 · M4A".into(),
            ExportKind::Srt => "SubRip 字幕 · SRT".into(),
            ExportKind::Txt => "纯文本 · TXT".into(),
            ExportKind::Gif => format!("GIF 动图 · {width} × {height}"),
        };
        let encoding_line: String = match kind {
            ExportKind::Video => {
                // "HEVC 10-bit · hardware": the standard, the depth when it
                // is the deeper one, and whether the platform's own encoder
                // will be doing it.
                let codec = self.codec(studio);
                let mut words = vec![codec.label().to_owned()];
                if self.deep(studio) {
                    words.push("10-bit".to_owned());
                }
                if self.hdr(studio) {
                    words.push(
                        match frame.color {
                            ColorSpace::Pq => "PQ",
                            _ => "HLG",
                        }
                        .to_owned(),
                    );
                }
                if codec
                    .hardware_encoded_known(true, self.deep(studio))
                    .unwrap_or(false)
                {
                    words.push(format!("· {}", t("export.hardware")));
                }
                words.join(" ")
            }
            ExportKind::Audio => "AAC 192 kbps".into(),
            ExportKind::Srt | ExportKind::Txt => "UTF-8".into(),
            ExportKind::Gif => "12 fps · 无限循环".into(),
        };
        let kind_hint: String = match kind {
            ExportKind::Video => String::new(),
            ExportKind::Audio => {
                "仅导出时间线混音后的声音（M4A / AAC，48 kHz 立体声，192 kbps），不写入画面和文字。"
                    .into()
            }
            ExportKind::Srt => {
                if cue_count == 0 {
                    "时间线里没有可导出的文字或字幕。优先导出选中的文字轨，否则导出文字最多的字幕轨，UTF-8 编码。".into()
                } else {
                    format!(
                        "将导出 {cue_count} 条字幕（优先选中的文字轨，否则文字最多的字幕轨），UTF-8 编码，时间为 时:分:秒,毫秒。"
                    )
                }
            }
            ExportKind::Txt => {
                if cue_count == 0 {
                    "时间线里没有可导出的文字或字幕。导出规则与 SRT 相同，UTF-8 编码。".into()
                } else {
                    format!("将导出 {cue_count} 条台词为纯文本，每条一行，UTF-8 编码。")
                }
            }
            ExportKind::Gif => format!(
                "{width} × {height} · 12 fps · 无限循环。GIF 不支持半透明，透明或半透明区域会垫黑底导出。"
            ),
        };
        ExportData {
            open: self.open,
            open_session: self.opens as i32,
            export_kind: kind.index(),
            kind_hint: kind_hint.into(),
            show_estimate: matches!(kind, ExportKind::Video | ExportKind::Audio),
            done_line: if self.phase == ExportPhase::Done {
                if self.batch {
                    let seconds = self
                        .started_at
                        .map(|started| started.elapsed().as_secs())
                        .unwrap_or(0);
                    let failure = if self.batch_failed > 0 {
                        format!("，失败 {} 条", self.batch_failed)
                    } else {
                        String::new()
                    };
                    format!(
                        "批量导出完成：{}/{} 条成功{failure}，共 {}，用时 {}",
                        self.batch_done,
                        self.batch_total,
                        bytes(self.written_bytes as f32),
                        crate::format::running_time(seconds as f64)
                    )
                } else {
                    match kind {
                        ExportKind::Video => String::new(),
                        ExportKind::Audio | ExportKind::Gif => format!(
                            "导出完成：{}，平均 {:.1} Mbps",
                            bytes(self.written_bytes as f32),
                            self.written_bytes as f32 * 8.0 / export_secs.max(0.001) / 1_000_000.0
                        ),
                        ExportKind::Srt | ExportKind::Txt => {
                            format!("导出完成：{}", bytes(self.written_bytes as f32))
                        }
                    }
                }
            } else {
                String::new()
            }
            .into(),
            name: self.name.as_str().into(),
            timeline: timeline_name.into(),
            // The name as it will be written: trimmed, as `begin` trims it.
            path: if self.batch {
                format!(
                    "{}/ · {batch_count} 条时间线各导出一个文件",
                    self.folder.trim_end_matches('/')
                )
            } else {
                format!(
                    "{}/{}.{container}",
                    self.folder.trim_end_matches('/'),
                    self.name.trim()
                )
            }
            .into(),
            batch: self.batch,
            batch_count: batch_count as i32,
            batch_note: batch_note.into(),
            format: format_line.into(),
            duration: {
                let whole = export_secs.max(0.0) as i32;
                format!("{}:{:02}", whole / 60, whole % 60).into()
            },
            // The whole timeline's own length, never the range output's
            // length, so the "whole timeline" choice keeps saying how long
            // choosing it would export.
            timeline_duration: {
                let whole = studio.duration().max(0.0) as i32;
                format!("{}:{:02}", whole / 60, whole % 60).into()
            },
            contents: match kind {
                ExportKind::Srt | ExportKind::Txt => format!("{cue_count} 条文字").into(),
                _ if titles > 0 => tf("export.contentsClipsTitles", &[&clips, &titles]).into(),
                _ => tf("export.contentsClips", &[&clips]).into(),
            },
            resolution: self.resolution as i32,
            resolutions: {
                let sizes: Vec<SharedString> = Self::ladder(studio)
                    .iter()
                    .map(|rung| {
                        let (width, height) = Self::frame_for(studio, *rung);
                        format!("{width} × {height}").into()
                    })
                    .collect();
                ModelRc::new(VecModel::from(sizes))
            },
            rate: self.rate as i32,
            rates: {
                let names: Vec<SharedString> = Self::rates(studio)
                    .into_iter()
                    .map(|rate| Self::rate_name(rate).into())
                    .collect();
                ModelRc::new(VecModel::from(names))
            },
            rate_details: {
                let mut details: Vec<SharedString> =
                    vec![SharedString::new(); Self::rates(studio).len()];
                details[0] = t("export.timelineSize").into();
                ModelRc::new(VecModel::from(details))
            },
            codec: concat_media::VideoCodec::ALL
                .iter()
                .position(|codec| *codec == self.codec(studio))
                .unwrap_or(0) as i32,
            h264_encodable: writable(concat_media::VideoCodec::H264),
            hevc_encodable: writable(concat_media::VideoCodec::Hevc),
            av1_encodable: writable(concat_media::VideoCodec::Av1),
            prores_encodable: writable(concat_media::VideoCodec::ProRes4444),
            vp9_alpha_encodable: writable(concat_media::VideoCodec::Vp9Alpha),
            see_through: frame.canvas.a < 255,
            keeps_alpha: self.codec(studio).keeps_alpha(),
            rate_controlled: self.codec(studio).rate_controlled(),
            ten_bit: self.ten_bit,
            range_available: !self.batch
                && (studio.valid_range_bounds().is_some() || self.range_only),
            range_only: self.range_effective(studio),
            range_label: if let Some((a, b)) = studio.valid_range_bounds() {
                format!("{a:.2}s – {b:.2}s").into()
            } else if self.range_only {
                t("export.rangeInvalidShort").into()
            } else {
                String::new().into()
            },
            hdr_timeline: is_hdr(&frame.color),
            hdr: self.hdr(studio),
            deep_available: concat_media::VideoCodec::ALL
                .iter()
                .any(|codec| codec.ten_bit_available()),
            hdr_label: match frame.color {
                ColorSpace::Pq => "HDR (PQ)",
                _ => "HDR (HLG)",
            }
            .into(),
            target: self.target_kbps(studio) as f32 / 1000.0,
            encoding: encoding_line.into(),
            size_chosen: match kind {
                ExportKind::Video => bytes(self.size_bytes(studio)),
                ExportKind::Audio => bytes(AUDIO_BPS * export_secs.max(1.0) / 8.0),
                _ => String::new(),
            }
            .into(),
            phase: self.phase,
            progress: self.progress,
            stage: self.stage.as_str().into(),
            eta: if self.phase == ExportPhase::Running && self.progress > 0.02 {
                self.started_at
                    .map(|started| {
                        let elapsed = started.elapsed().as_secs_f32();
                        eta(elapsed / self.progress * (1.0 - self.progress)).into()
                    })
                    .unwrap_or_default()
            } else {
                slint::SharedString::new()
            },
            message: self.message.as_str().into(),
            done_size: bytes(self.written_bytes as f32).into(),
            // The average the file came to, sound and all, over its
            // length: what was written, to set beside what was asked.
            done_mbps: if self.written_bytes > 0 {
                format!(
                    "{:.1}",
                    self.written_bytes as f32 * 8.0 / export_secs.max(0.001) / 1_000_000.0
                )
            } else {
                String::new()
            }
            .into(),
            empty: if self.batch {
                batch_count == 0
            } else {
                match kind {
                    ExportKind::Srt | ExportKind::Txt => cue_count == 0,
                    _ => clips == 0,
                }
            },
        }
    }
}

/// The bitrate recommended for a `size` frame at `fps`, in kbps, for a
/// codec that spends `factor` of H.264's bits on the same picture: the
/// upload rung for the frame, or the footage's own richness
/// (`footage_bpp`, see [`footage_bpp`]) where that is more, up to twice
/// the rung. Rounded to half a megabit.
fn recommended_kbps(
    (width, height): (u32, u32),
    fps: f32,
    factor: f32,
    footage_bpp: Option<f32>,
) -> u32 {
    let rung = match width.min(height) {
        0..=480 => 2_500.0,
        481..=720 => 5_000.0,
        721..=1080 => 8_000.0,
        1081..=1440 => 16_000.0,
        _ => 40_000.0,
    };
    let motion = if fps > 30.5 { 1.5 } else { 1.0 };
    let upload = rung * motion * factor;
    let footage = footage_bpp.map_or(0.0, |bpp| {
        bpp * width as f32 * height as f32 * fps.max(1.0) * factor / 1000.0
    });
    let kbps = footage.min(upload * 2.0).max(upload);
    ((kbps / 500.0).round() * 500.0).max(500.0) as u32
}

/// How many of H.264's bits a file in `codec` (as the probe names it)
/// spends on a picture H.264 would: none for the intermediate and
/// lossless codecs, whose rate says how they store a picture, not how
/// much of one was kept, and for any it does not know.
fn codec_factor(codec: &str) -> Option<f32> {
    let codec = codec.to_ascii_lowercase();
    if codec.contains("hevc") || codec.contains("265") {
        Some(0.6)
    } else if codec.contains("av1") {
        Some(0.5)
    } else if codec.contains("vp9") {
        Some(0.8)
    } else if codec.contains("h264") || codec.contains("avc") || codec.contains("vp8") {
        Some(1.0)
    } else if codec.contains("mpeg4") || codec.contains("mpeg2") {
        Some(1.6)
    } else {
        None
    }
}

/// The richest footage on the showing timeline, in H.264 bits per pixel
/// of a frame: each moving picture's file size over its length, less
/// its sound, over its pixels a second and its codec's factor. `None`
/// when no file on it can be read so.
fn footage_bpp(studio: &Studio) -> Option<f32> {
    let doc = studio.doc();
    let mut seen = std::collections::HashSet::new();
    doc_view::items(doc)
        .into_iter()
        .filter_map(|(_, item)| doc_view::media_id(item))
        .filter(|id| seen.insert(*id))
        .filter_map(|id| {
            let media = doc_view::media(doc, id)?;
            if media.kind != concat_doc::model::MediaKind::Video || media.placeholder {
                return None;
            }
            let factor = codec_factor(media.video_codec.as_deref()?)?;
            let size = media.size?;
            let fps = media.rate?.display_per_second() as f32;
            let seconds = media.length?.dur().display_seconds() as f32;
            let bytes = std::fs::metadata(&media.path).ok()?.len() as f32;
            let sound = if media.has_sound { AUDIO_BPS } else { 0.0 };
            let video = (bytes * 8.0 / seconds.max(0.1) - sound).max(0.0);
            let pixels = size.width.get() as f32 * size.height.get() as f32 * fps.max(1.0);
            Some(video / pixels / factor)
        })
        .filter(|bpp| bpp.is_finite() && *bpp > 0.0)
        .reduce(f32::max)
}

/// Whether `codec` can be written here, as far as is known without
/// opening an encoder on the window's thread, which on a phone is seconds
/// of a window that does not answer. Until the start-up probe has found
/// out (`concat_media::encode::probe_encoders`), H.264 - which every
/// platform writes, a phone through its own software encoder where its
/// chip turns the export away - and whatever needs no encoder opened to
/// know.
fn writable(codec: concat_media::VideoCodec) -> bool {
    codec
        .encodable_known()
        .unwrap_or(codec == concat_media::VideoCodec::H264)
}

/// The hidden H.264 working copy a GIF is built from: beside the GIF, so the
/// final move stays on one filesystem, and named so it never collides with a
/// file the person chose.
fn gif_working_path(output: &str) -> std::path::PathBuf {
    let path = std::path::Path::new(output);
    let stem = path
        .file_stem()
        .map_or_else(|| "concat".into(), |stem| stem.to_string_lossy());
    path.with_file_name(format!(
        ".{stem}.concat-gif-source-{}.mp4",
        std::process::id()
    ))
}

/// The cues an SRT or TXT export writes: the selected title's lane when one
/// is selected, otherwise the busiest title lane - the same choice the
/// Captions panel's own SRT export makes.
fn export_cues(studio: &Studio) -> Vec<crate::srt::Cue> {
    match crate::panes::captions::export_lane(studio) {
        Some(lane) => crate::srt::title_cues(studio.doc(), Some(lane.lane)),
        None => Vec::new(),
    }
}

/// Plain-text transcript of `cues`: one cue per line, blank lines dropped,
/// multi-line cues joined with a space. UTF-8 when written.
fn txt_text(cues: &[crate::srt::Cue]) -> String {
    let mut out = String::new();
    for cue in cues {
        let words: Vec<&str> = cue
            .text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect();
        if words.is_empty() {
            continue;
        }
        out.push_str(&words.join(" "));
        out.push('\n');
    }
    out
}

/// Writes `text` as UTF-8 bytes to `output`, creating its folder if needed.
fn write_export_text(output: &str, text: &str) -> Result<String, String> {
    let path = std::path::Path::new(output);
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|error| format!("无法创建导出文件夹：{error}"))?;
    }
    std::fs::write(path, text.as_bytes()).map_err(|error| format!("写入失败：{error}"))?;
    Ok(output.to_owned())
}

/// The typed name as the file's, or `None` for one that cannot be: empty
/// once trimmed, a dot or two, or holding a character no file system
/// here takes. The set is Windows' - a slash and a backslash, the colon,
/// the quote and the wildcards, the angle brackets and the bar - on every
/// platform, so a project's export is named the same wherever it is
/// opened; a control character is refused with them.
fn file_name(typed: &str) -> Option<String> {
    let name = typed.trim();
    if name.is_empty() || name.chars().all(|c| c == '.') {
        return None;
    }
    let refused = |c: char| c.is_control() || r#"/\:*?"<>|"#.contains(c);
    (!name.chars().any(refused)).then(|| name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bitrate recommended never throws away footage nobody asked to
    /// make smaller: a
    /// phone's 1080p at about 16 Mbps exports at 16, not YouTube's 8; a
    /// screen recording thinner than the rung gets the rung; and a
    /// camera's rich file is held to twice the rung, not copied.
    #[test]
    fn the_recommended_bitrate_follows_the_footage() {
        let hd = (1080, 1920);
        assert_eq!(recommended_kbps(hd, 30.0, 1.0, None), 8_000);
        // An iPhone's 1080p30 in H.264: about 16 Mbps, 0.26 bits a pixel.
        let phone = 16_000_000.0 / (1080.0 * 1920.0 * 30.0);
        assert_eq!(recommended_kbps(hd, 30.0, 1.0, Some(phone)), 16_000);
        // The same written as HEVC asks HEVC's share of it.
        assert_eq!(recommended_kbps(hd, 30.0, 0.6, Some(phone)), 9_500);
        // A screen recording at 2 Mbps: the rung.
        let screen = 2_000_000.0 / (1080.0 * 1920.0 * 30.0);
        assert_eq!(recommended_kbps(hd, 30.0, 1.0, Some(screen)), 8_000);
        // A camera's 100 Mbps: twice the rung, no more.
        let camera = 100_000_000.0 / (1080.0 * 1920.0 * 30.0);
        assert_eq!(recommended_kbps(hd, 30.0, 1.0, Some(camera)), 16_000);
        // 4K footage exported at 1080p is matched per pixel, not per file.
        let uhd = 44_000_000.0 / (3840.0 * 2160.0 * 30.0);
        assert_eq!(recommended_kbps(hd, 30.0, 1.0, Some(uhd)), 11_000);
    }

    #[test]
    fn codecs_are_weighed_by_what_they_keep() {
        assert_eq!(codec_factor("h264"), Some(1.0));
        assert_eq!(codec_factor("hevc"), Some(0.6));
        assert_eq!(codec_factor("prores"), None);
        assert_eq!(codec_factor("rawvideo"), None);
    }

    /// A name is a file's or the export does not start: trimmed, never
    /// empty, never a path, and none of the characters Windows refuses.
    #[test]
    fn the_file_name_is_a_file_name() {
        assert_eq!(file_name("  My cut "), Some("My cut".to_owned()));
        assert_eq!(file_name("cut.final"), Some("cut.final".to_owned()));
        assert_eq!(file_name("Ünïcödé 日本"), Some("Ünïcödé 日本".to_owned()));
        for bad in [
            "", "   ", ".", "..", "a/b", r"a\b", "c:d", "a?b", "<a>", "a|b", "a\"b", "a*", "a\tb",
        ] {
            assert_eq!(file_name(bad), None, "{bad:?}");
        }
    }

    /// The timeline's rate leads the list and is not offered twice; the
    /// NTSC fractions keep their camera names.
    #[test]
    fn the_timeline_rate_comes_first() {
        let rates = ExportPane::rates_around((25, 1));
        assert_eq!(rates[0], (25, 1));
        assert_eq!(rates.iter().filter(|rate| **rate == (25, 1)).count(), 1);
        assert_eq!(rates.len(), RATES.len());
        let rates = ExportPane::rates_around((50, 2));
        assert_eq!(rates.len(), RATES.len(), "25 written as 50/2 is still 25");
        let odd = ExportPane::rates_around((15, 1));
        assert_eq!((odd[0], odd.len()), ((15, 1), RATES.len() + 1));
        assert_eq!(ExportPane::rate_name((24000, 1001)), "23.976 fps");
        assert_eq!(ExportPane::rate_name((25, 1)), "25 fps");
        assert_eq!(ExportPane::rate_name((15, 1)), "15 fps");
        assert_eq!(ExportPane::rate_name((12500, 1000)), "12.5 fps");
    }

    #[test]
    fn export_kinds_map_to_their_menu_and_extensions() {
        for (index, kind) in ExportKind::ALL.into_iter().enumerate() {
            assert_eq!(kind.index(), index as i32);
            assert_eq!(ExportKind::from_index(index as i32), kind);
        }
        assert_eq!(ExportKind::from_index(99), ExportKind::Video);
        assert_eq!(ExportKind::from_index(-1), ExportKind::Video);
        assert_eq!(ExportKind::Audio.extension(), "m4a");
        assert_eq!(ExportKind::Srt.extension(), "srt");
        assert_eq!(ExportKind::Txt.extension(), "txt");
        assert_eq!(ExportKind::Gif.extension(), "gif");
    }

    #[test]
    fn text_exports_keep_chinese_whole_and_srt_keeps_its_timing() {
        let cue = |start: f64, end: f64, text: &str| crate::srt::Cue {
            start: crate::doc_view::tick(start),
            end: crate::doc_view::tick(end),
            text: text.to_owned(),
        };
        let cues = vec![
            cue(1.0, 2.5, "春天的第一场雨\n我们沿着运河走"),
            cue(2.6, 4.0, "春天的第一场雨"),
            cue(4.1, 5.0, "   "),
        ];
        let txt = txt_text(&cues);
        assert_eq!(txt, "春天的第一场雨 我们沿着运河走\n春天的第一场雨\n");
        assert_eq!(
            String::from_utf8(txt.into_bytes())
                .unwrap()
                .matches('春')
                .count(),
            2
        );
        let srt = crate::srt::write(&cues[..2]);
        assert!(srt.contains("00:00:01,000 --> 00:00:02,500"));
        assert!(srt.contains("春天的第一场雨"));
        assert_eq!(crate::srt::parse(&srt), cues[..2].to_vec());
    }

    #[test]
    fn gif_working_copy_sits_beside_its_gif_and_is_hidden() {
        let output = "/tmp/export/运河故事.gif";
        let working = gif_working_path(output);
        assert_eq!(working.parent(), std::path::Path::new(output).parent());
        let name = working.file_name().unwrap().to_string_lossy();
        assert!(name.starts_with(".运河故事.concat-gif-source-"));
        assert!(name.ends_with(".mp4"));
        assert_ne!(working, std::path::Path::new(output));
    }

    #[test]
    fn text_export_writes_utf8_without_touching_other_files() {
        let dir = std::env::temp_dir().join(format!(
            "concat-export-text-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let out = dir.join("子目录").join("台词.txt");
        let written = write_export_text(out.to_str().unwrap(), "春天的第一场雨\n").unwrap();
        assert_eq!(std::path::Path::new(&written), out);
        let raw = std::fs::read(&out).unwrap();
        assert_eq!(String::from_utf8(raw).unwrap(), "春天的第一场雨\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn batch_names_are_safe_unique_and_keep_chinese() {
        assert_eq!(safe_batch_stem("切片1·开头"), "切片1·开头");
        assert_eq!(safe_batch_stem("a/b:c?d"), "a_b_c_d");
        assert_eq!(safe_batch_stem(" ... "), "时间线");

        let dir = std::env::temp_dir().join(format!(
            "concat-batch-stem-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let folder = dir.to_str().unwrap();
        // An existing export with the same name is never overwritten.
        std::fs::write(dir.join("切片1.mp4"), b"old").unwrap();
        let mut taken = HashSet::new();
        let (_, first) = unique_batch_stem("切片1", folder, "mp4", &mut taken);
        assert!(first.ends_with("切片1-2.mp4"));
        // Two timelines with the same name get distinct files.
        let (_, second) = unique_batch_stem("切片1", folder, "mp4", &mut taken);
        assert!(second.ends_with("切片1-3.mp4"));
        let (_, other) = unique_batch_stem("切片2", folder, "mp4", &mut taken);
        assert!(other.ends_with("切片2.mp4"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn trimming_to_a_range_keeps_only_that_stretch_and_does_not_touch_the_source() {
        use crate::doc_view::bench::Bench;
        use concat_doc::model::MediaKind;

        let mut bench = Bench::new();
        let media = bench.add_media("a.mov", MediaKind::Video, 60.0);
        let lane = bench.main_lane();
        bench.add_clip(media, lane, 0.0);
        let source = bench.document.clone();
        let mut project = source.clone();
        trim_document_range(&mut project, 10.0, 30.0).expect("valid range trims");
        let kept = doc_view::items(&project);
        assert_eq!(kept.len(), 1);
        assert!((doc_view::len_s(kept[0].1) - 20.0).abs() < 1e-3);
        assert!((doc_view::start_s(kept[0].1)).abs() < 1e-3);
        let original = doc_view::items(&source);
        assert_eq!(original.len(), 1);
        assert!((doc_view::len_s(original[0].1) - 60.0).abs() < 1e-3);
        assert!(trim_document_range(&mut project, 30.0, 10.0).is_err());
    }

    fn apply_export_test(doc: &Document<Model>, command: Command) -> Document<Model> {
        let outcome = concat_doc::commands::run(doc, &command, concat_doc::Origin(0))
            .expect("test command is accepted");
        outcome
            .commit
            .expect("test command changes the document")
            .into_document()
    }

    /// A and B differ in footage, audio, duration and frame size; A is
    /// left showing.
    fn two_timeline_export_fixture() -> (Document<Model>, SequenceId, SequenceId) {
        use crate::doc_view::bench::Bench;
        use concat_doc::model::MediaKind;

        let mut bench = Bench::new();
        let a = doc_view::showing(bench.doc()).expect("timeline A");
        bench.apply(&Command::RenameTimeline {
            sequence: a,
            name: "A".into(),
        });
        let a_video = bench.add_media("A-picture.mov", MediaKind::Video, 60.0);
        bench.add_clip(a_video, bench.main_lane(), 0.0);
        let a_audio = bench.add_media("A-sound.wav", MediaKind::Audio, 60.0);
        bench.add_clip(a_audio, bench.lane(1), 0.0);
        bench.apply(&Command::SetTimelineVideo {
            sequence: a,
            frame: Frame::hd(),
        });

        bench.apply(&Command::AddTimeline);
        let b = doc_view::showing(bench.doc()).expect("timeline B");
        assert_ne!(a, b);
        bench.apply(&Command::RenameTimeline {
            sequence: b,
            name: "B".into(),
        });
        let b_video = bench.add_media("B-picture.mov", MediaKind::Video, 45.0);
        bench.add_clip(b_video, bench.main_lane(), 0.0);
        let b_audio = bench.add_media("B-sound.wav", MediaKind::Audio, 45.0);
        bench.add_clip(b_audio, bench.lane(1), 0.0);
        let mut b_frame = Frame::hd();
        b_frame.width = std::num::NonZeroU32::new(1280).expect("non-zero width");
        b_frame.height = std::num::NonZeroU32::new(720).expect("non-zero height");
        bench.apply(&Command::SetTimelineVideo {
            sequence: b,
            frame: b_frame,
        });
        bench.apply(&Command::SelectTimeline { sequence: a });
        (bench.document, a, b)
    }

    fn clip_lengths(doc: &Document<Model>, sequence: SequenceId) -> Vec<f64> {
        doc_view::items_of(doc, sequence)
            .iter()
            .map(|(_, item)| doc_view::len_s(item))
            .collect()
    }

    #[test]
    fn r2i_range_snapshots_keep_source_offsets_on_both_timelines() {
        let (base, a, b) = two_timeline_export_fixture();
        let before = concat_doc::file::write(&base);
        for (sequence, other, label, start, end) in [
            (a, b, "A", 10.0_f32, 30.0_f32),
            (b, a, "B", 5.0_f32, 15.0_f32),
        ] {
            let mut scratch = snapshot_timeline(&base, sequence, label).expect("snapshot");
            let untouched = clip_lengths(&scratch, other);
            trim_document_range(&mut scratch, start, end).expect("trim");
            let items = doc_view::items(&scratch);
            assert_eq!(items.len(), 2);
            for (_, item) in items {
                let source = doc_view::media_of(&scratch, item).expect("source");
                assert!(
                    source.name.starts_with(label),
                    "wrong source {}",
                    source.path
                );
                assert_eq!(doc_view::sequence_of(&scratch, item), Some(sequence));
                assert!(doc_view::start_s(item).abs() < 1e-6);
                assert!((doc_view::len_s(item) - f64::from(end - start)).abs() < 1e-6);
                assert!((doc_view::in_point_s(item) - f64::from(start)).abs() < 1e-6);
            }
            assert_eq!(clip_lengths(&scratch, other), untouched);
            assert_eq!(concat_doc::file::write(&base), before);
        }
    }

    #[test]
    fn a_queued_snapshot_keeps_its_timeline_after_later_edits_and_deletion() {
        let (base, a, b) = two_timeline_export_fixture();
        assert_eq!(doc_view::showing(&base), Some(a));
        assert_eq!(doc_view::items_of(&base, b).len(), 2);
        assert!(
            clip_lengths(&base, b)
                .iter()
                .all(|length| (length - 45.0).abs() < 1e-3)
        );

        // Queued while A is showing: the snapshot must be a real B view,
        // not the live A document carrying B's name.
        let snapshot_b = snapshot_timeline(&base, b, "B").expect("B snapshot");
        assert_eq!(doc_view::showing(&snapshot_b), Some(b));
        assert_eq!(doc_view::items_of(&snapshot_b, b).len(), 2);
        assert!(
            clip_lengths(&snapshot_b, b)
                .iter()
                .all(|length| (length - 45.0).abs() < 1e-3)
        );
        assert_eq!(doc_view::items_of(&snapshot_b, a).len(), 2);
        assert_eq!(snapshot_b.sequences.get(b).expect("B entry").name, "B");

        // Clear B's clips in the live project after queueing.
        let b_items: Vec<_> = doc_view::items_of(&base, b)
            .iter()
            .map(|(id, _)| *id)
            .collect();
        let cleared_b = apply_export_test(
            &base,
            Command::RemoveClips {
                items: b_items.clone(),
                ripple: false,
            },
        );
        assert!(doc_view::items_of(&cleared_b, b).is_empty());
        assert_eq!(doc_view::showing(&snapshot_b), Some(b));
        assert_eq!(doc_view::items_of(&snapshot_b, b).len(), 2);
        assert!(
            clip_lengths(&snapshot_b, b)
                .iter()
                .all(|length| (length - 45.0).abs() < 1e-3)
        );

        // Delete B entirely from a live project copy.
        let deleted_b = apply_export_test(&base, Command::RemoveTimeline { sequence: b });
        assert!(!deleted_b.sequences.contains(b));
        assert_eq!(doc_view::showing(&deleted_b), Some(a));
        assert_eq!(doc_view::showing(&snapshot_b), Some(b));
        assert_eq!(doc_view::items_of(&snapshot_b, b).len(), 2);
        assert!(
            clip_lengths(&snapshot_b, b)
                .iter()
                .all(|length| (length - 45.0).abs() < 1e-3)
        );

        // Switch the live project back to A and shorten B to 20 seconds.
        let on_b = apply_export_test(&base, Command::SelectTimeline { sequence: b });
        let shortened_b = apply_export_test(
            &on_b,
            Command::RemoveRange {
                items: b_items,
                from: doc_view::tick(20.0),
                to: doc_view::tick(45.0),
                ripple: false,
            },
        );
        assert!(
            clip_lengths(&shortened_b, b)
                .iter()
                .all(|length| (length - 20.0).abs() < 1e-3),
            "live B was shortened: {:?}",
            clip_lengths(&shortened_b, b)
        );
        let switched_a = apply_export_test(&shortened_b, Command::SelectTimeline { sequence: a });
        assert_eq!(doc_view::showing(&switched_a), Some(a));
        assert_eq!(doc_view::showing(&snapshot_b), Some(b));
        assert_eq!(doc_view::items_of(&snapshot_b, b).len(), 2);
        assert!(
            clip_lengths(&snapshot_b, b)
                .iter()
                .all(|length| (length - 45.0).abs() < 1e-3)
        );
    }

    #[test]
    fn a_batch_snapshot_rejects_missing_refused_and_wrong_timeline_results() {
        let (base, a, b) = two_timeline_export_fixture();

        // Already showing A: allowed without a commit (SelectTimeline is a view command).
        let current = snapshot_timeline(&base, a, "A").expect("already showing A");
        assert_eq!(doc_view::showing(&current), Some(a));

        // A real switch to B must produce a B-showing snapshot.
        let other = snapshot_timeline(&base, b, "B").expect("switch to B");
        assert_eq!(doc_view::showing(&other), Some(b));

        // A missing target is refused with the target name and reason.
        let missing: SequenceId = "tl99999".parse().expect("a well-formed id");
        assert!(!base.sequences.contains(missing));
        let error = snapshot_timeline(&base, missing, "Missing").expect_err("missing timeline");
        assert_eq!(error.timeline, "Missing");
        assert!(error.reason.contains("no longer exists"), "{error:?}");

        // The command itself refuses the switch.
        let refused = snapshot_timeline_with(&base, b, "B", |_, _| Err("locked by test".into()))
            .expect_err("refused switch");
        assert_eq!(refused.timeline, "B");
        assert!(refused.reason.contains("locked by test"), "{refused:?}");

        // SelectTimeline returns Ok but no commit while A is showing.
        let no_op =
            snapshot_timeline_with(&base, b, "B", |_, _| Ok(None)).expect_err("silent no-op");
        assert_eq!(no_op.timeline, "B");
        assert!(no_op.reason.contains("no change"), "{no_op:?}");

        // A command returns a document that still shows A: must be rejected.
        let wrong = snapshot_timeline_with(&base, b, "B", |doc, _| Ok(Some(doc.clone())))
            .expect_err("wrong showing timeline");
        assert_eq!(wrong.timeline, "B");
        assert!(
            wrong.reason.contains("still shows another timeline"),
            "{wrong:?}"
        );
    }

    #[test]
    fn r2j_batch_target_taken_after_queueing_is_renamed_not_overwritten() {
        let (base, a, b) = two_timeline_export_fixture();
        let dir = std::env::temp_dir().join(format!(
            "concat-batch-retarget-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let folder = dir.to_string_lossy().into_owned();
        let item = |sequence, output: String| BatchItem {
            sequence,
            document: base.clone(),
            label: "A".into(),
            project_dir: folder.clone(),
            folder: folder.clone(),
            output,
            width: 640,
            height: 360,
            rate: (30, 1),
            hdr: false,
            deep: false,
            codec: concat_media::VideoCodec::H264,
            bitrate_kbps: 8_000,
        };
        let existing = dir.join("A.mp4");
        std::fs::write(&existing, b"keep-existing").unwrap();
        let reserved_second = dir.join("A-2.mp4");
        let mut queue = vec![
            item(a, existing.to_string_lossy().into_owned()),
            item(b, reserved_second.to_string_lossy().into_owned()),
        ];
        assert!(
            retarget_occupied_batch_item(&mut queue, 0),
            "a file that appeared after queueing must trigger a fresh name"
        );
        assert!(
            queue[0].output.ends_with("A-3.mp4"),
            "must keep the other queued A-2 reserved: {}",
            queue[0].output
        );
        assert_eq!(
            std::fs::read(&existing).unwrap(),
            b"keep-existing",
            "the post-queue file is untouched"
        );
        assert_eq!(queue[1].output, reserved_second.to_string_lossy());
        assert!(
            !retarget_occupied_batch_item(&mut queue, 1),
            "a free queued target keeps its submitted name"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
