// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors
//! In and out points on the timeline: mark a range, select what crosses it,
//! remove it, keep only it, or hand it to the export.

use concat_doc::commands::Command;
use concat_doc::model::MediaKind;
use concat_doc::{Tick, TickDur};

use super::*;

/// The marks ordered as the timeline shows them: reversed in/out marks are
/// sorted, and a single mark or an empty stretch yields no range.
pub(super) fn ordered_range(range_in: Option<f32>, range_out: Option<f32>) -> Option<(f32, f32)> {
    let (a, b) = (range_in?, range_out?);
    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
    (hi - lo > 1e-4).then_some((lo.max(0.0), hi.max(0.0)))
}

/// The ordered range when it is a real stretch of a timeline of `duration`
/// seconds at `frame_rate` fps. Out-of-range marks are rejected rather than
/// clamped into a different range.
pub(super) fn usable_range(
    range_in: Option<f32>,
    range_out: Option<f32>,
    duration: f32,
    frame_rate: f32,
) -> Option<(f32, f32)> {
    let (a, b) = ordered_range(range_in, range_out)?;
    if !a.is_finite() || !b.is_finite() || a < -1e-4 {
        return None;
    }
    let duration = duration.max(0.0);
    let slack = 1.0 / frame_rate.max(1.0) + 1e-3;
    (b - a > 1e-4 && b <= duration + slack).then_some((a, b))
}

impl Studio {
    /// Where the timeline's in/out marks stand, normalised so the in point
    /// is never after the out point. Both marks are needed for a range.
    pub fn range_bounds(&self) -> Option<(f32, f32)> {
        ordered_range(self.range_in, self.range_out)
    }

    /// The marked range when it is an actual, usable stretch of this
    /// timeline: two finite marks, not reversed by accident (reversed marks
    /// are ordered like the display), neither a single point, and both
    /// inside the timeline's length. A range left dangling after a trim is
    /// not silently used as a different range.
    pub fn valid_range_bounds(&self) -> Option<(f32, f32)> {
        usable_range(
            self.range_in,
            self.range_out,
            self.duration(),
            self.frame_rate(),
        )
    }

    /// Why the marked range is not usable, in the user's language.
    fn range_problem(&self) -> String {
        if self.range_bounds().is_some() {
            t("studio.rangeInvalid")
        } else {
            t("studio.rangeNeedsBoth")
        }
    }

    /// The marks as the timeline shows them: -1 means unset.
    pub fn range_marks(&self) -> (f32, f32) {
        (
            self.range_in.map_or(-1.0, |at| at.max(0.0)),
            self.range_out.map_or(-1.0, |at| at.max(0.0)),
        )
    }

    /// A short readout of the range for the timeline strip.
    pub fn range_label(&self) -> String {
        if let Some((a, b)) = self.range_bounds() {
            format!("{a:.2}s – {b:.2}s · {:.2}s", b - a)
        } else {
            let (a, b) = self.range_marks();
            match (a >= 0.0, b >= 0.0) {
                (true, true) => tf("studio.rangeSinglePoint", &[&format!("{a:.2}")]),
                (true, false) => tf("studio.rangeOnlyIn", &[&format!("{a:.2}")]),
                (false, true) => tf("studio.rangeOnlyOut", &[&format!("{b:.2}")]),
                (false, false) => String::new(),
            }
        }
    }

    fn range_point(&mut self, at_in: bool) {
        if self.on_start {
            return;
        }
        self.flush_commit();
        self.pause();
        let at = self.playhead.max(0.0);
        if at_in {
            self.range_in = Some(at);
        } else {
            self.range_out = Some(at);
        }
        if let (Some(a), Some(b)) = (self.range_in, self.range_out)
            && a > b
        {
            self.range_in = Some(b);
            self.range_out = Some(a);
        }
        let label = if at_in {
            t("studio.rangeInSet")
        } else {
            t("studio.rangeOutSet")
        };
        self.notify(
            &tf("studio.rangeMarked", &[&label, &format!("{at:.2}")]),
            false,
        );
    }

    /// I (or the strip's 入点 button): mark the playhead as the in point.
    pub fn range_mark_in(&mut self) {
        self.range_point(true);
    }

    /// O (or the strip's 出点 button): mark the playhead as the out point.
    pub fn range_mark_out(&mut self) {
        self.range_point(false);
    }

    /// Alt+X: drop both marks.
    pub fn range_clear(&mut self) {
        if self.range_in.is_none() && self.range_out.is_none() {
            return;
        }
        self.range_in = None;
        self.range_out = None;
        self.notify(&t("studio.rangeCleared"), false);
    }

    /// Keeping `[a, b)` may trim any grouped or linked clip that straddles a
    /// boundary, or leave half of a relation behind. Refuse instead of
    /// producing a half-attached group.
    fn range_keep_relation_conflict(&self, a: f32, b: f32) -> bool {
        let doc = self.doc();
        let all: Vec<(ItemId, &Item)> = doc_view::items(doc);
        let inside = |item: &Item| {
            let s = doc_view::start_s(item) as f32;
            let e = doc_view::end_s(item) as f32;
            s >= a - 1e-3 && e <= b + 1e-3
        };
        for (id, item) in &all {
            let has_inbound_link = all
                .iter()
                .any(|(_, other)| other.link.as_ref().is_some_and(|link| link.to == *id));
            if item.group.is_none() && item.link.is_none() && !has_inbound_link {
                continue;
            }
            let start = doc_view::start_s(item) as f32;
            let end = doc_view::end_s(item) as f32;
            let crosses = start < a - 1e-3 && end > a + 1e-3 || start < b - 1e-3 && end > b + 1e-3;
            if crosses {
                return true;
            }
            let mut partners: Vec<ItemId> = Vec::new();
            if let Some(group) = item.group.as_deref() {
                for (other_id, other) in &all {
                    if other.group.as_deref() == Some(group) {
                        partners.push(*other_id);
                    }
                }
            }
            if let Some(link) = &item.link {
                partners.push(link.to);
            }
            for (other_id, other) in &all {
                if other.link.as_ref().is_some_and(|l| l.to == *id) {
                    partners.push(*other_id);
                }
            }
            let own = inside(item);
            if partners.iter().any(|other| {
                doc_view::item(doc, *other).is_some_and(|partner| inside(partner) != own)
            }) {
                return true;
            }
        }
        false
    }

    /// Select every unlocked clip that crosses the marked range.
    pub fn range_select(&mut self) {
        let Some((a, b)) = self.range_bounds() else {
            self.notify(&t("studio.rangeNeedsBoth"), true);
            return;
        };
        self.flush_commit();
        self.end_audition();
        self.transition_selected = None;
        self.selection = self
            .clips()
            .into_iter()
            .filter(|(_, clip)| {
                !self.lane_locked(clip.lane)
                    && doc_view::start_s(clip) < f64::from(b)
                    && doc_view::end_s(clip) > f64::from(a)
            })
            .map(|(id, _)| id)
            .collect();
        let count = self.selection.len();
        self.notify(
            &tf("studio.rangeSelected", &[&count.to_string()]),
            count == 0,
        );
    }

    fn range_ticks(&self) -> Option<(Tick, Tick)> {
        let (a, b) = self.valid_range_bounds()?;
        Some((doc_view::tick(f64::from(a)), doc_view::tick(f64::from(b))))
    }

    /// Whether a set of clips being edited has a linked or grouped partner
    /// on a locked lane, or a partner outside the set that would be left
    /// half-attached. Such a relation cannot be split safely, so the whole
    /// operation is refused instead of leaving a dangling group or link.
    /// Reverse links come from the document's index rather than rescanning
    /// every clip; grouped items only scan when the target is in a group.
    pub(super) fn relation_conflict(&self, targets: &[ItemId]) -> bool {
        let doc = self.doc();
        let ids: HashSet<ItemId> = targets.iter().copied().collect();
        let conflicts = |other: ItemId| -> bool {
            !ids.contains(&other)
                || doc_view::item(doc, other).is_some_and(|item| self.lane_locked(item.lane))
        };
        let mut grouped: Option<Vec<(ItemId, &Item)>> = None;
        for id in targets {
            let Some(item) = doc_view::item(doc, *id) else {
                continue;
            };
            if let Some(link) = &item.link
                && conflicts(link.to)
            {
                return true;
            }
            for other in doc.items.index().tied_to(*id) {
                if conflicts(other) {
                    return true;
                }
            }
            if let Some(group) = item.group.as_deref() {
                let all = grouped.get_or_insert_with(|| doc_view::items(doc));
                for (other, other_item) in all.iter() {
                    if other_item.group.as_deref() == Some(group) && conflicts(*other) {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// The unlocked clips the range touches; locked lanes stay as they are.
    fn range_candidates(&self) -> Vec<ItemId> {
        let Some((a, b)) = self.range_bounds() else {
            return Vec::new();
        };
        self.clips()
            .into_iter()
            .filter(|(_, clip)| {
                !self.lane_locked(clip.lane)
                    && doc_view::start_s(clip) < f64::from(b)
                    && doc_view::end_s(clip) > f64::from(a)
            })
            .filter_map(|(id, _)| doc_view::parse(id.as_str()))
            .collect()
    }

    /// Delete only what lies inside the marked range. On a magnetic
    /// timeline each affected lane closes up where the cut was; otherwise
    /// the gap is left.
    pub fn range_delete(&mut self) {
        let Some((from, to)) = self.range_ticks() else {
            self.notify(&self.range_problem(), true);
            return;
        };
        let Some((a, _)) = self.valid_range_bounds() else {
            return;
        };
        let items = self.range_candidates();
        if items.is_empty() {
            self.notify(&t("studio.rangeNoClips"), true);
            return;
        }
        if self.relation_conflict(&items) {
            self.notify(&t("studio.rangeGroupLocked"), true);
            return;
        }
        self.flush_commit();
        self.pause();
        let outcome = self.apply_result(Command::RemoveRange {
            items,
            from,
            to,
            ripple: self.prefs.magnetic(),
        });
        match outcome {
            super::edit::EditOutcome::Committed(_) => {
                self.range_in = None;
                self.range_out = None;
                self.seek(a);
                self.notify(&t("studio.rangeDeleted"), false);
            }
            super::edit::EditOutcome::Unchanged(_) => {
                self.notify(&t("studio.rangeNoChange"), true);
            }
            super::edit::EditOutcome::Refused(error) => {
                self.notify(&tf("studio.rangeFailed", &[&error]), true);
            }
        }
    }

    /// Keep only what is inside the marked range: everything outside is
    /// removed and what stays slides to the start of the timeline.
    pub fn range_keep(&mut self) {
        let Some((from, to)) = self.range_ticks() else {
            self.notify(&self.range_problem(), true);
            return;
        };
        if self.range_bounds().is_none() {
            self.notify(&t("studio.rangeNeedsBoth"), true);
            return;
        }
        let Some((a, b)) = self.valid_range_bounds() else {
            self.notify(&t("studio.rangeInvalid"), true);
            return;
        };
        let locked_busy = self
            .clips()
            .into_iter()
            .any(|(_, clip)| self.lane_locked(clip.lane));
        if locked_busy {
            self.notify(&t("studio.rangeLocked"), true);
            return;
        }
        if self.range_keep_relation_conflict(a, b) {
            self.notify(&t("studio.rangeGroupLocked"), true);
            return;
        }
        self.flush_commit();
        self.pause();
        let outcome = self.apply_result(Command::KeepRange { from, to });
        match outcome {
            super::edit::EditOutcome::Committed(_) => {
                self.range_in = None;
                self.range_out = None;
                self.seek(0.0);
                self.notify(&t("studio.rangeKept"), false);
            }
            super::edit::EditOutcome::Unchanged(_) => {
                self.notify(&t("studio.rangeNoChange"), true);
            }
            super::edit::EditOutcome::Refused(error) => {
                self.notify(&tf("studio.rangeFailed", &[&error]), true);
            }
        }
    }

    /// Ctrl+X: put the selection on the clipboard and take it off the
    /// timeline, closing the gap when the timeline is magnetic. Only the
    /// clips that will actually be removed are copied, and the clipboard is
    /// replaced only after the removal commits, so a refused cut keeps both
    /// the old clipboard and the selection.
    pub fn cut_selected_clips(&mut self) {
        if self.selection.is_empty() {
            return;
        }
        let targets: Vec<ItemId> = self
            .selection
            .iter()
            .filter_map(|id| {
                let item = self.clip(id)?;
                (!self.lane_locked(item.lane)).then(|| doc_view::parse::<ItemId>(id))?
            })
            .collect();
        if targets.is_empty() {
            self.notify(&t("studio.cutNothing"), true);
            return;
        }
        if self.relation_conflict(&targets) {
            self.notify(&t("studio.rangeGroupLocked"), true);
            return;
        }
        let held = self.held_for(&targets);
        if held.is_empty() {
            self.notify(&t("studio.cutNothing"), true);
            return;
        }
        self.end_audition();
        let outcome = self.apply_result(Command::RemoveClips {
            items: targets.clone(),
            ripple: self.prefs.magnetic(),
        });
        match outcome {
            super::edit::EditOutcome::Committed(_) => {
                self.clipboard = held;
                self.transition_selected = None;
                self.notify(&t("studio.cutSelection"), false);
            }
            super::edit::EditOutcome::Unchanged(_) => {
                self.notify(&t("studio.cutNothing"), true);
            }
            super::edit::EditOutcome::Refused(error) => {
                self.notify(&tf("studio.cutFailed", &[&error]), true);
            }
        }
    }

    /// Snapshot exactly the clips `ids` for the clipboard, in timeline
    /// order, without touching the real clipboard.
    fn held_for(&self, ids: &[ItemId]) -> Vec<Held> {
        let lanes = doc_view::lanes(self.doc());
        let mut held: Vec<Held> = ids
            .iter()
            .filter_map(|id| {
                let clip = doc_view::item(self.doc(), *id)?.clone();
                let row = lanes.iter().position(|lane| *lane == clip.lane)?;
                let media = doc_view::media_of(self.doc(), &clip).cloned();
                Some(Held { row, clip, media })
            })
            .collect();
        held.sort_by(|left, right| {
            left.clip
                .start
                .cmp(&right.clip.start)
                .then(left.row.cmp(&right.row))
        });
        held
    }

    /// The Jianying toolbar's select-left / select-right: every unlocked
    /// clip before the playhead (left) or after it (right). Clips the
    /// playhead runs through count on both sides.
    pub fn select_side(&mut self, left: bool) {
        self.flush_commit();
        self.end_audition();
        self.transition_selected = None;
        let at = f64::from(self.playhead.max(0.0));
        self.selection = self
            .clips()
            .into_iter()
            .filter(|(_, clip)| {
                !self.lane_locked(clip.lane)
                    && if left {
                        doc_view::start_s(clip) < at
                    } else {
                        doc_view::end_s(clip) > at
                    }
            })
            .map(|(id, _)| id)
            .collect();
        let count = self.selection.len();
        self.notify(
            &tf("studio.rangeSelected", &[&count.to_string()]),
            count == 0,
        );
    }

    /// Replace a clip's file without touching its place, length, speed,
    /// effects or keys: the new file starts from its beginning, as
    /// Jianying's 替换素材 does.
    pub fn replace_media_dialog(&mut self, id: ItemId) {
        let key = id.to_string();
        let Some(clip) = self.clip(&key).cloned() else {
            return;
        };
        let Some(old_kind) = doc_view::media_of(self.doc(), &clip).map(|media| media.kind.clone())
        else {
            self.notify(&t("studio.replaceNeedsMedia"), true);
            return;
        };
        if !matches!(
            old_kind,
            MediaKind::Video | MediaKind::Audio | MediaKind::Image
        ) {
            self.notify(&t("studio.replaceNeedsMedia"), true);
            return;
        }
        let title = t("studio.replaceMedia");
        crate::host::pick_files_then(
            title,
            Some((t("common.media"), crate::IMPORT_MEDIA_EXTENSIONS)),
            move |studio, _, _, paths| {
                let Some(path) = paths.into_iter().next() else {
                    return;
                };
                let text = path.to_string_lossy().into_owned();
                let summary = match concat_host::media::probe(&text) {
                    Ok(summary) => summary,
                    Err(error) => {
                        let message = crate::host::probe_error(&error);
                        studio.notify(&message, true);
                        return;
                    }
                };
                let file = summary.to_new_media();
                let compatible = match old_kind {
                    MediaKind::Audio => matches!(file.kind, MediaKind::Audio | MediaKind::Video),
                    MediaKind::Video | MediaKind::Image => {
                        matches!(file.kind, MediaKind::Video | MediaKind::Image)
                    }
                    _ => false,
                };
                if !compatible {
                    studio.notify(&t("studio.replaceWrongKind"), true);
                    return;
                }
                studio.flush_commit();
                studio.apply(Command::ReplaceClipMedia {
                    item: id,
                    file,
                    enhanced: false,
                    copy_start: TickDur::ZERO,
                    source_start: Some(Tick::ZERO),
                });
                studio.notify(&t("studio.mediaReplaced"), false);
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{ordered_range, usable_range};
    use crate::doc_view::bench::Bench;
    use concat_doc::commands::{Command, Edge, ItemPatch};
    use concat_doc::model::{ItemId, MediaKind};
    use concat_doc::{Document, Origin};

    #[test]
    fn marks_are_ordered_but_only_a_real_stretch_inside_the_timeline_is_usable() {
        assert_eq!(ordered_range(Some(30.0), Some(10.0)), Some((10.0, 30.0)));
        assert_eq!(
            ordered_range(Some(10.0), None),
            None,
            "one mark is not a range"
        );
        assert_eq!(ordered_range(Some(10.0), Some(10.0)), None, "zero length");
        assert!(usable_range(Some(10.0), Some(30.0), 60.0, 30.0).is_some());
        assert!(
            usable_range(Some(30.0), Some(10.0), 60.0, 30.0).is_some(),
            "reversed is sorted"
        );
        assert!(
            usable_range(Some(10.0), Some(90.0), 60.0, 30.0).is_none(),
            "out of bounds"
        );
        assert!(
            usable_range(Some(10.0), Some(30.0), 20.0, 30.0).is_none(),
            "dangling after trim"
        );
    }

    fn bench_doc() -> (Document<concat_doc::model::Model>, ItemId) {
        let mut bench = Bench::new();
        let media = bench.add_media("a.mov", MediaKind::Video, 10.0);
        let item = bench.add_clip(media, bench.main_lane(), 0.0);
        (bench.document.clone(), item)
    }

    #[test]
    fn remove_range_commits_without_creating_an_id() {
        let (doc, item) = bench_doc();
        let outcome = concat_doc::commands::run(
            &doc,
            &Command::RemoveRange {
                items: vec![item],
                from: crate::doc_view::tick(3.0),
                to: crate::doc_view::tick(7.0),
                ripple: false,
            },
            Origin(0),
        )
        .expect("range delete is accepted");
        assert!(outcome.commit.is_some(), "the document did change");
        assert_eq!(
            outcome.applied.created, None,
            "deleting a range mints no id"
        );
    }

    #[test]
    fn a_batch_that_fails_midway_leaves_the_document_unchanged() {
        let (doc, item) = bench_doc();
        let command = Command::Batch {
            commands: vec![
                Command::UpdateClip {
                    item,
                    patch: ItemPatch {
                        opacity: Some(0.25),
                        ..ItemPatch::default()
                    },
                },
                Command::KeepRange {
                    from: crate::doc_view::tick(5.0),
                    to: crate::doc_view::tick(2.0),
                },
            ],
        };
        assert!(
            concat_doc::commands::run(&doc, &command, Origin(0)).is_err(),
            "the batch fails"
        );
        let opacity = crate::doc_view::item(&doc, item)
            .expect("clip")
            .picture
            .opacity
            .value;
        assert_eq!(opacity, 1.0);
    }

    // ── real-session edit safety ───────────────────────────────────────
    //
    // These run through a real Studio and Session opened on an isolated
    // project, with the detached sound built by the real DetachAudio
    // command. The range and cut commands below are the same ones the
    // timeline shortcuts call.

    use crate::doc_view;
    use crate::host::Host;
    use crate::studio::Studio;
    use crate::ui::ToastKind;
    use concat_doc::model::{Content, Item, LaneId, Media, MediaId, Size, Take};
    use concat_host::AppDirs;
    use concat_host::projects;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(0);

    /// Removes only the folder this fixture itself created, after the
    /// studio (and every handle it owns) has been dropped: fields drop in
    /// declaration order, and `EditFixture::_cleanup` is declared last.
    struct FixtureCleanup {
        root: PathBuf,
    }

    impl Drop for FixtureCleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    struct EditFixture {
        studio: Studio,
        root: PathBuf,
        project_path: PathBuf,
        video: ItemId,
        sound: ItemId,
        independent: ItemId,
        video_lane: LaneId,
        sound_lane: LaneId,
        _cleanup: FixtureCleanup,
    }

    fn edit_fixture() -> EditFixture {
        let parent = std::env::temp_dir();
        let mut attempt = 0u32;
        let (root, cleanup) = loop {
            let candidate = parent.join(format!(
                "concat-r2b-{}-{}-{attempt}",
                std::process::id(),
                NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed)
            ));
            match std::fs::create_dir(&candidate) {
                Ok(()) => {
                    let cleanup = FixtureCleanup {
                        root: candidate.clone(),
                    };
                    break (candidate, cleanup);
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    attempt = attempt.saturating_add(1);
                    assert!(attempt < 1024, "unique fixture folder");
                }
                Err(error) => panic!("fixture folder: {error}"),
            }
        };
        let dirs = AppDirs::under(&root.join("app"));
        let host = Host::start_for_test(dirs).expect("isolated host");
        let mut studio = Studio::new(host);
        let info = projects::create(
            root.to_str().expect("fixture path"),
            "project",
            320,
            180,
            30,
            1,
            [0, 0, 0, 255],
        )
        .expect("project");
        let project_path = PathBuf::from(info.path.clone());
        studio.open_project(info).expect("project opens");
        let media = Media {
            path: "/media/interview.mov".to_owned(),
            name: "interview.mov".to_owned(),
            size: Size::new(1920, 1080),
            kind: MediaKind::Video,
            length: Some(doc_view::len(10.0)),
            has_sound: true,
            ..Media::default()
        };
        let media_id = studio
            .apply(Command::AddMedia { media })
            .expect("media is added")
            .typed::<MediaId>()
            .expect("media id");
        let video_lane = doc_view::lanes(studio.committed())[0];
        let video = studio
            .apply(Command::AddClip {
                media: media_id,
                lane: video_lane,
                start: doc_view::tick(0.0),
                ripple: false,
            })
            .expect("video is placed")
            .typed::<ItemId>()
            .expect("video id");
        let independent = studio
            .apply(Command::AddClip {
                media: media_id,
                lane: video_lane,
                start: doc_view::tick(12.0),
                ripple: false,
            })
            .expect("independent clip is placed")
            .typed::<ItemId>()
            .expect("independent id");
        studio
            .apply(Command::DetachAudio { item: video })
            .expect("audio detaches");
        let sound = studio
            .committed()
            .items
            .index()
            .tied_to(video)
            .next()
            .expect("the detached sound is linked to its video");
        let sound_lane = doc_view::item(studio.committed(), sound)
            .expect("sound clip")
            .lane;
        studio.flush_commit();
        let doc = studio.committed();
        let v = doc_view::item(doc, video).expect("video clip");
        assert!(v.link.is_none(), "the video is the unlinked side");
        let s = doc_view::item(doc, sound).expect("sound clip");
        assert_eq!(
            s.link.as_ref().map(|link| link.to),
            Some(video),
            "the detached sound points back at its video"
        );
        EditFixture {
            studio,
            root,
            project_path,
            video,
            sound,
            independent,
            video_lane,
            sound_lane,
            _cleanup: cleanup,
        }
    }

    fn copy_dir_all(source: &std::path::Path, target: &std::path::Path) -> std::io::Result<()> {
        std::fs::create_dir_all(target)?;
        for entry in std::fs::read_dir(source)? {
            let entry = entry?;
            let from = entry.path();
            let to = target.join(entry.file_name());
            if entry.file_type()?.is_dir() {
                copy_dir_all(&from, &to)?;
            } else {
                std::fs::copy(&from, &to)?;
            }
        }
        Ok(())
    }

    fn select_ids(studio: &mut Studio, ids: &[ItemId]) {
        studio.selection = ids.iter().map(ToString::to_string).collect();
    }

    fn copy_independent_as_old_clipboard(f: &mut EditFixture) {
        select_ids(&mut f.studio, &[f.independent]);
        f.studio.copy_clips(Some(&f.independent.to_string()));
        assert_eq!(f.studio.clipboard.len(), 1, "the old clipboard holds C");
    }

    struct EditState {
        doc: Document<concat_doc::model::Model>,
        selection: Vec<String>,
        playhead: f32,
        range_in: Option<f32>,
        range_out: Option<f32>,
        clipboard: String,
        dirty: bool,
        revision: u64,
        can_undo: bool,
        can_redo: bool,
        toast_token: i32,
    }

    fn edit_state(studio: &Studio) -> EditState {
        EditState {
            doc: studio
                .session
                .as_ref()
                .map(|session| session.document())
                .unwrap_or_default(),
            selection: studio.selection.clone(),
            playhead: studio.playhead,
            range_in: studio.range_in,
            range_out: studio.range_out,
            clipboard: format!("{:?}", studio.clipboard),
            dirty: studio.dirty,
            revision: studio.revision,
            can_undo: studio
                .session
                .as_ref()
                .is_some_and(|session| session.can_undo()),
            can_redo: studio
                .session
                .as_ref()
                .is_some_and(|session| session.can_redo()),
            toast_token: studio.toast.token,
        }
    }

    fn assert_refused_unchanged(studio: &Studio, before: &EditState, case: &str) {
        let session_doc = studio.session.as_ref().map(|session| session.document());
        assert!(
            session_doc
                .as_ref()
                .is_some_and(|doc| before.doc.same_content(doc)),
            "{case}: the session document must not change"
        );
        assert_eq!(studio.selection, before.selection, "{case}: selection");
        assert_eq!(studio.playhead, before.playhead, "{case}: playhead");
        assert_eq!(studio.range_in, before.range_in, "{case}: range in");
        assert_eq!(studio.range_out, before.range_out, "{case}: range out");
        assert_eq!(
            format!("{:?}", studio.clipboard),
            before.clipboard,
            "{case}: old clipboard"
        );
        assert_eq!(studio.dirty, before.dirty, "{case}: dirty flag");
        assert_eq!(studio.revision, before.revision, "{case}: revision");
        assert_eq!(
            studio
                .session
                .as_ref()
                .is_some_and(|session| session.can_undo()),
            before.can_undo,
            "{case}: can undo"
        );
        assert_eq!(
            studio
                .session
                .as_ref()
                .is_some_and(|session| session.can_redo()),
            before.can_redo,
            "{case}: can redo"
        );
        assert_eq!(
            studio.toast.kind,
            ToastKind::Failed,
            "{case}: a failure notice, not a success: {}",
            studio.toast.message
        );
        assert_eq!(
            studio.toast.token,
            before.toast_token.wrapping_add(1),
            "{case}: exactly one failure notice was raised"
        );
    }

    fn linked_audio_intact(studio: &Studio, f: &EditFixture) -> bool {
        let doc = studio.committed();
        let Some(v) = doc_view::item(doc, f.video) else {
            return false;
        };
        let Some(s) = doc_view::item(doc, f.sound) else {
            return false;
        };
        v.link.is_none()
            && s.link.as_ref().map(|link| link.to) == Some(f.video)
            && s.lane == f.sound_lane
            && v.lane == f.video_lane
    }

    fn old_clipboard_still_pastes(f: &mut EditFixture) {
        let before = doc_view::items(f.studio.committed()).len();
        f.studio.selection.clear();
        f.studio.paste_clips(Some(&f.independent.to_string()));
        let after = doc_view::items(f.studio.committed()).len();
        assert!(
            after > before,
            "the old clipboard must still paste C: {}",
            f.studio.toast.message
        );
    }

    fn save_and_reopen_fixture(f: &mut EditFixture, label: &str) -> Studio {
        f.studio
            .session
            .as_mut()
            .expect("session")
            .save(None)
            .expect("the isolated project saves");
        let copy_root = f.root.join(label);
        copy_dir_all(&f.project_path, &copy_root.join("project")).expect("isolated copy");
        let reopened_host =
            Host::start_for_test(AppDirs::under(&copy_root.join("app"))).expect("copy host");
        let mut reopened = Studio::new(reopened_host);
        reopened
            .open_project_at(copy_root.join("project").to_str().expect("copy path"))
            .expect("the isolated copy opens");
        reopened
    }

    /// Checks that exactly one visible video-take copy and one independent,
    /// unmuted sound-take copy were added and that their footage, relative
    /// placement, media identity, mute state, row mapping and links match
    /// the cut/copied pair. Logs the audit trail the task asks for and
    /// returns the two new ids and the committed document.
    fn audit_pasted_pair(
        f: &EditFixture,
        source_doc: &Document<concat_doc::model::Model>,
        before_paste: &Document<concat_doc::model::Model>,
        base_s: f64,
        case: &str,
    ) -> (ItemId, ItemId, Document<concat_doc::model::Model>) {
        let after_doc = f.studio.session.as_ref().expect("session").document();
        let before_ids: Vec<ItemId> = doc_view::items(before_paste)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        let added: Vec<ItemId> = doc_view::items(&after_doc)
            .into_iter()
            .map(|(id, _)| id)
            .filter(|id| !before_ids.contains(id))
            .collect();
        let selected: Vec<ItemId> = f
            .studio
            .selection
            .iter()
            .filter_map(|id| doc_view::parse(id))
            .collect();
        assert_eq!(
            added.len(),
            2,
            "{case}: exactly two clips pasted, selection={:?}, toast={}",
            f.studio.selection,
            f.studio.toast.message
        );
        assert_eq!(
            selected.len(),
            2,
            "{case}: two pasted clips selected, got {:?}",
            f.studio.selection
        );
        assert!(
            added.iter().all(|id| selected.contains(id))
                && selected.iter().all(|id| added.contains(id)),
            "{case}: selection {:?} is exactly the added ids {:?}",
            selected,
            added
        );

        let mut whole: Option<(ItemId, &Item)> = None;
        let mut sound: Option<(ItemId, &Item)> = None;
        for id in &added {
            let item = doc_view::item(&after_doc, *id).expect("added clip exists");
            let Content::Media(cut) = &item.content else {
                panic!(
                    "{case}: pasted clip {id} is not a media clip: {:?}",
                    item.content
                );
            };
            match &cut.take {
                Take::Whole => {
                    assert!(whole.is_none(), "{case}: only one full video take");
                    whole = Some((*id, item));
                }
                Take::Sound => {
                    assert!(sound.is_none(), "{case}: only one detached sound take");
                    sound = Some((*id, item));
                }
                other => panic!("{case}: unexpected take {other:?}"),
            }
        }
        let (pv_id, pv) = whole.expect("one whole/video take was pasted");
        let (ps_id, ps) = sound.expect("one detached sound take was pasted");
        let Content::Media(pv_cut) = &pv.content else {
            unreachable!()
        };
        let Content::Media(ps_cut) = &ps.content else {
            unreachable!()
        };

        let source_v = doc_view::item(source_doc, f.video).expect("source V");
        let source_s = doc_view::item(source_doc, f.sound).expect("source S");
        let Content::Media(sv_cut) = &source_v.content else {
            panic!("{case}: source V is media");
        };
        let Content::Media(ss_cut) = &source_s.content else {
            panic!("{case}: source S is media");
        };
        assert_eq!(sv_cut.take, Take::Whole, "{case}: source V take");
        assert_eq!(ss_cut.take, Take::Sound, "{case}: source S take");
        assert_eq!(pv_cut.take, Take::Whole, "{case}: pasted V take");
        assert_eq!(ps_cut.take, Take::Sound, "{case}: pasted S take");
        assert_eq!(pv_cut.stream, sv_cut.stream, "{case}: V stream");
        assert_eq!(ps_cut.stream, ss_cut.stream, "{case}: S stream");

        let pv_file = doc_view::media_of(&after_doc, pv).expect("pasted V file");
        let ps_file = doc_view::media_of(&after_doc, ps).expect("pasted S file");
        let sv_file = doc_view::media_of(source_doc, source_v).expect("source V file");
        let ss_file = doc_view::media_of(source_doc, source_s).expect("source S file");
        assert_eq!(pv_file.path, sv_file.path, "{case}: V media path");
        assert_eq!(pv_file.name, sv_file.name, "{case}: V media name");
        assert_eq!(pv_file.kind, sv_file.kind, "{case}: V media kind");
        assert_eq!(pv_file.has_sound, sv_file.has_sound, "{case}: V has sound");
        assert_eq!(ps_file.path, ss_file.path, "{case}: S media path");
        assert_eq!(ps_file.name, ss_file.name, "{case}: S media name");
        assert_eq!(ps_file.kind, ss_file.kind, "{case}: S media kind");
        assert_eq!(ps_file.has_sound, ss_file.has_sound, "{case}: S has sound");

        let close = |left: f64, right: f64| (left - right).abs() < 1e-4;
        let origin = doc_view::start_s(source_v).min(doc_view::start_s(source_s));
        let expected_v = base_s + (doc_view::start_s(source_v) - origin);
        let expected_s = base_s + (doc_view::start_s(source_s) - origin);
        assert!(
            close(doc_view::start_s(pv), expected_v),
            "{case}: V start {:.3}, expected {expected_v:.3}",
            doc_view::start_s(pv)
        );
        assert!(
            close(doc_view::start_s(ps), expected_s),
            "{case}: S start {:.3}, expected {expected_s:.3}",
            doc_view::start_s(ps)
        );
        assert!(
            close(
                doc_view::start_s(pv) - doc_view::start_s(ps),
                doc_view::start_s(source_v) - doc_view::start_s(source_s)
            ),
            "{case}: relative V/S start preserved"
        );
        for (label, pasted, source) in [("V", pv, source_v), ("S", ps, source_s)] {
            assert!(
                close(doc_view::len_s(pasted), doc_view::len_s(source)),
                "{case}: {label} length {:.3} for {:.3}",
                doc_view::len_s(pasted),
                doc_view::len_s(source)
            );
            assert!(
                close(doc_view::in_point_s(pasted), doc_view::in_point_s(source)),
                "{case}: {label} source offset {:.3} for {:.3}",
                doc_view::in_point_s(pasted),
                doc_view::in_point_s(source)
            );
            assert_eq!(
                pasted.disabled, source.disabled,
                "{case}: {label} disabled state"
            );
        }
        assert_eq!(
            pv.sound.muted, source_v.sound.muted,
            "{case}: V mute state copied"
        );
        assert_eq!(
            ps.sound.muted, source_s.sound.muted,
            "{case}: S mute state copied"
        );
        assert!(
            pv.sound.muted,
            "{case}: the video copy stays muted so the detached sound is not doubled"
        );
        assert!(
            !ps.sound.muted,
            "{case}: the independent sound copy is audible"
        );
        assert!(
            close(pv.sound.volume.value, source_v.sound.volume.value),
            "{case}: V volume"
        );
        assert!(
            close(ps.sound.volume.value, source_s.sound.volume.value),
            "{case}: S volume"
        );

        let src_lanes = doc_view::lanes(source_doc);
        let src_v_row = src_lanes
            .iter()
            .position(|lane| *lane == f.video_lane)
            .expect("source video row");
        let src_s_row = src_lanes
            .iter()
            .position(|lane| *lane == f.sound_lane)
            .expect("source sound row");
        let dst_lanes = doc_view::lanes(&after_doc);
        let pv_row = dst_lanes
            .iter()
            .position(|lane| *lane == pv.lane)
            .expect("target video row");
        let ps_row = dst_lanes
            .iter()
            .position(|lane| *lane == ps.lane)
            .expect("target sound row");
        assert_eq!(pv_row, src_v_row, "{case}: V row mapping");
        assert_eq!(ps_row, src_s_row, "{case}: S row mapping");
        assert_ne!(pv_row, ps_row, "{case}: V and S are on separate tracks");
        for (label, item) in [("V", pv), ("S", ps)] {
            let lane = doc_view::lane(&after_doc, item.lane)
                .unwrap_or_else(|| panic!("{case}: {label} lane exists"));
            assert!(
                lane.visible && !lane.muted,
                "{case}: {label} lane is visible and sounding"
            );
            if let Some(link) = &item.link {
                assert!(
                    doc_view::item(&after_doc, link.to).is_some(),
                    "{case}: {label} link points to an existing clip"
                );
            }
        }

        let held_log: Vec<String> = f
            .studio
            .clipboard
            .iter()
            .map(|held| {
                let take = match &held.clip.content {
                    Content::Media(cut) => format!("{:?}", cut.take),
                    other => format!("{other:?}"),
                };
                format!(
                    "row={} start={:.3} end={:.3} offset={:.3} len={:.3} take={} muted={} media={:?}",
                    held.row,
                    doc_view::start_s(&held.clip),
                    doc_view::end_s(&held.clip),
                    doc_view::in_point_s(&held.clip),
                    doc_view::len_s(&held.clip),
                    take,
                    held.clip.sound.muted,
                    held.media.as_ref().map(|media| media.path.as_str())
                )
            })
            .collect();
        let final_log: Vec<String> = doc_view::items(&after_doc)
            .into_iter()
            .map(|(id, item)| {
                let take = match &item.content {
                    Content::Media(cut) => format!("{:?}", cut.take),
                    other => format!("{other:?}"),
                };
                format!(
                    "{id}@lane={} start={:.3} len={:.3} take={} muted={} link={}",
                    item.lane,
                    doc_view::start_s(item),
                    doc_view::len_s(item),
                    take,
                    item.sound.muted,
                    item.link.is_some()
                )
            })
            .collect();
        eprintln!("{case}: clipboard=[{}]", held_log.join(" | "));
        eprintln!(
            "{case}: added=[{}, {}] rows V {}->{} S {}->{} starts V {:.3} S {:.3} lens V {:.3} S {:.3} offsets V {:.3} S {:.3} mutes V={} S={} disabled V={} S={}",
            pv_id,
            ps_id,
            src_v_row,
            pv_row,
            src_s_row,
            ps_row,
            doc_view::start_s(pv),
            doc_view::start_s(ps),
            doc_view::len_s(pv),
            doc_view::len_s(ps),
            doc_view::in_point_s(pv),
            doc_view::in_point_s(ps),
            pv.sound.muted,
            ps.sound.muted,
            pv.disabled,
            ps.disabled
        );
        eprintln!(
            "{case}: selection={:?} toast={:?}:{}",
            f.studio.selection, f.studio.toast.kind, f.studio.toast.message
        );
        eprintln!("{case}: final_document=[{}]", final_log.join(" | "));
        (pv_id, ps_id, after_doc)
    }

    #[test]
    fn l1_cutting_a_video_never_modifies_its_detached_audio_on_a_locked_track() {
        for magnetic in [false, true] {
            let mut f = edit_fixture();
            copy_independent_as_old_clipboard(&mut f);
            f.studio.prefs.set_magnetic(magnetic);
            f.studio.toggle_lock(&f.sound_lane.to_string());
            assert!(f.studio.lane_locked(f.sound_lane));
            select_ids(&mut f.studio, &[f.video]);
            f.studio.playhead = 3.0;
            f.studio.range_in = Some(1.0);
            f.studio.range_out = Some(6.0);
            f.studio.flush_commit();
            let before = edit_state(&f.studio);
            f.studio.cut_selected_clips();
            assert_refused_unchanged(&f.studio, &before, &format!("L1 magnetic={magnetic}"));
            assert!(
                linked_audio_intact(&f.studio, &f),
                "L1: sound still attached"
            );
            f.studio.range_in = None;
            f.studio.range_out = None;
            old_clipboard_still_pastes(&mut f);
        }
    }

    #[test]
    fn l2_removing_a_range_never_splits_or_deletes_a_locked_linked_track() {
        for magnetic in [false, true] {
            for (a, b) in [(0.0, 10.0), (2.0, 6.0)] {
                let mut f = edit_fixture();
                copy_independent_as_old_clipboard(&mut f);
                f.studio.prefs.set_magnetic(magnetic);
                f.studio.toggle_lock(&f.sound_lane.to_string());
                select_ids(&mut f.studio, &[f.video]);
                f.studio.playhead = 4.0;
                f.studio.range_in = Some(a);
                f.studio.range_out = Some(b);
                f.studio.flush_commit();
                let before = edit_state(&f.studio);
                f.studio.range_delete();
                assert_refused_unchanged(
                    &f.studio,
                    &before,
                    &format!("L2 magnetic={magnetic} range={a}..{b}"),
                );
                assert!(
                    linked_audio_intact(&f.studio, &f),
                    "L2 magnetic={magnetic} range={a}..{b}: V and S untouched"
                );
                f.studio.range_in = None;
                f.studio.range_out = None;
                old_clipboard_still_pastes(&mut f);
            }
        }
    }

    #[test]
    fn l3_locked_side_and_mixed_selection_obey_the_same_relation_guard() {
        // Swapping the lock: only S selected, V locked.
        let mut f = edit_fixture();
        copy_independent_as_old_clipboard(&mut f);
        f.studio.toggle_lock(&f.video_lane.to_string());
        select_ids(&mut f.studio, &[f.sound]);
        f.studio.playhead = 2.0;
        f.studio.range_in = Some(0.0);
        f.studio.range_out = Some(10.0);
        f.studio.flush_commit();
        let before = edit_state(&f.studio);
        f.studio.cut_selected_clips();
        assert_refused_unchanged(&f.studio, &before, "L3 swapped lock");
        assert!(linked_audio_intact(&f.studio, &f));

        // Both tracks locked: neither can be selected into a cut.
        let mut f = edit_fixture();
        copy_independent_as_old_clipboard(&mut f);
        f.studio.toggle_lock(&f.video_lane.to_string());
        f.studio.toggle_lock(&f.sound_lane.to_string());
        select_ids(&mut f.studio, &[f.video, f.sound]);
        f.studio.flush_commit();
        let before = edit_state(&f.studio);
        f.studio.cut_selected_clips();
        assert_refused_unchanged(&f.studio, &before, "L3 both locked");
        assert!(linked_audio_intact(&f.studio, &f));

        // An unrelated unlocked clip remains editable in a mixed selection;
        // the clipboard is exactly the set that was removed.
        let mut f = edit_fixture();
        copy_independent_as_old_clipboard(&mut f);
        f.studio.toggle_lock(&f.sound_lane.to_string());
        select_ids(&mut f.studio, &[f.sound, f.independent]);
        f.studio.flush_commit();
        let before = edit_state(&f.studio);
        f.studio.cut_selected_clips();
        assert!(
            doc_view::item(f.studio.committed(), f.independent).is_none(),
            "L3 unrelated C is removed"
        );
        assert!(linked_audio_intact(&f.studio, &f), "L3 V and S stay");
        assert_eq!(f.studio.clipboard.len(), 1, "L3 clipboard holds only C");
        assert_eq!(
            f.studio.clipboard[0].clip.name,
            doc_view::item_by(&before.doc, &f.independent.to_string())
                .expect("old C")
                .name,
            "L3 clipboard matches the deleted clip"
        );
        assert_eq!(f.studio.revision, before.revision + 1, "L3 one commit");
        assert_eq!(f.studio.toast.kind, ToastKind::Done);
    }

    #[test]
    fn r2b_plain_delete_protects_the_locked_audio_dependency() {
        for magnetic in [false, true] {
            let mut f = edit_fixture();
            copy_independent_as_old_clipboard(&mut f);
            f.studio.prefs.set_magnetic(magnetic);
            f.studio.toggle_lock(&f.sound_lane.to_string());
            assert!(f.studio.lane_locked(f.sound_lane));
            select_ids(&mut f.studio, &[f.video]);
            f.studio.playhead = 3.0;
            f.studio.range_in = Some(1.0);
            f.studio.range_out = Some(6.0);
            f.studio.flush_commit();
            let before = edit_state(&f.studio);
            f.studio.delete_selected();
            assert_refused_unchanged(
                &f.studio,
                &before,
                &format!("plain delete magnetic={magnetic}"),
            );
            assert!(
                linked_audio_intact(&f.studio, &f),
                "plain delete magnetic={magnetic}: sound stays attached"
            );
        }
    }

    #[test]
    fn r2b_clip_menu_delete_protects_the_locked_audio_dependency() {
        for magnetic in [false, true] {
            let mut f = edit_fixture();
            copy_independent_as_old_clipboard(&mut f);
            f.studio.prefs.set_magnetic(magnetic);
            f.studio.toggle_lock(&f.sound_lane.to_string());
            assert!(f.studio.lane_locked(f.sound_lane));
            select_ids(&mut f.studio, &[f.video]);
            f.studio.playhead = 3.0;
            f.studio.range_in = Some(1.0);
            f.studio.range_out = Some(6.0);
            f.studio.flush_commit();
            let before = edit_state(&f.studio);
            f.studio.clip_action(&f.video.to_string(), "delete");
            assert_refused_unchanged(
                &f.studio,
                &before,
                &format!("clip menu delete magnetic={magnetic}"),
            );
            assert!(
                linked_audio_intact(&f.studio, &f),
                "clip menu delete magnetic={magnetic}: sound stays attached"
            );
        }
    }

    #[test]
    fn r2b_ripple_delete_protects_the_locked_audio_dependency() {
        for magnetic in [false, true] {
            let mut f = edit_fixture();
            copy_independent_as_old_clipboard(&mut f);
            f.studio.prefs.set_magnetic(magnetic);
            f.studio.toggle_lock(&f.sound_lane.to_string());
            assert!(f.studio.lane_locked(f.sound_lane));
            select_ids(&mut f.studio, &[f.video]);
            f.studio.playhead = 3.0;
            f.studio.range_in = Some(1.0);
            f.studio.range_out = Some(6.0);
            f.studio.flush_commit();
            let before = edit_state(&f.studio);
            f.studio.ripple_delete_selected();
            assert_refused_unchanged(
                &f.studio,
                &before,
                &format!("ripple delete magnetic={magnetic}"),
            );
            assert!(linked_audio_intact(&f.studio, &f));
            let before_menu = edit_state(&f.studio);
            f.studio.clip_action(&f.video.to_string(), "ripple-delete");
            assert_refused_unchanged(
                &f.studio,
                &before_menu,
                &format!("menu ripple delete magnetic={magnetic}"),
            );
            assert!(linked_audio_intact(&f.studio, &f));
        }
    }

    #[test]
    fn r2b_right_click_delete_multiselection_refuses_whole_when_dependency_locked() {
        for magnetic in [false, true] {
            let mut f = edit_fixture();
            copy_independent_as_old_clipboard(&mut f);
            f.studio.prefs.set_magnetic(magnetic);
            f.studio.toggle_lock(&f.sound_lane.to_string());
            select_ids(&mut f.studio, &[f.video, f.independent]);
            f.studio.flush_commit();
            let before = edit_state(&f.studio);
            f.studio.clip_action(&f.video.to_string(), "delete");
            assert_refused_unchanged(
                &f.studio,
                &before,
                &format!("multi menu delete magnetic={magnetic}"),
            );
            assert!(linked_audio_intact(&f.studio, &f));
            assert!(
                doc_view::item(f.studio.committed(), f.independent).is_some(),
                "the whole multiselection is refused, C included"
            );
        }
    }

    #[test]
    fn r2b_locked_clip_and_mixed_selection_keep_unrelated_edits_available() {
        for magnetic in [false, true] {
            let mut f = edit_fixture();
            copy_independent_as_old_clipboard(&mut f);
            f.studio.prefs.set_magnetic(magnetic);
            f.studio.toggle_lock(&f.sound_lane.to_string());
            select_ids(&mut f.studio, &[f.sound]);
            f.studio.playhead = 2.0;
            f.studio.range_in = Some(1.0);
            f.studio.range_out = Some(5.0);
            f.studio.flush_commit();
            let before = edit_state(&f.studio);
            f.studio.delete_selected();
            assert_refused_unchanged(
                &f.studio,
                &before,
                &format!("locked clip plain delete magnetic={magnetic}"),
            );
            assert!(linked_audio_intact(&f.studio, &f));
            let before_menu = edit_state(&f.studio);
            f.studio.clip_action(&f.sound.to_string(), "delete");
            assert_refused_unchanged(
                &f.studio,
                &before_menu,
                &format!("locked clip menu delete magnetic={magnetic}"),
            );
            assert!(linked_audio_intact(&f.studio, &f));

            // A normal unrelated clip still deletes while S's track is
            // locked: no global disable.
            let mut f = edit_fixture();
            copy_independent_as_old_clipboard(&mut f);
            f.studio.prefs.set_magnetic(magnetic);
            f.studio.toggle_lock(&f.sound_lane.to_string());
            select_ids(&mut f.studio, &[f.independent]);
            f.studio.flush_commit();
            let before = edit_state(&f.studio);
            f.studio.delete_selected();
            assert!(
                doc_view::item(f.studio.committed(), f.independent).is_none(),
                "unrelated C deletes magnetic={magnetic}",
            );
            assert!(linked_audio_intact(&f.studio, &f));
            assert_eq!(
                f.studio.revision,
                before.revision + 1,
                "unrelated C one commit magnetic={magnetic}"
            );

            // Locked S in a mixed selection is skipped while unrelated C
            // still deletes.
            let mut f = edit_fixture();
            copy_independent_as_old_clipboard(&mut f);
            f.studio.prefs.set_magnetic(magnetic);
            f.studio.toggle_lock(&f.sound_lane.to_string());
            select_ids(&mut f.studio, &[f.sound, f.independent]);
            f.studio.flush_commit();
            let before = edit_state(&f.studio);
            f.studio.delete_selected();
            assert!(
                doc_view::item(f.studio.committed(), f.independent).is_none(),
                "mixed selection deletes unrelated C magnetic={magnetic}"
            );
            assert!(
                doc_view::item(f.studio.committed(), f.sound).is_some(),
                "mixed selection skips locked S magnetic={magnetic}"
            );
            assert!(linked_audio_intact(&f.studio, &f));
            assert_eq!(f.studio.revision, before.revision + 1);
        }
    }

    #[test]
    fn r2b_plain_and_menu_delete_refuse_splitting_a_group() {
        for magnetic in [false, true] {
            let mut f = edit_fixture();
            copy_independent_as_old_clipboard(&mut f);
            f.studio.prefs.set_magnetic(magnetic);
            f.studio.apply(Command::GroupClips {
                items: vec![f.video, f.sound],
            });
            select_ids(&mut f.studio, &[f.video]);
            f.studio.flush_commit();
            let before = edit_state(&f.studio);
            f.studio.delete_selected();
            assert_refused_unchanged(
                &f.studio,
                &before,
                &format!("plain group delete magnetic={magnetic}"),
            );
            assert!(linked_audio_intact(&f.studio, &f));
            let doc = f.studio.committed();
            let v = doc_view::item(doc, f.video).unwrap();
            let s = doc_view::item(doc, f.sound).unwrap();
            assert!(v.group.is_some(), "group stays on V");
            assert_eq!(v.group, s.group, "group stays together");

            select_ids(&mut f.studio, &[f.video]);
            f.studio.flush_commit();
            let before_menu = edit_state(&f.studio);
            f.studio.clip_action(&f.video.to_string(), "delete");
            assert_refused_unchanged(
                &f.studio,
                &before_menu,
                &format!("menu group delete magnetic={magnetic}"),
            );
            assert!(linked_audio_intact(&f.studio, &f));

            // Control: selecting the whole group deletes it together.
            select_ids(&mut f.studio, &[f.video, f.sound]);
            f.studio.flush_commit();
            let before_control = edit_state(&f.studio);
            f.studio.delete_selected();
            assert!(
                doc_view::item(f.studio.committed(), f.video).is_none()
                    && doc_view::item(f.studio.committed(), f.sound).is_none(),
                "selecting the whole group deletes it magnetic={magnetic}"
            );
            assert!(
                doc_view::item(f.studio.committed(), f.independent).is_some(),
                "C survives group deletion magnetic={magnetic}"
            );
            assert_eq!(f.studio.revision, before_control.revision + 1);
        }
    }

    #[test]
    fn r2b_transition_survives_locked_delete_refusal_and_control_delete() {
        for magnetic in [false, true] {
            let mut f = edit_fixture();
            copy_independent_as_old_clipboard(&mut f);
            let transition = f
                .studio
                .apply(Command::AddTransitionClip {
                    start: doc_view::tick(5.0),
                    len: Some(doc_view::len(1.0)),
                    package: "concat.cross-fade".to_owned(),
                    name: "Fade".to_owned(),
                    lane: None,
                })
                .expect("a real transition clip is added")
                .typed::<ItemId>()
                .expect("transition id");
            f.studio.flush_commit();
            let transition_before = doc_view::item(f.studio.committed(), transition)
                .expect("transition exists")
                .clone();
            f.studio.prefs.set_magnetic(magnetic);
            f.studio.toggle_lock(&f.sound_lane.to_string());
            f.studio.playhead = 3.0;
            f.studio.range_in = Some(1.0);
            f.studio.range_out = Some(6.0);
            select_ids(&mut f.studio, &[f.video]);
            f.studio.flush_commit();
            let before = edit_state(&f.studio);
            f.studio.delete_selected();
            assert_refused_unchanged(
                &f.studio,
                &before,
                &format!("transition guarded delete magnetic={magnetic}"),
            );
            assert!(linked_audio_intact(&f.studio, &f));
            assert_eq!(
                doc_view::item(f.studio.committed(), transition).cloned(),
                Some(transition_before.clone()),
                "the real transition stays unchanged after the refusal magnetic={magnetic}"
            );

            // Control: an unrelated unlocked clip still deletes normally
            // with the lock and transition present.
            f.studio.range_in = None;
            f.studio.range_out = None;
            select_ids(&mut f.studio, &[f.independent]);
            f.studio.flush_commit();
            let before_control = edit_state(&f.studio);
            f.studio.delete_selected();
            assert!(
                doc_view::item(f.studio.committed(), f.independent).is_none(),
                "control delete removes C magnetic={magnetic}"
            );
            assert!(linked_audio_intact(&f.studio, &f));
            assert_eq!(
                doc_view::item(f.studio.committed(), transition).cloned(),
                Some(transition_before),
                "the real transition stays through the control delete magnetic={magnetic}"
            );
            assert_eq!(f.studio.revision, before_control.revision + 1);
        }
    }

    // Compare the view, live session and the file separately. The second
    // command of a gesture may otherwise leave a copy only in the view.
    fn r2f_duplicate_and_reopen(from_menu: bool) {
        let mut f = edit_fixture();
        let source = f.video;
        let source_key = source.to_string();
        select_ids(&mut f.studio, &[source]);
        f.studio.flush_commit();
        let before = f.studio.session.as_ref().unwrap().document();
        let ids = |doc: &concat_doc::model::Model| {
            doc_view::items(doc)
                .into_iter()
                .map(|(id, _)| id)
                .collect::<Vec<_>>()
        };
        let old = ids(&before);
        if from_menu {
            f.studio.menu_target = Some(source_key.clone());
            f.studio.clip_action(&source_key, "duplicate");
        } else {
            f.studio.shortcut("duplicate");
        }
        let live = f.studio.session.as_ref().unwrap().document();
        let drawn_ids = ids(f.studio.doc());
        let cached_ids = ids(f.studio.committed());
        let live_ids = ids(&live);
        let selected = f.studio.selection.clone();
        let reopened = save_and_reopen_fixture(&mut f, "r2f-reopened");
        let disk = reopened.session.as_ref().unwrap().document();
        let disk_ids = ids(&disk);
        eprintln!(
            "R2F menu={from_menu} old={old:?} drawn={drawn_ids:?} cached={cached_ids:?} live={live_ids:?} saved={disk_ids:?} selected={selected:?}"
        );
        assert_eq!(drawn_ids, live_ids, "a copy visible only in the UI");
        assert_eq!(cached_ids, live_ids, "Studio and Session disagree");
        assert_eq!(disk_ids, live_ids, "saved and reopened ids");
        assert_eq!(live_ids.len(), old.len() + 1);
        assert!(old.iter().all(|id| live_ids.contains(id)));
        let copy = *live_ids.iter().find(|id| !old.contains(id)).unwrap();
        assert_eq!(selected, [copy.to_string()]);
        let item = doc_view::item(&live, copy).unwrap();
        assert_eq!(item.lane, f.video_lane);
        assert_eq!(doc_view::len_s(item), 10.0);
        assert_eq!(doc_view::item(&disk, copy), Some(item));
        for id in old {
            assert_eq!(doc_view::item(&live, id), doc_view::item(&before, id));
        }
        f.studio.undo();
        assert!(
            f.studio
                .session
                .as_ref()
                .unwrap()
                .document()
                .same_content(&before)
        );
        f.studio.redo();
        assert!(
            f.studio
                .session
                .as_ref()
                .unwrap()
                .document()
                .same_content(&live)
        );
    }

    #[test]
    fn r2f_shortcut_duplicate_survives_save_and_reopen() {
        r2f_duplicate_and_reopen(false);
    }

    #[test]
    fn r2f_menu_duplicate_survives_save_and_reopen() {
        r2f_duplicate_and_reopen(true);
    }

    #[test]
    fn r2f_duplicate_covers_detached_audio_title_and_mixed_selection() {
        let mut f = edit_fixture();
        let title = f
            .studio
            .apply(Command::AddTextClip {
                start: doc_view::tick(0.0),
                len: Some(doc_view::len(10.0)),
                lane: None,
                above: true,
                offset_y: None,
                title: None,
            })
            .expect("title is added")
            .typed::<ItemId>()
            .expect("title id");
        let title_lane = doc_view::item(f.studio.committed(), title)
            .expect("title clip")
            .lane;
        select_ids(&mut f.studio, &[f.video, f.sound, title, f.independent]);
        f.studio.flush_commit();
        let before = f.studio.session.as_ref().unwrap().document();
        let old_items: Vec<(ItemId, Item)> = doc_view::items(&before)
            .into_iter()
            .map(|(id, item)| (id, item.clone()))
            .collect();
        let title_before = doc_view::item(&before, title).unwrap().clone();
        f.studio.clip_action(&f.video.to_string(), "duplicate");
        let live = f.studio.session.as_ref().unwrap().document();
        let drawn_ids: Vec<ItemId> = doc_view::items(f.studio.doc())
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        let cached_ids: Vec<ItemId> = doc_view::items(f.studio.committed())
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        let live_ids: Vec<ItemId> = doc_view::items(&live)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(drawn_ids, live_ids, "drawn equals live");
        assert_eq!(cached_ids, live_ids, "cached equals live");
        let after_items: Vec<(ItemId, Item)> = doc_view::items(&live)
            .into_iter()
            .map(|(id, item)| (id, item.clone()))
            .collect();
        let added: Vec<(ItemId, Item)> = after_items
            .iter()
            .filter(|(id, _)| old_items.iter().all(|(old, _)| old != id))
            .cloned()
            .collect();
        assert_eq!(added.len(), 4, "one copy for each selected clip: {added:?}");
        for (id, item) in &old_items {
            assert_eq!(
                doc_view::item(&live, *id),
                Some(item),
                "original {id} is unchanged"
            );
        }
        assert!(linked_audio_intact(&f.studio, &f));
        let title_copy = added
            .iter()
            .find(|(_, item)| item.lane == title_lane)
            .expect("title copy");
        assert_eq!(
            doc_view::title(&title_copy.1),
            doc_view::title(&title_before),
            "title content is not rewritten"
        );
        assert_eq!(title_copy.1.name, title_before.name, "title name is kept");
        for (_, item) in added.iter().filter(|(_, item)| item.lane != title_lane) {
            assert_eq!(item.name, "interview.mov copy", "one suffix only");
        }
        assert_eq!(f.studio.selection.len(), 1);
        assert!(
            added
                .iter()
                .any(|(id, _)| f.studio.selection[0] == id.to_string())
        );
        f.studio.undo();
        assert!(
            f.studio
                .session
                .as_ref()
                .unwrap()
                .document()
                .same_content(&before)
        );
        f.studio.redo();
        assert!(
            f.studio
                .session
                .as_ref()
                .unwrap()
                .document()
                .same_content(&live)
        );
    }

    #[test]
    fn r2f_duplicate_menu_target_without_selection_copies_only_that_clip() {
        let mut f = edit_fixture();
        select_ids(&mut f.studio, &[]);
        f.studio.flush_commit();
        let before = f.studio.session.as_ref().unwrap().document();
        let source = doc_view::item(&before, f.independent).unwrap().clone();
        f.studio.menu_target = Some(f.independent.to_string());
        f.studio
            .clip_action(&f.independent.to_string(), "duplicate");
        let live = f.studio.session.as_ref().unwrap().document();
        let added: Vec<(ItemId, Item)> = doc_view::items(&live)
            .into_iter()
            .filter(|(id, _)| doc_view::item(&before, *id).is_none())
            .map(|(id, item)| (id, item.clone()))
            .collect();
        assert_eq!(added.len(), 1, "exactly one copy");
        assert_eq!(added[0].1.name, format!("{} copy", source.name));
        assert_eq!(f.studio.selection, vec![added[0].0.to_string()]);
        assert_eq!(
            doc_view::item(&live, f.independent),
            Some(&source),
            "the source is unchanged"
        );
        f.studio.undo();
        assert!(
            f.studio
                .session
                .as_ref()
                .unwrap()
                .document()
                .same_content(&before)
        );
    }

    #[test]
    fn r2f_duplicate_skips_locked_lane_and_keeps_fresh_group() {
        let mut f = edit_fixture();
        f.studio.toggle_lock(&f.sound_lane.to_string());
        select_ids(&mut f.studio, &[f.video, f.sound]);
        f.studio.flush_commit();
        let before = f.studio.session.as_ref().unwrap().document();
        f.studio.clip_action(&f.video.to_string(), "duplicate");
        let live = f.studio.session.as_ref().unwrap().document();
        let added: Vec<(ItemId, Item)> = doc_view::items(&live)
            .into_iter()
            .filter(|(id, _)| doc_view::item(&before, *id).is_none())
            .map(|(id, item)| (id, item.clone()))
            .collect();
        assert_eq!(added.len(), 1, "only the unlocked clip is copied");
        assert_eq!(added[0].1.lane, f.video_lane);
        assert_eq!(
            doc_view::item(&live, f.sound),
            doc_view::item(&before, f.sound),
            "locked S is untouched"
        );

        let mut f = edit_fixture();
        f.studio.apply(Command::GroupClips {
            items: vec![f.video, f.sound],
        });
        assert!(
            doc_view::item(f.studio.committed(), f.video)
                .unwrap()
                .group
                .is_some(),
            "fixture group is in place"
        );
        select_ids(&mut f.studio, &[f.video, f.sound]);
        f.studio.flush_commit();
        let before = f.studio.session.as_ref().unwrap().document();
        let originals = doc_view::items(&before)
            .into_iter()
            .filter(|(id, _item)| *id == f.video || *id == f.sound)
            .map(|(_, item)| item.clone())
            .collect::<Vec<_>>();
        let original_group = originals[0].group.clone().expect("a group");
        f.studio.clip_action(&f.video.to_string(), "duplicate");
        let live = f.studio.session.as_ref().unwrap().document();
        let added: Vec<Item> = doc_view::items(&live)
            .into_iter()
            .filter(|(id, _)| doc_view::item(&before, *id).is_none())
            .map(|(_, item)| item.clone())
            .collect();
        assert_eq!(added.len(), 2, "both group members are copied");
        for item in &added {
            assert_eq!(item.group.as_deref(), added[0].group.as_deref());
            assert!(item.group.is_some(), "copies keep a group of their own");
            assert_eq!(item.name, "interview.mov copy");
        }
        assert_ne!(added[0].group.as_deref(), Some(original_group.as_str()));
    }

    #[test]
    fn r2f_consecutive_duplicates_are_independent_steps() {
        let mut f = edit_fixture();
        select_ids(&mut f.studio, &[f.independent]);
        f.studio.flush_commit();
        let d0 = f.studio.session.as_ref().unwrap().document();
        f.studio.shortcut("duplicate");
        let d1 = f.studio.session.as_ref().unwrap().document();
        let copy1: ItemId = f.studio.selection[0].parse().expect("copy1 id");
        assert_eq!(
            doc_view::item(&d1, copy1).unwrap().name,
            "interview.mov copy"
        );
        f.studio.shortcut("duplicate");
        let d2 = f.studio.session.as_ref().unwrap().document();
        let copy2: ItemId = f.studio.selection[0].parse().expect("copy2 id");
        assert_eq!(
            doc_view::item(&d2, copy2).unwrap().name,
            "interview.mov copy copy"
        );
        assert_eq!(doc_view::items(&d1).len() + 1, doc_view::items(&d2).len());
        f.studio.undo();
        assert!(
            f.studio
                .session
                .as_ref()
                .unwrap()
                .document()
                .same_content(&d1)
        );
        f.studio.undo();
        assert!(
            f.studio
                .session
                .as_ref()
                .unwrap()
                .document()
                .same_content(&d0)
        );
        f.studio.redo();
        assert!(
            f.studio
                .session
                .as_ref()
                .unwrap()
                .document()
                .same_content(&d1)
        );
        f.studio.redo();
        assert!(
            f.studio
                .session
                .as_ref()
                .unwrap()
                .document()
                .same_content(&d2)
        );
    }

    #[test]
    fn r2f_plain_paste_still_works_after_duplicate_change() {
        let mut f = edit_fixture();
        select_ids(&mut f.studio, &[f.independent]);
        f.studio.copy_clips(None);
        assert_eq!(f.studio.clipboard.len(), 1);
        f.studio.flush_commit();
        let before = f.studio.session.as_ref().unwrap().document();
        let before_count = doc_view::items(&before).len();
        f.studio.paste_clips(Some(&f.independent.to_string()));
        let after = f.studio.session.as_ref().unwrap().document();
        assert_eq!(doc_view::items(&after).len(), before_count + 1);
        let added: Vec<ItemId> = doc_view::items(&after)
            .into_iter()
            .map(|(id, _)| id)
            .filter(|id| doc_view::item(&before, *id).is_none())
            .collect();
        assert_eq!(added.len(), 1);
        assert_eq!(f.studio.selection, vec![added[0].to_string()]);
        assert_eq!(
            doc_view::item(&after, added[0]).unwrap().name,
            "interview.mov copy"
        );
        f.studio.undo();
        assert!(
            f.studio
                .session
                .as_ref()
                .unwrap()
                .document()
                .same_content(&before)
        );
    }

    #[test]
    fn r2f_dragging_a_clip_away_and_back_to_its_origin_leaves_no_step() {
        let mut f = edit_fixture();
        let id = f.independent.to_string();
        select_ids(&mut f.studio, &[f.independent]);
        f.studio.flush_commit();
        let before = f.studio.session.as_ref().unwrap().document();
        let before_revision = f.studio.revision;
        let before_record = edit_state(&f.studio);
        f.studio.clip_pressed(&id, false, -1, 0.0, false);
        f.studio.clip_dragged(3.0, 0.0);
        f.studio.clip_dragged(-3.0, 0.0);
        f.studio.clip_released(false);
        let after = f.studio.session.as_ref().unwrap().document();
        assert!(
            after.same_content(&before),
            "drag back to origin restores content"
        );
        assert_eq!(
            f.studio.revision, before_revision,
            "drag back makes no edit step"
        );
        assert_eq!(f.studio.selection, before_record.selection);
    }

    #[test]
    fn l4_unlocked_linked_pair_cuts_once_and_undo_redo_restore_the_relation() {
        for (magnetic, target) in [(false, 0.0_f32), (false, 30.0), (true, 30.0)] {
            for direct_cut in [false, true] {
                let mut f = edit_fixture();
                f.studio.prefs.set_magnetic(magnetic);
                select_ids(&mut f.studio, &[f.video, f.sound]);
                f.studio.flush_commit();
                let original_doc = f.studio.session.as_ref().unwrap().document();
                let before_cut = edit_state(&f.studio);
                let original_v = doc_view::item(&original_doc, f.video).unwrap().clone();
                let original_s = doc_view::item(&original_doc, f.sound).unwrap().clone();

                f.studio.cut_selected_clips();
                let case_cut =
                    format!("L4 magnetic={magnetic} direct={direct_cut} target={target}");
                assert_eq!(
                    f.studio.revision,
                    before_cut.revision + 1,
                    "{case_cut}: one cut commit"
                );
                let cut_doc = f.studio.session.as_ref().unwrap().document();
                assert!(
                    doc_view::item(&cut_doc, f.video).is_none()
                        && doc_view::item(&cut_doc, f.sound).is_none(),
                    "{case_cut}: both original clips are cut"
                );
                assert!(
                    doc_view::item(&cut_doc, f.independent).is_some(),
                    "{case_cut}: C stays"
                );
                assert_eq!(f.studio.clipboard.len(), 2, "{case_cut}: both clips held");
                assert_eq!(
                    f.studio.toast.kind,
                    ToastKind::Done,
                    "{case_cut}: cut notice"
                );

                if !direct_cut {
                    f.studio.undo();
                    let undo_doc = f.studio.session.as_ref().unwrap().document();
                    assert!(
                        undo_doc.same_content(&original_doc),
                        "{case_cut}: one undo restores the cut pair"
                    );
                    let v_undo = doc_view::item(&undo_doc, f.video).unwrap();
                    let s_undo = doc_view::item(&undo_doc, f.sound).unwrap();
                    assert_eq!(v_undo, &original_v, "{case_cut}: undo restores V");
                    assert_eq!(s_undo, &original_s, "{case_cut}: undo restores S");
                    assert_eq!(
                        s_undo.link.as_ref().map(|link| link.to),
                        Some(f.video),
                        "{case_cut}: undo restores S -> V link"
                    );
                    f.studio.redo();
                    assert!(
                        f.studio
                            .session
                            .as_ref()
                            .unwrap()
                            .document()
                            .same_content(&cut_doc),
                        "{case_cut}: redo returns to the cut document"
                    );
                }

                // At zero, C still begins at 12 s only with the magnet off.
                // The tail at 30 s is free under either magnetic setting.
                f.studio.playhead = target;
                f.studio.flush_commit();
                let before_paste_doc = f.studio.session.as_ref().unwrap().document();
                let before_paste = edit_state(&f.studio);
                f.studio.paste_clips(None);
                let case = case_cut;
                assert_eq!(
                    f.studio.revision,
                    before_paste.revision + 1,
                    "{case}: paste is one commit"
                );
                let (pv_id, ps_id, pasted_doc) = audit_pasted_pair(
                    &f,
                    &original_doc,
                    &before_paste_doc,
                    f64::from(target),
                    &case,
                );
                assert!(
                    doc_view::item(&pasted_doc, f.video).is_none()
                        && doc_view::item(&pasted_doc, f.sound).is_none(),
                    "{case}: originals stay cut; copies carry new ids"
                );
                assert_eq!(
                    doc_view::item(&pasted_doc, f.independent),
                    doc_view::item(&before_paste_doc, f.independent),
                    "{case}: C unchanged by the paste"
                );

                // One undo takes back only the paste; a second undo puts
                // the cut relation back. One redo each replays them.
                f.studio.undo();
                assert!(
                    f.studio
                        .session
                        .as_ref()
                        .unwrap()
                        .document()
                        .same_content(&cut_doc),
                    "{case}: one undo removes only the paste"
                );
                f.studio.undo();
                assert!(
                    f.studio
                        .session
                        .as_ref()
                        .unwrap()
                        .document()
                        .same_content(&original_doc),
                    "{case}: second undo restores the pre-cut linked pair"
                );
                f.studio.redo();
                assert!(
                    f.studio
                        .session
                        .as_ref()
                        .unwrap()
                        .document()
                        .same_content(&cut_doc),
                    "{case}: first redo returns to the cut"
                );
                f.studio.redo();
                assert!(
                    f.studio
                        .session
                        .as_ref()
                        .unwrap()
                        .document()
                        .same_content(&pasted_doc),
                    "{case}: second redo returns to the pasted pair"
                );

                let reopened =
                    save_and_reopen_fixture(&mut f, &format!("reopen-{magnetic}-{direct_cut}"));
                assert!(
                    reopened
                        .session
                        .as_ref()
                        .unwrap()
                        .document()
                        .same_content(&pasted_doc),
                    "{case}: saved and reopened project keeps the pasted pair"
                );
                assert!(
                    doc_view::item(reopened.committed(), pv_id).is_some()
                        && doc_view::item(reopened.committed(), ps_id).is_some(),
                    "{case}: both pasted ids exist after reopening"
                );
                assert_eq!(
                    doc_view::item(reopened.committed(), f.independent),
                    doc_view::item(&cut_doc, f.independent),
                    "{case}: C survives save and reopen"
                );
            }
        }

        // An independent clip still cuts normally when nothing is locked.
        let mut f = edit_fixture();
        select_ids(&mut f.studio, &[f.independent]);
        f.studio.flush_commit();
        let before = edit_state(&f.studio);
        f.studio.cut_selected_clips();
        assert!(
            doc_view::item(f.studio.committed(), f.independent).is_none(),
            "L4 independent C cuts"
        );
        assert!(linked_audio_intact(&f.studio, &f), "L4 V and S stay");
        assert_eq!(f.studio.clipboard.len(), 1);
        assert_eq!(f.studio.revision, before.revision + 1);
        f.studio.undo();
        assert!(doc_view::item(f.studio.committed(), f.independent).is_some());
    }

    #[test]
    fn r2b_paste_into_another_project_rolls_back_scratch_and_retries_cleanly() {
        let mut f = edit_fixture();
        let source_doc = f.studio.session.as_ref().unwrap().document();
        select_ids(&mut f.studio, &[f.video, f.sound]);
        f.studio.copy_clips(None);
        assert_eq!(
            f.studio.clipboard.len(),
            2,
            "pair copied for another project"
        );

        let other_parent = f.root.join("other");
        let info = projects::create(
            other_parent.to_str().expect("other path"),
            "other",
            320,
            180,
            30,
            1,
            [0, 0, 0, 255],
        )
        .expect("other project");
        f.studio.open_project(info).expect("other project opens");
        if doc_view::lanes(f.studio.committed()).len() < 2 {
            f.studio
                .apply(Command::AddTrack { bottom: false })
                .expect("a second track for the pair");
        }
        f.studio.flush_commit();
        f.studio.playhead = 0.0;
        f.studio.selection.clear();
        let before = edit_state(&f.studio);
        let before_bin = doc_view::bin(f.studio.committed()).count();
        let before_items = doc_view::items(f.studio.committed()).len();
        let before_lanes = doc_view::lanes(f.studio.committed()).len();
        assert_eq!(
            f.studio.clipboard.len(),
            2,
            "clipboard survives opening a project"
        );

        f.studio.paste_clips_failing_at(None, 1);
        assert_refused_unchanged(&f.studio, &before, "cross-project injected failure");
        assert_eq!(
            doc_view::bin(f.studio.committed()).count(),
            before_bin,
            "failed paste leaves no temporary media in the bin"
        );
        assert_eq!(
            doc_view::items(f.studio.committed()).len(),
            before_items,
            "failed paste leaves no clip half-placed"
        );
        assert_eq!(
            doc_view::lanes(f.studio.committed()).len(),
            before_lanes,
            "failed paste creates no lane"
        );
        assert_eq!(
            f.studio.clipboard.len(),
            2,
            "failed paste keeps the clipboard"
        );
        assert!(
            f.studio.toast.message.contains("clip 2"),
            "the failure names the second clip: {}",
            f.studio.toast.message
        );

        assert!(f.studio.toast.up, "the error is still visible before retry");
        let failed_token = f.studio.toast.token;
        let retry_before_doc = f.studio.session.as_ref().unwrap().document();
        let retry_before_ids: Vec<ItemId> = doc_view::items(&retry_before_doc)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        f.studio.flush_commit();
        let retry_revision = f.studio.revision;
        f.studio.paste_clips(None);
        assert_eq!(
            f.studio.revision,
            retry_revision + 1,
            "retry pastes the whole pair in one commit"
        );
        let (pv, ps, after_doc) = audit_pasted_pair(
            &f,
            &source_doc,
            &retry_before_doc,
            0.0,
            "cross-project retry",
        );
        assert_eq!(
            doc_view::bin(&after_doc).count(),
            before_bin + 1,
            "the retry adds the file to the bin exactly once"
        );
        assert_eq!(
            doc_view::items(&after_doc).len(),
            before_items + 2,
            "the retry adds both pasted clips"
        );
        assert!(
            pv != ps && !retry_before_ids.contains(&pv) && !retry_before_ids.contains(&ps),
            "the retry allocates two fresh ids inside the destination project"
        );
        assert_ne!(
            f.studio.toast.token, failed_token,
            "a successful immediate retry must update the visible paste failure"
        );
        assert_ne!(
            f.studio.toast.kind,
            ToastKind::Failed,
            "the successful retry must not still present the paste error"
        );
    }

    #[test]
    fn r2b_tail_fast_path_and_single_clip_paste_still_work() {
        // Tail paste keeps the fast path for a copied pair already on the
        // timeline and pasted past every clip on both tracks.
        let mut f = edit_fixture();
        let source_doc = f.studio.session.as_ref().unwrap().document();
        select_ids(&mut f.studio, &[f.video, f.sound]);
        f.studio.copy_clips(None);
        assert_eq!(f.studio.clipboard.len(), 2);
        f.studio.playhead = 30.0;
        f.studio.flush_commit();
        let before_paste_doc = f.studio.session.as_ref().unwrap().document();
        let before_revision = f.studio.revision;
        let before_items = doc_view::items(&before_paste_doc).len();
        f.studio.paste_clips(None);
        assert_eq!(
            f.studio.revision,
            before_revision + 1,
            "tail paste is one commit"
        );
        let (_pv, _ps, after_doc) =
            audit_pasted_pair(&f, &source_doc, &before_paste_doc, 30.0, "tail fast path");
        assert_eq!(
            doc_view::items(&after_doc).len(),
            before_items + 2,
            "tail paste leaves the originals and adds two copies"
        );
        assert_eq!(
            f.studio.append_copies_runs, 0,
            "a clipboard with a linked clip bypasses AppendCopies"
        );
        assert!(
            linked_audio_intact(&f.studio, &f),
            "the original linked pair is untouched by a tail paste"
        );
        assert_eq!(
            doc_view::item(&after_doc, f.independent),
            doc_view::item(&before_paste_doc, f.independent),
            "tail paste leaves C alone"
        );

        // A single clip pasted after an anchor goes through the whole-copy
        // path and is one undo step.
        let mut f = edit_fixture();
        let source_doc = f.studio.session.as_ref().unwrap().document();
        select_ids(&mut f.studio, &[f.independent]);
        f.studio.copy_clips(None);
        assert_eq!(f.studio.clipboard.len(), 1);
        let before_paste_doc = f.studio.session.as_ref().unwrap().document();
        let before_revision = f.studio.revision;
        f.studio.paste_clips(Some(&f.independent.to_string()));
        assert_eq!(
            f.studio.revision,
            before_revision + 1,
            "single clip paste is one commit"
        );
        let after_doc = f.studio.session.as_ref().unwrap().document();
        let added: Vec<ItemId> = doc_view::items(&after_doc)
            .into_iter()
            .map(|(id, _)| id)
            .filter(|id| doc_view::item(&before_paste_doc, *id).is_none())
            .collect();
        assert_eq!(added.len(), 1, "single paste adds exactly one clip");
        assert_eq!(
            f.studio.selection,
            vec![added[0].to_string()],
            "single pasted clip is selected"
        );
        let source = doc_view::item(&source_doc, f.independent).unwrap();
        let copy = doc_view::item(&after_doc, added[0]).unwrap();
        assert_eq!(copy.lane, source.lane, "single copy stays on the row");
        assert!(
            (doc_view::start_s(copy) - 22.0).abs() < 1e-4,
            "single copy lands after the anchor at {:.3}",
            doc_view::start_s(copy)
        );
        assert!(
            (doc_view::len_s(copy) - doc_view::len_s(source)).abs() < 1e-4,
            "single copy keeps its length"
        );
        assert_eq!(
            doc_view::media_of(&after_doc, copy).map(|media| media.path.as_str()),
            doc_view::media_of(&source_doc, source).map(|media| media.path.as_str()),
            "single copy keeps its media"
        );
        assert_eq!(
            copy.sound.muted, source.sound.muted,
            "single copy keeps its mute state"
        );
        assert!(
            doc_view::item(&after_doc, f.independent).is_some(),
            "the anchored original remains"
        );
        f.studio.undo();
        assert!(
            f.studio
                .session
                .as_ref()
                .unwrap()
                .document()
                .same_content(&before_paste_doc),
            "one undo removes only the single copy"
        );
    }

    #[test]
    fn r2d_tail_paste_two_independent_clips_uses_append_copies_and_undo_redo() {
        let mut f = edit_fixture();
        let media = match &doc_view::item(f.studio.committed(), f.video)
            .expect("fixture V")
            .content
        {
            Content::Media(cut) => cut.media,
            other => panic!("fixture V is media: {other:?}"),
        };
        let lane = f.video_lane;
        let add = |studio: &mut Studio, start: f64| -> ItemId {
            studio
                .apply(Command::AddClip {
                    media,
                    lane,
                    start: doc_view::tick(start),
                    ripple: false,
                })
                .expect("independent clip placed")
                .typed::<ItemId>()
                .expect("independent clip id")
        };
        let first = add(&mut f.studio, 30.0);
        let second = add(&mut f.studio, 41.0);
        f.studio.flush_commit();
        select_ids(&mut f.studio, &[first, second]);
        f.studio.copy_clips(None);
        assert_eq!(f.studio.clipboard.len(), 2);
        assert!(
            f.studio
                .clipboard
                .iter()
                .all(|held| held.clip.link.is_none()
                    && held.clip.group.is_none()
                    && held.clip.lane == f.video_lane),
            "the clipboard holds two unlinked, ungrouped clips on their original lane"
        );

        f.studio.playhead = 60.0;
        f.studio.flush_commit();
        let before_doc = f.studio.session.as_ref().unwrap().document();
        let before_revision = f.studio.revision;
        let before_items = doc_view::items(&before_doc).len();
        let runs_before = f.studio.append_copies_runs;
        f.studio.paste_clips(None);

        assert_eq!(
            f.studio.append_copies_runs,
            runs_before + 1,
            "two independent clips at the tail actually execute AppendCopies"
        );
        assert_eq!(
            f.studio.revision,
            before_revision + 1,
            "tail fast-path paste is one commit"
        );
        let after_doc = f.studio.session.as_ref().unwrap().document();
        let added: Vec<ItemId> = doc_view::items(&after_doc)
            .into_iter()
            .map(|(id, _)| id)
            .filter(|id| doc_view::item(&before_doc, *id).is_none())
            .collect();
        assert_eq!(added.len(), 2, "both independent copies are added");
        assert_eq!(
            doc_view::items(&after_doc).len(),
            before_items + 2,
            "originals stay and two copies join them"
        );
        let selected: Vec<ItemId> = f
            .studio
            .selection
            .iter()
            .filter_map(|id| doc_view::parse(id))
            .collect();
        assert_eq!(selected.len(), 2);
        assert!(
            added.iter().all(|id| selected.contains(id)),
            "the two copies are selected"
        );
        let copies: Vec<(ItemId, Item)> = added
            .iter()
            .map(|id| (*id, doc_view::item(&after_doc, *id).unwrap().clone()))
            .collect();
        let mut starts: Vec<(f64, LaneId)> = copies
            .iter()
            .map(|(_, item)| (doc_view::start_s(item), item.lane))
            .collect();
        starts.sort_by(|a, b| a.0.total_cmp(&b.0));
        assert!(
            (starts[0].0 - 60.0).abs() < 1e-4 && (starts[1].0 - 71.0).abs() < 1e-4,
            "the copies keep their spacing at the tail: {starts:?}"
        );
        assert!(
            starts.iter().all(|(_, lane)| *lane == f.video_lane),
            "both copies land on their original lane"
        );
        assert_eq!(
            f.studio.toast.kind,
            ToastKind::Done,
            "tail paste shows success: {}",
            f.studio.toast.message
        );
        assert!(f.studio.toast.up);
        assert_eq!(f.studio.toast.topic, Some(crate::studio::ToastTopic::Paste));

        f.studio.undo();
        assert!(
            f.studio
                .session
                .as_ref()
                .unwrap()
                .document()
                .same_content(&before_doc),
            "one undo removes both fast-path copies"
        );
        assert!(
            added
                .iter()
                .all(|id| doc_view::item(f.studio.committed(), *id).is_none())
        );
        f.studio.redo();
        assert!(
            f.studio
                .session
                .as_ref()
                .unwrap()
                .document()
                .same_content(&after_doc),
            "one redo puts both fast-path copies back"
        );
        assert_eq!(
            f.studio.append_copies_runs,
            runs_before + 1,
            "undo and redo do not run a new paste"
        );
        assert!(linked_audio_intact(&f.studio, &f));
    }

    // Use the same Studio commands as the UI. Fixture A spans 22 seconds.
    // B is a fresh timeline with its own 10-second clip, not a second host.
    fn r2h_add_b(f: &mut EditFixture) -> ItemId {
        let source = doc_view::item(f.studio.committed(), f.video).unwrap();
        let media = doc_view::media_id(source).unwrap();
        assert!(
            f.studio
                .apply_timeline_change(Command::AddTimeline)
                .is_committed()
        );
        assert!(f.studio.selection.is_empty());
        assert_eq!((f.studio.range_in, f.studio.range_out), (None, None));
        assert_eq!(f.studio.playhead, 0.0);
        let lane = doc_view::lanes(f.studio.committed())[0];
        f.studio
            .apply(Command::AddClip {
                media,
                lane,
                start: doc_view::tick(0.0),
                ripple: false,
            })
            .expect("B clip")
            .typed::<ItemId>()
            .expect("B id")
    }

    fn r2h_mark(s: &mut Studio, clip: ItemId, left: f32, right: f32, at: f32) {
        s.range_clear();
        s.playhead = left;
        s.range_mark_in();
        s.playhead = right;
        s.range_mark_out();
        s.playhead = at;
        select_ids(s, &[clip]);
        s.flush_commit();
        assert_eq!(s.valid_range_bounds(), Some((left, right)));
    }

    #[test]
    fn r2h_round_trip_preserves_two_selections_marks_and_playheads() {
        let mut f = edit_fixture();
        let a = doc_view::showing(f.studio.committed()).unwrap();
        r2h_mark(&mut f.studio, f.independent, 2.0, 16.0, 14.0);
        let clip_b = r2h_add_b(&mut f);
        let b = doc_view::showing(f.studio.committed()).unwrap();
        assert_ne!(a, b);
        r2h_mark(&mut f.studio, clip_b, 1.0, 7.0, 4.0);
        for _ in 0..3 {
            for (seq, clip, left, right, at) in [
                (a, f.independent, 2.0, 16.0, 14.0),
                (b, clip_b, 1.0, 7.0, 4.0),
            ] {
                assert!(f.studio.switch_timeline(seq));
                eprintln!(
                    "R2H seq={seq:?} selection={:?} range={:?} playhead={}",
                    f.studio.selection,
                    f.studio.valid_range_bounds(),
                    f.studio.playhead
                );
                assert_eq!(doc_view::showing(f.studio.committed()), Some(seq));
                assert_eq!(f.studio.selection, [clip.to_string()]);
                assert_eq!(f.studio.valid_range_bounds(), Some((left, right)));
                assert_eq!(f.studio.playhead, at);
            }
        }
        // No view-only undo steps: undo the actual AddClip, then redo it.
        f.studio.undo();
        assert!(doc_view::item(f.studio.committed(), clip_b).is_none());
        assert!(f.studio.selection.is_empty());
        assert_eq!(f.studio.playhead, 0.0);
        assert!(f.studio.valid_range_bounds().is_none());
        f.studio.redo();
        assert!(doc_view::item(f.studio.committed(), clip_b).is_some());
        assert!(f.studio.switch_timeline(a));
        assert_eq!(f.studio.valid_range_bounds(), Some((2.0, 16.0)));
    }

    fn r2j_pending_confirmation() -> EditFixture {
        use crate::panes::{Msg, export::ExportMsg};
        let mut f = edit_fixture();
        f.studio.export.folder = f.root.to_string_lossy().into_owned();
        f.studio.export.name = "original".into();
        r2h_mark(&mut f.studio, f.video, 2.0, 8.0, 3.0);
        std::fs::write(f.root.join("original.mp4"), b"keep-original").unwrap();
        std::fs::write(f.root.join("other.mp4"), b"keep-other").unwrap();
        f.studio.handle(Msg::Export(ExportMsg::Open));
        f.studio.handle(Msg::Export(ExportMsg::Start));
        assert!(matches!(
            f.studio.confirm.as_ref(),
            Some(crate::studio::Confirm::ReplaceExport { path, .. }) if path.ends_with("original.mp4")
        ));
        assert!(!f.studio.host.exporter.is_busy());
        f
    }

    // Hold the slot, so a stale consent can never start a real export.
    // If it reaches the slot its busy error tells us the check was missed.
    fn r2j_accept(f: &mut EditFixture) -> bool {
        let reservation = f.studio.host.exporter.begin().expect("reserve slot");
        let busy = f.studio.host.exporter.begin().err().expect("slot in use");
        f.studio.export.message.clear();
        f.studio.confirm_accepted();
        let reached = f.studio.export.message == busy;
        eprintln!(
            "R2J reached job slot={reached} message={:?}",
            f.studio.export.message
        );
        drop(reservation);
        assert_eq!(
            std::fs::read(f.root.join("original.mp4")).unwrap(),
            b"keep-original"
        );
        assert_eq!(
            std::fs::read(f.root.join("other.mp4")).unwrap(),
            b"keep-other"
        );
        reached
    }

    #[test]
    fn r2j_current_confirmation_reaches_the_job_slot() {
        let mut f = r2j_pending_confirmation();
        assert!(r2j_accept(&mut f));
        assert!(f.studio.confirm.is_none());
    }

    #[test]
    fn r2j_confirming_one_path_cannot_replace_another() {
        use crate::panes::{Msg, export::ExportMsg};
        let mut f = r2j_pending_confirmation();
        f.studio
            .handle(Msg::Export(ExportMsg::NameEdited("other".into())));
        assert!(
            !r2j_accept(&mut f),
            "an answer for original.mp4 reached the job slot for other.mp4"
        );
    }

    #[test]
    fn r2j_a_closed_sheet_cannot_reuse_an_old_confirmation() {
        use crate::panes::{Msg, export::ExportMsg};
        let mut f = r2j_pending_confirmation();
        f.studio.handle(Msg::Export(ExportMsg::Close));
        assert!(!f.studio.export.open);
        f.studio.handle(Msg::Export(ExportMsg::Open));
        assert!(
            !r2j_accept(&mut f),
            "a reopened sheet accepted the previous answer"
        );
    }

    #[test]
    fn r2j_a_changed_range_needs_its_own_confirmation() {
        let mut f = r2j_pending_confirmation();
        r2h_mark(&mut f.studio, f.video, 1.0, 5.0, 3.0);
        assert!(
            !r2j_accept(&mut f),
            "a different effective range reached the job slot"
        );
    }

    fn r2j_open_second_project_with_item(f: &mut EditFixture) -> PathBuf {
        let path = f.root.join("second-project");
        let info = projects::create(
            path.to_str().expect("second project path"),
            "second",
            320,
            180,
            30,
            1,
            [0, 0, 0, 255],
        )
        .expect("second project");
        f.studio.open_project(info).expect("second opens");
        let media = Media {
            path: "/media/second.mov".to_owned(),
            name: "second.mov".to_owned(),
            size: Size::new(1920, 1080),
            kind: MediaKind::Video,
            length: Some(doc_view::len(10.0)),
            has_sound: false,
            ..Media::default()
        };
        let media_id = f
            .studio
            .apply(Command::AddMedia { media })
            .expect("second media")
            .typed::<MediaId>()
            .expect("media id");
        let lane = doc_view::lanes(f.studio.committed())[0];
        f.studio
            .apply(Command::AddClip {
                media: media_id,
                lane,
                start: doc_view::tick(0.0),
                ripple: false,
            })
            .expect("second clip");
        f.studio.flush_commit();
        path
    }

    fn r2j_accept_ticket(f: &mut EditFixture, ticket: crate::studio::ReplaceExportTicket) -> bool {
        let reservation = f.studio.host.exporter.begin().expect("reserve slot");
        let busy = f.studio.host.exporter.begin().err().expect("slot in use");
        f.studio.export.message.clear();
        f.studio.handle(crate::panes::Msg::Export(
            crate::panes::export::ExportMsg::OverwriteConfirmed(ticket),
        ));
        let reached = f.studio.export.message == busy;
        eprintln!(
            "R2J stale ticket reached job slot={reached} message={:?}",
            f.studio.export.message
        );
        drop(reservation);
        reached
    }

    fn r2k_ticket(f: &EditFixture) -> crate::studio::ReplaceExportTicket {
        match f.studio.confirm.as_ref() {
            Some(crate::studio::Confirm::ReplaceExport { ticket, .. }) => ticket.clone(),
            _ => panic!("expected replace confirmation"),
        }
    }

    #[test]
    fn r2k_a_consumed_confirmation_cannot_be_delivered_twice() {
        let mut f = r2j_pending_confirmation();
        let old = r2k_ticket(&f);
        assert!(
            r2j_accept(&mut f),
            "the first answer must reach the reserved slot"
        );
        assert!(f.studio.confirm.is_none());
        assert!(
            !r2j_accept_ticket(&mut f, old),
            "consumed answer reached the slot again"
        );
    }

    #[test]
    fn r2k_a_dismissed_confirmation_cannot_arrive_late() {
        let mut f = r2j_pending_confirmation();
        let old = r2k_ticket(&f);
        // Mirrors the window's dismissal at this revision.
        f.studio.confirm = None;
        assert!(
            !r2j_accept_ticket(&mut f, old),
            "cancelled answer reached the slot"
        );
    }

    #[test]
    fn r2k_same_target_new_question_rejects_the_previous_answer() {
        use crate::panes::{Msg, export::ExportMsg};
        let mut f = r2j_pending_confirmation();
        let old = r2k_ticket(&f);
        f.studio.confirm = None;
        f.studio.handle(Msg::Export(ExportMsg::Start));
        let fresh = r2k_ticket(&f);
        assert!(
            !r2j_accept_ticket(&mut f, old),
            "an older identical prompt was still usable"
        );
        assert_eq!(r2k_ticket(&f), fresh, "keep the new question");
        assert!(r2j_accept(&mut f), "the new answer still works");
    }

    #[derive(Debug, PartialEq)]
    struct R2mPaneSnapshot {
        open: bool,
        phase: crate::ui::ExportPhase,
        progress: f32,
        stage: String,
        message: String,
        written: String,
        batch: bool,
        folder: String,
        name: String,
        kind: crate::panes::export::ExportKind,
        confirm: Option<crate::studio::Confirm>,
        replace_consent: Option<crate::studio::ReplaceExportTicket>,
        private: crate::panes::export::R2mPrivateSnapshot,
    }

    fn r2m_snapshot(f: &EditFixture) -> R2mPaneSnapshot {
        let export = &f.studio.export;
        R2mPaneSnapshot {
            open: export.open,
            phase: export.phase,
            progress: export.progress,
            stage: export.stage.clone(),
            message: export.message.clone(),
            written: export.written.clone(),
            batch: export.batch,
            folder: export.folder.clone(),
            name: export.name.clone(),
            kind: export.kind,
            confirm: f.studio.confirm.clone(),
            replace_consent: f.studio.replace_consent.clone(),
            private: export.r2m_test_private_snapshot(),
        }
    }

    enum R2mStaleReply {
        Ticket(crate::studio::ReplaceExportTicket),
        Ticketless,
    }

    /// Recreate one of the stale-answer situations on a fresh fixture: a
    /// ticket whose one-time answer was already consumed, a question that
    /// was dismissed, an answer whose form/target went stale, or the
    /// ticketless legacy message.
    fn r2m_stale_answer(f: &mut EditFixture, kind: &str) -> R2mStaleReply {
        let old = r2k_ticket(f);
        match kind {
            "consumed" => {
                assert!(
                    r2j_accept(f),
                    "consumed fixture must deliver its one-time answer once"
                );
                R2mStaleReply::Ticket(old)
            }
            "dismissed" => {
                f.studio.confirm = None;
                R2mStaleReply::Ticket(old)
            }
            "expired" => {
                // The target/name changed after the question was asked; the
                // old ticket no longer matches the form it would replace.
                f.studio.handle(crate::panes::Msg::Export(
                    crate::panes::export::ExportMsg::NameEdited("other".into()),
                ));
                f.studio.confirm = None;
                R2mStaleReply::Ticket(old)
            }
            "no-ticket" => {
                f.studio.confirm = None;
                R2mStaleReply::Ticketless
            }
            other => panic!("unknown stale answer kind {other}"),
        }
    }

    fn r2m_record_targets(f: &EditFixture) -> (Vec<u8>, Vec<u8>, String) {
        (
            std::fs::read(f.root.join("original.mp4")).unwrap(),
            std::fs::read(f.root.join("other.mp4")).unwrap(),
            concat_doc::file::write(&f.studio.session.as_ref().unwrap().document()),
        )
    }

    fn r2m_assert_targets_untouched(
        f: &EditFixture,
        before: &(Vec<u8>, Vec<u8>, String),
        label: &str,
    ) {
        let (original, other, document) = r2m_record_targets(f);
        assert_eq!(original, before.0, "{label}: original.mp4 was written");
        assert_eq!(other, before.1, "{label}: other.mp4 was written");
        assert_eq!(document, before.2, "{label}: live document changed");
    }

    #[test]
    fn r2m_stale_answers_do_not_touch_a_running_single_export() {
        use crate::panes::{Msg, export::ExportMsg};
        use crate::ui::ExportPhase;
        for kind in ["consumed", "dismissed", "expired", "no-ticket"] {
            let mut f = r2j_pending_confirmation();
            let reply = r2m_stale_answer(&mut f, kind);
            let targets = r2m_record_targets(&f);
            // Hold the job slot while the new task is marked running: any
            // stale answer that reaches `begin` must report the slot busy
            // instead of preserving the running progress/target/message.
            let reservation = f.studio.host.exporter.begin().expect("reserve slot");
            let busy = f.studio.host.exporter.begin().err().expect("slot in use");
            f.studio.export.open = true;
            f.studio.export.batch = false;
            f.studio.export.phase = ExportPhase::Running;
            f.studio.export.progress = 0.4375;
            f.studio.export.stage = "R2M 单任务编码中".into();
            f.studio.export.message = "R2M 单任务进行中".into();
            f.studio.export.written = f
                .root
                .join("running-single.mp4")
                .to_string_lossy()
                .into_owned();
            let before = r2m_snapshot(&f);
            match reply {
                R2mStaleReply::Ticket(ticket) => f
                    .studio
                    .handle(Msg::Export(ExportMsg::OverwriteConfirmed(ticket))),
                R2mStaleReply::Ticketless => f.studio.handle(Msg::Export(ExportMsg::Overwrite)),
            }
            assert_eq!(
                r2m_snapshot(&f),
                before,
                "{kind}: stale answer changed a running single export"
            );
            assert_eq!(f.studio.export.phase, ExportPhase::Running, "{kind}");
            assert_eq!(f.studio.export.progress, 0.4375, "{kind}");
            assert_eq!(
                f.studio
                    .host
                    .exporter
                    .begin()
                    .err()
                    .expect("slot stays held"),
                busy,
                "{kind}: stale answer replaced the held job slot"
            );
            r2m_assert_targets_untouched(&f, &targets, kind);
            drop(reservation);
            assert!(
                !f.studio.host.exporter.is_busy(),
                "{kind}: stale answer leaked/replaced the job slot"
            );
        }
    }

    #[test]
    fn r2m_stale_answers_do_not_touch_a_running_batch_export() {
        use crate::panes::{Msg, export::ExportMsg};
        use crate::ui::ExportPhase;
        for kind in ["consumed", "dismissed", "expired", "no-ticket"] {
            let mut f = r2j_pending_confirmation();
            let reply = r2m_stale_answer(&mut f, kind);
            let targets = r2m_record_targets(&f);
            let reservation = f.studio.host.exporter.begin().expect("reserve slot");
            let busy = f.studio.host.exporter.begin().err().expect("slot in use");
            f.studio.export.open = true;
            f.studio.export.folder = f.root.to_string_lossy().into_owned();
            f.studio.export.name = "original".into();
            let mut pane = std::mem::take(&mut f.studio.export);
            pane.r2m_test_mark_batch_running(&f.studio);
            f.studio.export = pane;
            assert!(f.studio.export.batch);
            assert_eq!(f.studio.export.phase, ExportPhase::Running);
            let before = r2m_snapshot(&f);
            match reply {
                R2mStaleReply::Ticket(ticket) => f
                    .studio
                    .handle(Msg::Export(ExportMsg::OverwriteConfirmed(ticket))),
                R2mStaleReply::Ticketless => f.studio.handle(Msg::Export(ExportMsg::Overwrite)),
            }
            assert_eq!(
                r2m_snapshot(&f),
                before,
                "{kind}: stale answer changed a running batch export"
            );
            assert_eq!(f.studio.export.phase, ExportPhase::Running, "{kind}");
            assert!(f.studio.export.batch, "{kind}");
            assert_eq!(
                f.studio
                    .host
                    .exporter
                    .begin()
                    .err()
                    .expect("slot stays held"),
                busy,
                "{kind}: stale answer replaced the held batch job slot"
            );
            r2m_assert_targets_untouched(&f, &targets, kind);
            drop(reservation);
            assert!(
                !f.studio.host.exporter.is_busy(),
                "{kind}: stale answer leaked/replaced the batch job slot"
            );
        }
    }

    #[test]
    fn r2m_stale_answers_keep_a_current_replace_question_and_its_answer() {
        use crate::panes::{Msg, export::ExportMsg};
        let mut f = r2j_pending_confirmation();
        let old = r2k_ticket(&f);
        f.studio.confirm = None;
        f.studio.handle(Msg::Export(ExportMsg::Start));
        let fresh = r2k_ticket(&f);
        assert_ne!(old.question, fresh.question);
        assert_ne!(old, fresh);
        let before = r2m_snapshot(&f);
        let targets = r2m_record_targets(&f);

        f.studio
            .handle(Msg::Export(ExportMsg::OverwriteConfirmed(old.clone())));
        assert_eq!(
            r2m_snapshot(&f),
            before,
            "an expired answer changed the state behind the current question"
        );
        assert_eq!(
            r2k_ticket(&f),
            fresh,
            "an expired answer swallowed the current question"
        );

        f.studio.handle(Msg::Export(ExportMsg::Overwrite));
        assert_eq!(
            r2m_snapshot(&f),
            before,
            "a ticketless answer changed the state behind the current question"
        );
        assert_eq!(
            r2k_ticket(&f),
            fresh,
            "a ticketless answer swallowed the current question"
        );
        r2m_assert_targets_untouched(&f, &targets, "pending question");

        assert!(
            r2j_accept(&mut f),
            "the current question's answer must still reach the job slot"
        );
        assert!(f.studio.confirm.is_none());
        r2m_assert_targets_untouched(&f, &targets, "accepted current question");
    }

    #[test]
    fn r2m_an_invalid_current_form_still_prompts_to_confirm_again() {
        use crate::panes::{Msg, export::ExportMsg};
        use crate::ui::ExportPhase;
        let mut f = r2j_pending_confirmation();
        let old = r2k_ticket(&f);
        f.studio.confirm = None;
        f.studio
            .handle(Msg::Export(ExportMsg::NameEdited("other".into())));
        let targets = r2m_record_targets(&f);

        f.studio
            .handle(Msg::Export(ExportMsg::OverwriteConfirmed(old)));
        assert_eq!(f.studio.export.phase, ExportPhase::Failed);
        assert_eq!(
            f.studio.export.message,
            crate::i18n::t("export.timelineChangedConfirm")
        );
        assert!(f.studio.confirm.is_none());
        assert!(!f.studio.host.exporter.is_busy());
        r2m_assert_targets_untouched(&f, &targets, "expired ticket, no current question");

        f.studio.export.phase = ExportPhase::Idle;
        f.studio.export.message.clear();
        f.studio.handle(Msg::Export(ExportMsg::Overwrite));
        assert_eq!(f.studio.export.phase, ExportPhase::Failed);
        assert_eq!(
            f.studio.export.message,
            crate::i18n::t("export.timelineChangedConfirm")
        );
        assert!(f.studio.confirm.is_none());
        assert!(!f.studio.host.exporter.is_busy());
        r2m_assert_targets_untouched(&f, &targets, "ticketless answer, no current question");
    }

    #[test]
    fn r2j_old_project_confirmation_cannot_replace_same_id_timeline_in_new_project() {
        use crate::panes::{Msg, export::ExportMsg};
        let mut f = r2j_pending_confirmation();
        let a = doc_view::showing(f.studio.committed()).unwrap();
        let Some(crate::studio::Confirm::ReplaceExport { ticket, .. }) = f.studio.confirm.take()
        else {
            panic!("fixture has a replace confirmation");
        };
        let second_path = r2j_open_second_project_with_item(&mut f);
        let b = doc_view::showing(f.studio.committed()).unwrap();
        assert_eq!(a, b, "two projects can share the same timeline id");
        assert!(
            f.studio.confirm.is_none(),
            "switching project drops the old confirmation"
        );
        let old_ticket_path = ticket.path.clone();
        let second_out = second_path.join("original.mp4");
        std::fs::write(&second_out, b"keep-second").unwrap();
        // State callback: a delayed answer from the old project's dialog
        // arrives after the new project is open. A real modal dialog is torn
        // down by the project switch, so this out-of-order delivery is tested
        // directly rather than claimed as a clickable UI path.
        assert!(
            !r2j_accept_ticket(&mut f, ticket),
            "old project A ticket for {old_ticket_path} reached the new project's job slot"
        );
        assert_eq!(std::fs::read(second_out.as_path()).unwrap(), b"keep-second");
        assert_eq!(
            std::fs::read(f.root.join("original.mp4")).unwrap(),
            b"keep-original"
        );
        // Submitting the new project again asks afresh rather than reusing
        // the old confirmation.
        f.studio.export.folder = second_path.to_string_lossy().into_owned();
        f.studio.export.name = "original".into();
        f.studio.handle(Msg::Export(ExportMsg::Open));
        f.studio.handle(Msg::Export(ExportMsg::Start));
        assert!(matches!(
            f.studio.confirm.as_ref(),
            Some(crate::studio::Confirm::ReplaceExport { path, .. })
                if path.ends_with("original.mp4")
        ));
        assert!(!f.studio.host.exporter.is_busy());
    }

    #[test]
    fn r2j_late_folder_choice_from_old_sheet_does_not_change_new_project_preference() {
        use crate::panes::{Msg, export::ExportMsg};
        let mut f = edit_fixture();
        let first_project = f.studio.session.as_ref().unwrap().path().to_owned();
        f.studio.export.folder = f.root.to_string_lossy().into_owned();
        f.studio.handle(Msg::Export(ExportMsg::Open));
        let (old_open, old_form) = f.studio.export.folder_choice_token();
        let _second_project_path = r2j_open_second_project_with_item(&mut f);
        let second_project = f.studio.session.as_ref().unwrap().path().to_owned();
        assert_ne!(first_project, second_project);
        f.studio.handle(Msg::Export(ExportMsg::Open));
        let folder_before = f.studio.export.folder.clone();
        let prefs_before = f.studio.prefs.export_folders.clone();
        // Simulate the picker callback from project A's old sheet arriving
        // now (the real dialog is asynchronous; the current sheet in B stays
        // untouched and no preference for B is recorded).
        f.studio.handle(Msg::Export(ExportMsg::FolderChosen {
            folder: f.root.join("stale-pick").to_string_lossy().into_owned(),
            open: old_open,
            form: old_form,
            project: Some(first_project.clone()),
        }));
        assert_eq!(f.studio.export.folder, folder_before);
        assert_eq!(f.studio.prefs.export_folders, prefs_before);
        assert!(!f.studio.prefs.export_folders.contains_key(&second_project));

        // A choice carrying this sheet's own token is still applied.
        let chosen = f.root.join("fresh-destination");
        std::fs::create_dir_all(&chosen).unwrap();
        let (open, form) = f.studio.export.folder_choice_token();
        f.studio.handle(Msg::Export(ExportMsg::FolderChosen {
            folder: chosen.to_string_lossy().into_owned(),
            open,
            form,
            project: Some(second_project.clone()),
        }));
        assert_eq!(f.studio.export.folder, chosen.to_string_lossy());
        assert_eq!(
            f.studio
                .prefs
                .export_folders
                .get(&second_project)
                .map(String::as_str),
            Some(chosen.to_string_lossy().as_ref())
        );
    }

    #[test]
    fn r2j_switch_consume_prompt_then_old_answer_cannot_write() {
        use crate::panes::{Msg, export::ExportMsg};
        let mut f = r2j_pending_confirmation();
        let a = doc_view::showing(f.studio.committed()).unwrap();
        let clip_b = r2h_add_b(&mut f);
        let b = doc_view::showing(f.studio.committed()).unwrap();
        r2h_mark(&mut f.studio, clip_b, 1.0, 5.0, 3.0);
        // Switch away and back first, so the old confirmation might look
        // identical by path/range/sequence except for its form generation.
        assert!(f.studio.switch_timeline(a));
        assert!(f.studio.switch_timeline(b));
        // Consume the one-time timeline-changed prompt with Start. This must
        // not create a write or silently accept the old confirmation.
        f.studio.handle(Msg::Export(ExportMsg::Start));
        assert_eq!(
            f.studio.export.message,
            crate::i18n::t("export.timelineChangedConfirm")
        );
        assert!(!f.studio.host.exporter.is_busy());
        // Now deliver the old answer. It is refused, and a fresh Start still
        // works for the new timeline.
        assert!(
            !r2j_accept(&mut f),
            "an old confirmation answered after consuming the switch prompt reached the slot"
        );
        f.studio.handle(Msg::Export(ExportMsg::Start));
        assert!(matches!(
            f.studio.confirm.as_ref(),
            Some(crate::studio::Confirm::ReplaceExport { path, .. }) if path.ends_with("original.mp4")
        ));
        assert!(
            r2j_accept(&mut f),
            "a fresh confirmation for the current timeline is still retryable"
        );
    }

    #[test]
    fn r2j_round_trip_switch_invalidates_old_confirmation_even_with_same_form_values() {
        use crate::panes::{Msg, export::ExportMsg};
        let mut f = r2j_pending_confirmation();
        let a = doc_view::showing(f.studio.committed()).unwrap();
        let _clip_b = r2h_add_b(&mut f);
        assert!(f.studio.switch_timeline(a));
        assert_eq!(f.studio.valid_range_bounds(), Some((2.0, 8.0)));
        f.studio.handle(Msg::Export(ExportMsg::Start));
        assert_eq!(
            f.studio.export.message,
            crate::i18n::t("export.timelineChangedConfirm")
        );
        assert!(!r2j_accept(&mut f));
    }

    #[test]
    fn r2j_changed_kind_or_batch_needs_its_own_confirmation() {
        use crate::panes::{Msg, export::ExportMsg};
        let mut f = r2j_pending_confirmation();
        f.studio.handle(Msg::Export(ExportMsg::KindChanged(1)));
        assert!(
            !r2j_accept(&mut f),
            "audio kind inherited a video confirmation"
        );

        let mut g = r2j_pending_confirmation();
        g.studio.handle(Msg::Export(ExportMsg::BatchToggled(true)));
        assert!(
            !r2j_accept(&mut g),
            "batch mode inherited a single-file confirmation"
        );
    }

    #[test]
    fn r2j_batch_items_keep_submitted_project_directory_across_project_switch() {
        let mut f = edit_fixture();
        f.studio.export.folder = f.root.to_string_lossy().into_owned();
        let a = doc_view::showing(f.studio.committed()).unwrap();
        let _clip_b = r2h_add_b(&mut f);
        let original_project = f.studio.session.as_ref().unwrap().path().to_owned();
        let items = f
            .studio
            .export
            .batch_items(&f.studio)
            .expect("batch queue items");
        assert_eq!(items.len(), 2);
        for item in &items {
            assert_eq!(item.project_dir, original_project);
            assert_eq!(doc_view::showing(&item.document), Some(item.sequence));
        }
        let second_path = r2j_open_second_project_with_item(&mut f);
        let live_project = f.studio.session.as_ref().unwrap().path().to_owned();
        assert_ne!(original_project, live_project);
        assert_eq!(
            f.studio
                .export
                .project_dir_for_export(Some(&items[0]), &f.studio),
            Some(original_project.clone()),
            "a queued batch item keeps its submitted project folder"
        );
        assert_eq!(
            f.studio.export.project_dir_for_export(None, &f.studio),
            Some(live_project),
            "a new single export uses the live project"
        );
        let _ = (a, second_path);
    }

    fn r2j_duration_clip(studio: &mut Studio, name: &str, seconds: f64) -> ItemId {
        let media = Media {
            path: format!("/media/{name}.mov"),
            name: format!("{name}.mov"),
            size: Size::new(1920, 1080),
            kind: MediaKind::Video,
            length: Some(doc_view::len(seconds)),
            has_sound: false,
            ..Media::default()
        };
        let media_id = studio
            .apply(Command::AddMedia { media })
            .expect("duration media")
            .typed::<MediaId>()
            .expect("duration media id");
        let lane = doc_view::lanes(studio.committed())[0];
        let clip = studio
            .apply(Command::AddClip {
                media: media_id,
                lane,
                start: doc_view::tick(0.0),
                ripple: false,
            })
            .expect("duration clip")
            .typed::<ItemId>()
            .expect("duration clip id");
        studio.flush_commit();
        clip
    }

    #[test]
    fn r2j_range_chips_separate_whole_timeline_from_output_duration() {
        use crate::panes::{Msg, export::ExportMsg};
        let mut f = edit_fixture();
        let path = f.root.join("duration-project");
        let info = projects::create(
            path.to_str().expect("duration project path"),
            "duration",
            320,
            180,
            30,
            1,
            [0, 0, 0, 255],
        )
        .expect("duration project");
        f.studio.open_project(info).expect("duration project opens");

        // A: a 60 s timeline with an explicit 10–30 s selection. The range
        // chip and the summary report the 20 s that will be written, while
        // the whole-timeline choice keeps advertising the timeline's 1:00.
        let a = r2j_duration_clip(&mut f.studio, "a60", 60.0);
        r2h_mark(&mut f.studio, a, 10.0, 30.0, 15.0);
        f.studio.handle(Msg::Export(ExportMsg::Open));
        let a_range = f.studio.export.data(&f.studio);
        assert!(a_range.range_available && a_range.range_only);
        assert_eq!(a_range.duration, "0:20", "A range output duration");
        assert_eq!(
            a_range.timeline_duration, "1:00",
            "A whole timeline duration"
        );
        let a_range_size = a_range.size_chosen.clone();

        f.studio.handle(Msg::Export(ExportMsg::RangeOnly(false)));
        f.studio.sync_export_timeline();
        let a_whole = f.studio.export.data(&f.studio);
        assert!(!a_whole.range_only);
        assert_eq!(a_whole.duration, "1:00", "A whole output duration");
        assert_eq!(
            a_whole.timeline_duration, "1:00",
            "A whole timeline duration"
        );
        assert_ne!(
            a_range_size, a_whole.size_chosen,
            "estimate follows the 20 s output, not the 60 s timeline"
        );

        // B: a 45 s timeline with a 5–15 s selection.
        assert!(
            f.studio
                .apply_timeline_change(Command::AddTimeline)
                .is_committed()
        );
        let b = r2j_duration_clip(&mut f.studio, "b45", 45.0);
        r2h_mark(&mut f.studio, b, 5.0, 15.0, 10.0);
        f.studio.handle(Msg::Export(ExportMsg::Open));
        let b_range = f.studio.export.data(&f.studio);
        assert!(b_range.range_available && b_range.range_only);
        assert_eq!(b_range.duration, "0:10", "B range output duration");
        assert_eq!(
            b_range.timeline_duration, "0:45",
            "B whole timeline duration"
        );
        let b_range_size = b_range.size_chosen.clone();

        f.studio.handle(Msg::Export(ExportMsg::RangeOnly(false)));
        f.studio.sync_export_timeline();
        let b_whole = f.studio.export.data(&f.studio);
        assert!(!b_whole.range_only);
        assert_eq!(b_whole.duration, "0:45", "B whole output duration");
        assert_eq!(
            b_whole.timeline_duration, "0:45",
            "B whole timeline duration"
        );
        assert_ne!(
            b_range_size, b_whole.size_chosen,
            "B estimate follows the 10 s output, not the 45 s timeline"
        );
    }

    #[test]
    fn r2i_explicit_whole_stays_whole_across_refresh() {
        use crate::panes::{Msg, export::ExportMsg};
        let mut f = edit_fixture();
        r2h_mark(&mut f.studio, f.video, 2.0, 8.0, 3.0);
        f.studio.handle(Msg::Export(ExportMsg::Open));
        let initial = f.studio.export.data(&f.studio);
        assert!(initial.range_available && initial.range_only);
        f.studio.handle(Msg::Export(ExportMsg::RangeOnly(false)));
        f.studio
            .handle(Msg::Export(ExportMsg::NameEdited("QA-full".into())));
        for _ in 0..3 {
            f.studio.sync_export_timeline();
            let current = f.studio.export.data(&f.studio);
            assert!(current.range_available && !current.range_only);
        }
        assert_eq!(f.studio.valid_range_bounds(), Some((2.0, 8.0)));
    }

    #[test]
    fn r2i_export_sheet_rebinds_and_does_not_borrow_a_range() {
        use crate::panes::{Msg, export::ExportMsg};
        let mut f = edit_fixture();
        let a = doc_view::showing(f.studio.committed()).unwrap();
        r2h_mark(&mut f.studio, f.video, 2.0, 8.0, 3.0);
        let id = r2h_add_b(&mut f);
        let b = doc_view::showing(f.studio.committed()).unwrap();
        assert!(f.studio.switch_timeline(a));
        f.studio.handle(Msg::Export(ExportMsg::Open));
        assert!(f.studio.export.data(&f.studio).range_only);
        assert!(f.studio.switch_timeline(b));
        let initial_b = f.studio.export.data(&f.studio);
        assert!(!initial_b.range_only && !initial_b.range_available);
        assert!(!f.studio.export.message.is_empty());
        assert!(f.studio.valid_range_bounds().is_none());
        r2h_mark(&mut f.studio, id, 1.0, 6.0, 2.0);
        assert!(f.studio.export.data(&f.studio).range_only);
        assert!(f.studio.switch_timeline(a));
        assert_eq!(f.studio.valid_range_bounds(), Some((2.0, 8.0)));
        assert!(f.studio.switch_timeline(b));
        assert_eq!(f.studio.valid_range_bounds(), Some((1.0, 6.0)));
    }

    #[test]
    fn r2i_invalidated_explicit_range_never_becomes_whole() {
        use crate::panes::{Msg, export::ExportMsg};
        let mut f = edit_fixture();
        r2h_mark(&mut f.studio, f.video, 2.0, 8.0, 3.0);
        f.studio.handle(Msg::Export(ExportMsg::Open));
        f.studio.handle(Msg::Export(ExportMsg::RangeOnly(true)));
        for (left, right) in [
            (Some(2.0), None),
            (None, Some(2.0)),
            (Some(2.0), Some(2.0)),
            (Some(2.0), Some(30.0)),
        ] {
            f.studio.range_in = left;
            f.studio.range_out = right;
            assert!(f.studio.valid_range_bounds().is_none());
            let view = f.studio.export.data(&f.studio);
            assert!(view.range_only && view.range_available);
            assert!(!view.range_label.is_empty());
        }
        f.studio.range_in = Some(8.0);
        f.studio.range_out = Some(2.0);
        assert_eq!(f.studio.valid_range_bounds(), Some((2.0, 8.0)));
    }

    fn project_span(project: &concat_doc::Document<concat_doc::model::Model>) -> f64 {
        doc_view::items(project)
            .iter()
            .map(|(_, item)| doc_view::end_s(item))
            .fold(0.0_f64, f64::max)
    }

    #[test]
    fn r2i_export_submit_checks_ranges_at_the_boundary_before_any_job() {
        use crate::panes::{Msg, export::ExportMsg};
        let mut f = edit_fixture();
        f.studio.export.folder = f.root.to_string_lossy().into_owned();
        f.studio.export.name = "QA-range".into();
        let out = f.root.join("QA-range.mp4");
        let document_bytes = |studio: &Studio| {
            concat_doc::file::write(&studio.session.as_ref().unwrap().document()).into_bytes()
        };

        // Invalid explicit selections reach the real Start entry and are
        // refused by the range check before any confirm or job is created.
        for (label, left, right) in [
            ("single-in", Some(2.0), None),
            ("single-out", None, Some(2.0)),
            ("cleared", None, None),
            ("equal-points", Some(2.0), Some(2.0)),
            ("outside-timeline", Some(2.0), Some(30.0)),
        ] {
            std::fs::write(&out, b"keep-old-output").unwrap();
            f.studio.range_in = left;
            f.studio.range_out = right;
            f.studio.confirm = None;
            f.studio.handle(Msg::Export(ExportMsg::Open));
            f.studio.handle(Msg::Export(ExportMsg::RangeOnly(true)));
            let view = f.studio.export.data(&f.studio);
            assert!(
                view.range_only && view.range_available && !view.range_label.is_empty(),
                "{label}: explicit invalid range remains visible: {:?}",
                view.range_label
            );
            assert!(f.studio.valid_range_bounds().is_none(), "{label}");
            let before = document_bytes(&f.studio);
            f.studio.handle(Msg::Export(ExportMsg::Start));
            assert!(
                f.studio.export.phase == crate::ui::ExportPhase::Failed,
                "{label}: rejected at the real Start entry"
            );
            assert_eq!(
                f.studio.export.message,
                crate::i18n::t("export.rangeInvalid"),
                "{label}: must be the range branch, not missing media"
            );
            assert!(f.studio.confirm.is_none(), "{label}: no overwrite confirm");
            assert!(!f.studio.host.exporter.is_busy(), "{label}: no job");
            assert_eq!(std::fs::read(&out).unwrap(), b"keep-old-output", "{label}");
            assert_eq!(document_bytes(&f.studio), before, "{label}: live document");
        }

        // Default selection at Open only turns on for a *valid* range:
        // out-of-range or single marks must leave the whole timeline as the
        // default and allow submission to reach the overwrite boundary.
        for (label, left, right) in [
            ("default-outside", Some(2.0), Some(30.0)),
            ("default-single", Some(2.0), None),
        ] {
            std::fs::write(&out, b"keep-old-output").unwrap();
            f.studio.range_in = left;
            f.studio.range_out = right;
            f.studio.confirm = None;
            f.studio.handle(Msg::Export(ExportMsg::Open));
            let view = f.studio.export.data(&f.studio);
            assert!(
                !view.range_only && !view.range_available && view.range_label.is_empty(),
                "{label}: invalid marks must not default to a range"
            );
            let project = f
                .studio
                .export
                .project_for_export(&f.studio)
                .expect("whole snapshot");
            assert!((project_span(&project) - f64::from(f.studio.duration())).abs() < 1e-3);
            f.studio.handle(Msg::Export(ExportMsg::Start));
            assert!(
                matches!(
                    f.studio.confirm,
                    Some(crate::studio::Confirm::ReplaceExport { .. })
                ),
                "{label}: whole mode reaches overwrite confirmation"
            );
        }

        // A mark that was valid when chosen becomes invalid after a real
        // edit shortens the timeline: still the range error, never whole.
        let mut g = edit_fixture();
        g.studio.export.folder = g.root.to_string_lossy().into_owned();
        g.studio.export.name = "QA-trimmed".into();
        let out_trimmed = g.root.join("QA-trimmed.mp4");
        std::fs::write(&out_trimmed, b"keep-old-output").unwrap();
        r2h_mark(&mut g.studio, g.video, 8.0, 15.0, 9.0);
        g.studio.handle(Msg::Export(ExportMsg::Open));
        g.studio.handle(Msg::Export(ExportMsg::RangeOnly(true)));
        assert_eq!(g.studio.valid_range_bounds(), Some((8.0, 15.0)));
        let mut to_remove = vec![g.independent];
        to_remove.extend(g.studio.committed().items.index().tied_to(g.independent));
        g.studio
            .apply_remote(Command::RemoveClips {
                items: to_remove,
                ripple: false,
            })
            .expect("remove the later clip");
        g.studio.flush_commit();
        assert!(f64::from(g.studio.duration()) < 15.0);
        assert!(g.studio.valid_range_bounds().is_none());
        let before = document_bytes(&g.studio);
        g.studio.handle(Msg::Export(ExportMsg::Start));
        assert_eq!(g.studio.export.phase, crate::ui::ExportPhase::Failed);
        assert_eq!(
            g.studio.export.message,
            crate::i18n::t("export.rangeInvalid")
        );
        assert!(g.studio.confirm.is_none());
        assert!(!g.studio.host.exporter.is_busy());
        assert_eq!(std::fs::read(&out_trimmed).unwrap(), b"keep-old-output");
        assert_eq!(document_bytes(&g.studio), before);

        // Reversed marks sort; negative marks clamp to zero first. Both
        // produce the expected source-offset snapshot and are accepted.
        let mut h = edit_fixture();
        h.studio.export.folder = h.root.to_string_lossy().into_owned();
        h.studio.export.name = "QA-order".into();
        let out_order = h.root.join("QA-order.mp4");
        h.studio.range_in = Some(8.0);
        h.studio.range_out = Some(2.0);
        h.studio.handle(Msg::Export(ExportMsg::Open));
        let view = h.studio.export.data(&h.studio);
        assert!(view.range_only && view.range_available);
        assert_eq!(view.range_label.as_str(), "2.00s – 8.00s");
        let project = h
            .studio
            .export
            .project_for_export(&h.studio)
            .expect("reversed range snapshot");
        assert!((project_span(&project) - 6.0).abs() < 0.01);
        let kept = doc_view::items(&project);
        assert_eq!(kept.len(), 2, "video and linked sound kept");
        for (_, item) in &kept {
            assert!(doc_view::start_s(item).abs() < 0.01);
            assert!((doc_view::in_point_s(item) - 2.0).abs() < 0.01);
        }
        std::fs::write(&out_order, b"keep-old-output").unwrap();
        h.studio.confirm = None;
        h.studio.handle(Msg::Export(ExportMsg::Start));
        assert!(
            matches!(
                h.studio.confirm,
                Some(crate::studio::Confirm::ReplaceExport { .. })
            ),
            "reversed valid marks reach overwrite confirmation"
        );

        h.studio.confirm = None;
        h.studio.handle(Msg::Export(ExportMsg::Close));
        h.studio.range_in = Some(-3.0);
        h.studio.range_out = Some(5.0);
        h.studio.handle(Msg::Export(ExportMsg::Open));
        let view = h.studio.export.data(&h.studio);
        assert!(view.range_only && view.range_available);
        assert_eq!(view.range_label.as_str(), "0.00s – 5.00s");
        let project = h
            .studio
            .export
            .project_for_export(&h.studio)
            .expect("clamped range snapshot");
        assert!((project_span(&project) - 5.0).abs() < 0.01);
        assert!(
            doc_view::items(&project)
                .iter()
                .all(|(_, item)| doc_view::in_point_s(item).abs() < 0.01)
        );

        // End tolerance is about one frame, not a guessed fudge: half a
        // frame and one frame plus 0.5 ms are accepted, 1.002 frames past
        // the end is refused. The numbers are printed as frame evidence.
        let duration = f.studio.duration();
        let fps = f.studio.frame_rate();
        let frame = 1.0 / fps;
        let slack = frame + 0.001;
        eprintln!(
            "R2I frame fps={fps} frame={frame:.6}s slack={slack:.6}s duration={duration:.6}s"
        );
        f.studio.range_in = Some(2.0);
        f.studio.range_out = Some(duration + 0.5 * frame);
        eprintln!(
            "R2I half-frame mark={:.6}s valid={:?}",
            duration + 0.5 * frame,
            f.studio.valid_range_bounds()
        );
        assert!(f.studio.valid_range_bounds().is_some());
        f.studio.range_out = Some(duration + frame + 0.0005);
        eprintln!(
            "R2I one-frame+0.5ms mark={:.6}s valid={:?}",
            duration + frame + 0.0005,
            f.studio.valid_range_bounds()
        );
        assert!(f.studio.valid_range_bounds().is_some());
        let past = duration + frame + 0.002;
        f.studio.range_out = Some(past);
        eprintln!(
            "R2I past mark={past:.6}s valid={:?}",
            f.studio.valid_range_bounds()
        );
        assert!(f.studio.valid_range_bounds().is_none());
        f.studio.handle(Msg::Export(ExportMsg::Open));
        f.studio.handle(Msg::Export(ExportMsg::RangeOnly(true)));
        std::fs::write(&out, b"keep-old-output").unwrap();
        f.studio.confirm = None;
        f.studio.handle(Msg::Export(ExportMsg::Start));
        assert_eq!(f.studio.export.phase, crate::ui::ExportPhase::Failed);
        assert_eq!(
            f.studio.export.message,
            crate::i18n::t("export.rangeInvalid")
        );
        assert_eq!(std::fs::read(&out).unwrap(), b"keep-old-output");
    }

    #[test]
    fn r2i_switch_and_confirm_stale_callbacks_and_cross_project_same_id() {
        use crate::panes::{Msg, export::ExportMsg};
        let mut f = edit_fixture();
        f.studio.export.folder = f.root.to_string_lossy().into_owned();
        f.studio.export.name = "QA-switch".into();
        let out = f.root.join("QA-switch.mp4");
        let a = doc_view::showing(f.studio.committed()).unwrap();
        r2h_mark(&mut f.studio, f.video, 2.0, 8.0, 3.0);
        let clip_b = r2h_add_b(&mut f);
        let b = doc_view::showing(f.studio.committed()).unwrap();
        assert!(f.studio.switch_timeline(a));
        f.studio.handle(Msg::Export(ExportMsg::Open));
        assert!(f.studio.export.data(&f.studio).range_only);
        std::fs::write(&out, b"keep-old-output").unwrap();

        // Switching A -> B resets the default range and asks for a new
        // confirmation. A stale Start from the old form is refused here.
        assert!(f.studio.switch_timeline(b));
        let view = f.studio.export.data(&f.studio);
        assert!(!view.range_only && !view.range_available && view.range_label.is_empty());
        assert!(!f.studio.export.message.is_empty());
        let before = concat_doc::file::write(&f.studio.session.as_ref().unwrap().document());
        f.studio.confirm = None;
        f.studio.handle(Msg::Export(ExportMsg::Start));
        assert_eq!(f.studio.export.phase, crate::ui::ExportPhase::Failed);
        assert_eq!(
            f.studio.export.message,
            crate::i18n::t("export.timelineChangedConfirm")
        );
        assert!(f.studio.confirm.is_none());
        assert!(!f.studio.host.exporter.is_busy());
        assert_eq!(std::fs::read(&out).unwrap(), b"keep-old-output");
        assert_eq!(
            concat_doc::file::write(&f.studio.session.as_ref().unwrap().document()),
            before
        );

        // A stale Overwrite confirmation for the old timeline is also
        // refused: switch back and forth first, then send Overwrite.
        assert!(f.studio.switch_timeline(a));
        assert!(f.studio.switch_timeline(b));
        f.studio.confirm = None;
        f.studio.handle(Msg::Export(ExportMsg::Overwrite));
        assert_eq!(f.studio.export.phase, crate::ui::ExportPhase::Failed);
        assert_eq!(
            f.studio.export.message,
            crate::i18n::t("export.timelineChangedConfirm")
        );
        assert!(f.studio.confirm.is_none());
        assert!(!f.studio.host.exporter.is_busy());
        assert_eq!(std::fs::read(&out).unwrap(), b"keep-old-output");

        // After the person confirms B by submitting again, the new choice
        // proceeds to the overwrite confirmation, not the stale-range error.
        f.studio.handle(Msg::Export(ExportMsg::Start));
        assert!(
            matches!(
                f.studio.confirm,
                Some(crate::studio::Confirm::ReplaceExport { .. })
            ),
            "confirmed current timeline reaches overwrite confirmation"
        );
        assert_ne!(
            f.studio.export.message,
            crate::i18n::t("export.rangeInvalid")
        );

        // Two projects can both contain tl1. Opening the second project
        // destroys the old panel and never lets its form bind to the new one.
        let seq_a = a;
        let second = projects::create(
            f.root.join("second-project").to_str().unwrap(),
            "second",
            320,
            180,
            30,
            1,
            [0, 0, 0, 255],
        )
        .expect("second project");
        f.studio.open_project(second).expect("second opens");
        let seq_b = doc_view::showing(f.studio.committed()).unwrap();
        eprintln!("R2I same sequence id check: {seq_a} vs {seq_b}");
        assert_eq!(seq_a, seq_b, "fixture proves two projects share tl1");
        assert!(!f.studio.export.open, "old export panel was destroyed");
        assert_eq!(f.studio.export.message, "");
        f.studio.handle(Msg::Export(ExportMsg::Open));
        let fresh = f.studio.export.data(&f.studio);
        assert!(!fresh.range_only && !fresh.range_available);
        assert!(fresh.range_label.is_empty());
        assert!(!fresh.duration.to_string().is_empty());
        let _ = clip_b;
    }

    #[test]
    fn r2i_batch_snapshots_are_whole_and_survive_live_edits() {
        use crate::panes::{Msg, export::ExportMsg};
        let mut f = edit_fixture();
        f.studio.export.folder = f.root.to_string_lossy().into_owned();
        let a = doc_view::showing(f.studio.committed()).unwrap();
        r2h_mark(&mut f.studio, f.video, 2.0, 8.0, 3.0);
        let clip_b = r2h_add_b(&mut f);
        let b = doc_view::showing(f.studio.committed()).unwrap();
        let a_live_count = doc_view::items_of(f.studio.committed(), a).len();
        let b_live_count = doc_view::items_of(f.studio.committed(), b).len();
        assert!(a_live_count >= 2 && b_live_count >= 1);
        assert!(f.studio.switch_timeline(a));
        f.studio.handle(Msg::Export(ExportMsg::Open));
        assert!(f.studio.export.data(&f.studio).range_only);
        f.studio.handle(Msg::Export(ExportMsg::RangeOnly(true)));
        f.studio.handle(Msg::Export(ExportMsg::BatchToggled(true)));
        let view = f.studio.export.data(&f.studio);
        assert!(!view.range_only && !view.range_available);

        let items = f
            .studio
            .export
            .batch_items(&f.studio)
            .expect("batch queue snapshots");
        assert_eq!(items.len(), 2);
        let mut spans = Vec::new();
        for item in &items {
            assert_eq!(doc_view::showing(&item.document), Some(item.sequence));
            let list = doc_view::items_of(&item.document, item.sequence);
            assert!(
                list.iter()
                    .all(|(_, clip)| doc_view::in_point_s(clip).abs() < 0.01)
            );
            spans.push((item.sequence, project_span(&item.document), list.len()));
        }
        let a_span = spans.iter().find(|(seq, _, _)| *seq == a).unwrap();
        let b_span = spans.iter().find(|(seq, _, _)| *seq == b).unwrap();
        assert!(
            (a_span.1 - 22.0).abs() < 0.02,
            "A whole snapshot: {a_span:?}"
        );
        assert!(
            (b_span.1 - 10.0).abs() < 0.02,
            "B whole snapshot: {b_span:?}"
        );
        assert_eq!(
            a_span.2, a_live_count,
            "A keeps every live item in snapshot"
        );
        assert_eq!(
            b_span.2, b_live_count,
            "B keeps every live item in snapshot"
        );

        // Delete B's clip (and its linked sound) from the live project
        // after queueing; the queued snapshot keeps its items and duration.
        assert!(f.studio.switch_timeline(b));
        let mut b_items = vec![clip_b];
        b_items.extend(f.studio.committed().items.index().tied_to(clip_b));
        f.studio
            .apply_remote(Command::RemoveClips {
                items: b_items,
                ripple: false,
            })
            .expect("delete B clip after snapshot");
        f.studio.flush_commit();
        assert!(doc_view::items_of(f.studio.committed(), b).is_empty());
        let after_b = items.iter().find(|item| item.sequence == b).unwrap();
        assert!(!doc_view::items_of(&after_b.document, b).is_empty());
        assert!((project_span(&after_b.document) - 10.0).abs() < 0.02);
    }

    #[test]
    fn r2h_same_names_tab_order_single_mark_and_missing_target() {
        let mut f = edit_fixture();
        let a = doc_view::showing(f.studio.committed()).unwrap();
        r2h_mark(&mut f.studio, f.video, 1.0, 9.0, 3.0);
        let clip_b = r2h_add_b(&mut f);
        let b = doc_view::showing(f.studio.committed()).unwrap();
        for sequence in [a, b] {
            let _ = f.studio.apply(Command::RenameTimeline {
                sequence,
                name: "Twin".to_owned(),
            });
        }
        f.studio.move_timeline(1, 0);
        assert_eq!(f.studio.committed().view.tabs[0], b);
        assert_eq!(f.studio.committed().sequences.get(a).unwrap().name, "Twin");
        assert_eq!(f.studio.committed().sequences.get(b).unwrap().name, "Twin");
        f.studio.playhead = 5.0;
        f.studio.range_mark_in();
        select_ids(&mut f.studio, &[clip_b]);
        assert!(f.studio.switch_timeline(a));
        assert_eq!(f.studio.selection, [f.video.to_string()]);
        assert_eq!(f.studio.valid_range_bounds(), Some((1.0, 9.0)));
        assert!(f.studio.switch_timeline(b));
        assert_eq!(f.studio.selection, [clip_b.to_string()]);
        assert_eq!((f.studio.range_in, f.studio.range_out), (Some(5.0), None));
        assert!(f.studio.valid_range_bounds().is_none());
        assert!(
            f.studio
                .apply_timeline_change(Command::RemoveTimeline { sequence: b })
                .is_committed()
        );
        assert_eq!(doc_view::showing(f.studio.committed()), Some(a));
        let state_before_missing_switch = edit_state(&f.studio);
        assert!(!f.studio.switch_timeline(b));
        assert_refused_unchanged(
            &f.studio,
            &state_before_missing_switch,
            "switching to a removed timeline",
        );
        assert_eq!(f.studio.playhead, 3.0);
        assert_eq!(f.studio.selection, [f.video.to_string()]);
        assert_eq!(f.studio.valid_range_bounds(), Some((1.0, 9.0)));
    }

    #[test]
    fn r2h_switch_requests_preview_at_restored_playhead() {
        let mut f = edit_fixture();
        let a = doc_view::showing(f.studio.committed()).unwrap();
        r2h_mark(&mut f.studio, f.independent, 2.0, 16.0, 14.0);
        let clip_b = r2h_add_b(&mut f);
        let b = doc_view::showing(f.studio.committed()).unwrap();
        r2h_mark(&mut f.studio, clip_b, 1.0, 7.0, 4.0);
        let old_b_view = crate::panes::monitor::FrameView {
            sequence: Some(b),
            revision: f.studio.revision,
        };

        f.studio.monitor.requested.clear();
        assert!(f.studio.switch_timeline(a));
        assert_eq!(f.studio.playhead, 14.0);
        assert_eq!(f.studio.selection, [f.independent.to_string()]);
        assert_eq!(f.studio.valid_range_bounds(), Some((2.0, 16.0)));
        let asked = f.studio.monitor.requested.last().copied();
        assert_eq!(
            asked,
            Some((Some(a), 14.0)),
            "switching to A must ask the monitor for A's restored playhead"
        );

        f.studio.monitor.requested.clear();
        assert!(f.studio.switch_timeline(b));
        assert_eq!(f.studio.playhead, 4.0);
        assert_eq!(f.studio.selection, [clip_b.to_string()]);
        assert_eq!(f.studio.valid_range_bounds(), Some((1.0, 7.0)));
        let asked = f.studio.monitor.requested.last().copied();
        assert_eq!(
            asked,
            Some((Some(b), 4.0)),
            "switching to B must ask the monitor for B's restored playhead"
        );

        // A frame requested before the switch that lands afterwards must be
        // dropped, not shown over the timeline now on screen.
        let sequence = doc_view::sequence(f.studio.committed()).unwrap();
        let spec = concat_host::preview::FrameSpec {
            time: 4.0,
            width: 320,
            height: 180,
            moving: false,
            proxy: false,
            color_space: concat_export::ColorSpace::of(&sequence.frame.color),
            canvas: [0, 0, 0, 255],
            nearest: false,
        };
        let toast_before = f.studio.toast.token;
        f.studio.handle(crate::panes::Msg::Monitor(
            crate::panes::monitor::MonitorMsg::Frame(
                Err("late frame from the previous timeline".into()),
                spec,
                crate::panes::monitor::Lane::Main,
                old_b_view,
            ),
        ));
        assert_eq!(
            f.studio.toast.token, toast_before,
            "a late frame from the previous timeline is dropped"
        );
        let old_revision = crate::panes::monitor::FrameView {
            sequence: Some(b),
            revision: f.studio.revision.saturating_sub(1),
        };
        f.studio.handle(crate::panes::Msg::Monitor(
            crate::panes::monitor::MonitorMsg::Frame(
                Err("late frame from the previous revision".into()),
                spec,
                crate::panes::monitor::Lane::Main,
                old_revision,
            ),
        ));
        assert_eq!(
            f.studio.toast.token, toast_before,
            "a late frame from before the timeline revision is dropped"
        );
    }

    #[test]
    fn r2h_same_ids_in_two_projects_do_not_share_view_state() {
        let mut f = edit_fixture();
        let mut other = edit_fixture();
        let a = doc_view::showing(f.studio.committed()).unwrap();
        assert_eq!(
            doc_view::showing(other.studio.committed()),
            Some(a),
            "two projects reuse the same timeline id"
        );
        assert_eq!(f.video, other.video);
        assert_eq!(f.video_lane, other.video_lane);
        r2h_mark(&mut f.studio, f.independent, 2.0, 16.0, 14.0);
        let clip_b = r2h_add_b(&mut f);
        let b = doc_view::showing(f.studio.committed()).unwrap();
        r2h_mark(&mut f.studio, clip_b, 1.0, 7.0, 4.0);
        assert!(!f.studio.timeline_states.is_empty());

        other
            .studio
            .session
            .as_mut()
            .expect("other session")
            .save(None)
            .expect("other project saves");
        let cross = f.root.join("cross-project");
        copy_dir_all(&other.project_path, &cross.join("project")).expect("other project copy");
        f.studio
            .open_project_at(
                cross
                    .join("project")
                    .to_str()
                    .expect("copy path is Unicode"),
            )
            .expect("the other project opens");
        assert_eq!(doc_view::showing(f.studio.committed()), Some(a));
        assert!(
            f.studio.timeline_states.is_empty(),
            "view state of the previous project must be cleared even when ids repeat"
        );
        assert!(f.studio.selection.is_empty());
        assert_eq!(f.studio.playhead, 0.0);
        assert_eq!((f.studio.range_in, f.studio.range_out), (None, None));

        r2h_mark(&mut f.studio, f.independent, 0.5, 5.0, 1.0);
        let clip_b2 = r2h_add_b(&mut f);
        let b2 = doc_view::showing(f.studio.committed()).unwrap();
        assert_eq!(
            b2, b,
            "the second project's new timeline reuses the old second timeline id"
        );
        r2h_mark(&mut f.studio, clip_b2, 2.0, 6.0, 3.0);
        assert!(f.studio.switch_timeline(a));
        assert_eq!(f.studio.selection, [f.independent.to_string()]);
        assert_eq!(f.studio.valid_range_bounds(), Some((0.5, 5.0)));
        assert_eq!(f.studio.playhead, 1.0);
        assert!(f.studio.switch_timeline(b2));
        assert_eq!(f.studio.selection, [clip_b2.to_string()]);
        assert_eq!(f.studio.valid_range_bounds(), Some((2.0, 6.0)));
        assert_eq!(f.studio.playhead, 3.0);
    }

    #[test]
    fn r2h_imported_timeline_has_fresh_ids_and_restores_its_own_view() {
        let mut f = edit_fixture();
        let a = doc_view::showing(f.studio.committed()).unwrap();
        r2h_mark(&mut f.studio, f.independent, 2.0, 16.0, 14.0);
        let source_doc = f.studio.session.as_ref().expect("session").document();
        let source_items: Vec<ItemId> = doc_view::items(&source_doc)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        let capture =
            concat_doc::commands::capture_timeline(&source_doc, a, Some("Imported".to_owned()))
                .expect("plain timeline captures");
        let outcome = f.studio.apply_timeline_change(Command::ImportTimeline {
            timeline: Box::new(capture),
        });
        assert!(outcome.is_committed(), "imported timeline is applied");
        let imported = doc_view::showing(f.studio.committed()).unwrap();
        assert_ne!(imported, a);
        assert!(f.studio.selection.is_empty());
        assert_eq!(f.studio.playhead, 0.0);
        assert!(f.studio.valid_range_bounds().is_none());
        let doc = f.studio.committed();
        let imported_items: Vec<ItemId> = doc_view::items_of(doc, imported)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(imported_items.len(), 3);
        assert!(
            imported_items.iter().all(|id| !source_items.contains(id)),
            "imported items get fresh ids: {imported_items:?}"
        );
        assert_eq!(f.studio.duration(), 22.0);
        let imported_clip = imported_items[0];
        r2h_mark(&mut f.studio, imported_clip, 1.0, 5.0, 2.5);
        assert!(f.studio.switch_timeline(a));
        assert_eq!(f.studio.selection, [f.independent.to_string()]);
        assert_eq!(f.studio.valid_range_bounds(), Some((2.0, 16.0)));
        assert_eq!(f.studio.playhead, 14.0);
        assert!(f.studio.switch_timeline(imported));
        assert_eq!(f.studio.selection, [imported_clip.to_string()]);
        assert_eq!(f.studio.valid_range_bounds(), Some((1.0, 5.0)));
        assert_eq!(f.studio.playhead, 2.5);
    }

    #[test]
    fn r2h_nested_timeline_switch_preserves_parent_and_child_views() {
        let mut f = edit_fixture();
        let a = doc_view::showing(f.studio.committed()).unwrap();
        let created = f
            .studio
            .apply(Command::MakeCompound {
                items: vec![f.independent],
                name: Some("Nested".to_owned()),
                lane: Some(f.video_lane),
            })
            .expect("compound clip is made")
            .typed::<ItemId>()
            .expect("compound item id");
        let child = match &doc_view::item(f.studio.committed(), created)
            .expect("compound item")
            .content
        {
            Content::Nest(nest) => nest.sequence,
            other => panic!("expected a nested timeline, got {other:?}"),
        };
        assert_ne!(child, a);
        r2h_mark(&mut f.studio, created, 2.0, 8.0, 5.0);
        let child_clip = doc_view::items_of(f.studio.committed(), child)
            .into_iter()
            .next()
            .map(|(id, _)| id)
            .expect("compound has a child clip");
        assert!(f.studio.switch_timeline(child));
        assert_eq!(doc_view::showing(f.studio.committed()), Some(child));
        assert!(f.studio.selection.is_empty());
        assert_eq!(f.studio.playhead, 0.0);
        assert!(f.studio.valid_range_bounds().is_none());
        r2h_mark(&mut f.studio, child_clip, 0.5, 4.0, 2.0);
        assert!(f.studio.switch_timeline(a));
        assert_eq!(f.studio.selection, [created.to_string()]);
        assert_eq!(f.studio.valid_range_bounds(), Some((2.0, 8.0)));
        assert_eq!(f.studio.playhead, 5.0);
        assert!(f.studio.switch_timeline(child));
        assert_eq!(f.studio.selection, [child_clip.to_string()]);
        assert_eq!(f.studio.valid_range_bounds(), Some((0.5, 4.0)));
        assert_eq!(f.studio.playhead, 2.0);

        // A parent that places a nested timeline is refused by the existing
        // timeline import, and nothing changes: no duplicate entry is added.
        let nested_doc = f.studio.session.as_ref().expect("session").document();
        let error =
            concat_doc::commands::capture_timeline(&nested_doc, a, Some("Nested copy".to_owned()))
                .expect_err("nested timelines are refused by timeline import");
        assert!(error.contains("nested"), "{error}");
    }

    #[test]
    fn r2h_consecutive_undo_redo_edits_both_timelines_without_switching_views() {
        let mut f = edit_fixture();
        let a = doc_view::showing(f.studio.committed()).unwrap();
        r2h_mark(&mut f.studio, f.independent, 2.0, 16.0, 14.0);
        let clip_b = r2h_add_b(&mut f);
        let b = doc_view::showing(f.studio.committed()).unwrap();
        r2h_mark(&mut f.studio, clip_b, 1.0, 7.0, 4.0);
        for (seq, id, name, left, right, at) in [
            (a, f.independent, "A-edited", 2.0, 16.0, 14.0),
            (b, clip_b, "B-edited", 1.0, 7.0, 4.0),
        ] {
            assert!(f.studio.switch_timeline(seq));
            assert_eq!(f.studio.selection, [id.to_string()]);
            assert_eq!(f.studio.valid_range_bounds(), Some((left, right)));
            assert_eq!(f.studio.playhead, at);
            assert!(
                f.studio
                    .apply_result(Command::UpdateClip {
                        item: id,
                        patch: ItemPatch {
                            name: Some(name.to_owned()),
                            ..ItemPatch::default()
                        },
                    })
                    .is_committed()
            );
            assert_eq!(f.studio.selection, [id.to_string()]);
            assert_eq!(f.studio.valid_range_bounds(), Some((left, right)));
            assert_eq!(f.studio.playhead, at);
        }
        let clip_a = f.independent;
        let names = |s: &Studio| {
            let doc = s.committed();
            (
                doc_view::item(doc, clip_a).unwrap().name == "A-edited",
                doc_view::item(doc, clip_b).unwrap().name == "B-edited",
            )
        };
        let spans = |s: &Studio| {
            let doc = s.committed();
            let span = |seq| {
                doc_view::items_of(doc, seq)
                    .into_iter()
                    .map(|(_, item)| doc_view::end_s(item))
                    .fold(0.0f64, f64::max)
            };
            (span(a), span(b))
        };
        let ownership = |s: &Studio| {
            let doc = s.committed();
            (
                doc_view::sequence_of(doc, doc_view::item(doc, clip_a).unwrap()),
                doc_view::sequence_of(doc, doc_view::item(doc, clip_b).unwrap()),
            )
        };
        assert_eq!(names(&f.studio), (true, true));
        assert_eq!(spans(&f.studio), (22.0, 10.0));
        assert_eq!(ownership(&f.studio), (Some(a), Some(b)));

        // First undo edits only B and leaves B's view standing.
        f.studio.undo();
        assert_eq!(doc_view::showing(f.studio.committed()), Some(b));
        assert_eq!(names(&f.studio), (true, false));
        assert_eq!(ownership(&f.studio), (Some(a), Some(b)));
        assert_eq!(spans(&f.studio), (22.0, 10.0));
        assert_eq!(f.studio.selection, [clip_b.to_string()]);
        assert_eq!(f.studio.valid_range_bounds(), Some((1.0, 7.0)));
        assert_eq!(f.studio.playhead, 4.0);

        // Second undo reaches A's edit without switching the view. History
        // keeps the showing timeline; A's selection does not become a legal
        // selection on B, so B's selection is cleared rather than corrupted.
        f.studio.undo();
        assert_eq!(doc_view::showing(f.studio.committed()), Some(b));
        assert_eq!(names(&f.studio), (false, false));
        assert_eq!(ownership(&f.studio), (Some(a), Some(b)));
        assert_eq!(spans(&f.studio), (22.0, 10.0));
        assert!(
            f.studio.selection.is_empty(),
            "no selection from timeline A survives on timeline B: {:?}",
            f.studio.selection
        );
        assert_eq!(f.studio.valid_range_bounds(), Some((1.0, 7.0)));
        assert_eq!(f.studio.playhead, 4.0);
        assert!(f.studio.session.as_ref().unwrap().can_redo());

        // First redo restores A's edit while B stays the showing timeline.
        f.studio.redo();
        assert_eq!(doc_view::showing(f.studio.committed()), Some(b));
        assert_eq!(names(&f.studio), (true, false));
        assert_eq!(ownership(&f.studio), (Some(a), Some(b)));
        assert_eq!(spans(&f.studio), (22.0, 10.0));
        assert!(f.studio.selection.is_empty());
        assert_eq!(f.studio.valid_range_bounds(), Some((1.0, 7.0)));
        assert_eq!(f.studio.playhead, 4.0);

        // Second redo restores B's edit; B's own selection and marks are
        // still in place and nothing of A's view crossed over.
        f.studio.redo();
        assert_eq!(doc_view::showing(f.studio.committed()), Some(b));
        assert_eq!(names(&f.studio), (true, true));
        assert_eq!(ownership(&f.studio), (Some(a), Some(b)));
        assert_eq!(spans(&f.studio), (22.0, 10.0));
        assert_eq!(f.studio.selection, [clip_b.to_string()]);
        assert_eq!(f.studio.valid_range_bounds(), Some((1.0, 7.0)));
        assert_eq!(f.studio.playhead, 4.0);
        assert!(!f.studio.session.as_ref().unwrap().can_redo());

        // Switching explicitly still restores A's own saved view and ids.
        assert!(f.studio.switch_timeline(a));
        assert_eq!(f.studio.selection, [f.independent.to_string()]);
        assert_eq!(f.studio.valid_range_bounds(), Some((2.0, 16.0)));
        assert_eq!(f.studio.playhead, 14.0);
        assert!(f.studio.switch_timeline(b));
        assert_eq!(f.studio.selection, [clip_b.to_string()]);
        assert_eq!(f.studio.valid_range_bounds(), Some((1.0, 7.0)));
        assert_eq!(f.studio.playhead, 4.0);

        // Writing and repainting the same project adds no history step.
        let doc_before_save = f.studio.session.as_ref().unwrap().document();
        let revision = f.studio.revision;
        let can_undo = f.studio.session.as_ref().unwrap().can_undo();
        let can_redo = f.studio.session.as_ref().unwrap().can_redo();
        f.studio
            .session
            .as_mut()
            .expect("session")
            .save(None)
            .expect("project saves");
        assert_eq!(doc_view::showing(f.studio.committed()), Some(b));
        assert_eq!(f.studio.selection, [clip_b.to_string()]);
        assert_eq!(f.studio.valid_range_bounds(), Some((1.0, 7.0)));
        assert_eq!(f.studio.playhead, 4.0);
        assert_eq!(f.studio.revision, revision);
        assert!(
            f.studio
                .session
                .as_ref()
                .unwrap()
                .document()
                .same_content(&doc_before_save)
        );
        assert_eq!(f.studio.session.as_ref().unwrap().can_undo(), can_undo);
        assert_eq!(f.studio.session.as_ref().unwrap().can_redo(), can_redo);
    }

    #[test]
    fn r2h_interleaved_edits_history_and_project_reopen() {
        let mut f = edit_fixture();
        let a = doc_view::showing(f.studio.committed()).unwrap();
        r2h_mark(&mut f.studio, f.independent, 2.0, 15.0, 14.0);
        let clip_b = r2h_add_b(&mut f);
        let b = doc_view::showing(f.studio.committed()).unwrap();
        r2h_mark(&mut f.studio, clip_b, 1.0, 8.0, 3.0);
        for (seq, id, name) in [(a, f.independent, "A-edited"), (b, clip_b, "B-edited")] {
            assert!(f.studio.switch_timeline(seq));
            assert!(
                f.studio
                    .apply_result(Command::UpdateClip {
                        item: id,
                        patch: ItemPatch {
                            name: Some(name.to_owned()),
                            ..ItemPatch::default()
                        },
                    })
                    .is_committed()
            );
        }
        let clip_a = f.independent;
        let names = |s: &Studio| {
            let doc = s.committed();
            (
                doc_view::item(doc, clip_a).unwrap().name == "A-edited",
                doc_view::item(doc, clip_b).unwrap().name == "B-edited",
            )
        };
        assert_eq!(names(&f.studio), (true, true));
        f.studio.undo();
        assert_eq!(names(&f.studio), (true, false));
        assert!(f.studio.switch_timeline(a));
        f.studio.undo();
        assert_eq!(names(&f.studio), (false, false));
        assert_eq!(f.studio.valid_range_bounds(), Some((2.0, 15.0)));
        f.studio.redo();
        assert_eq!(names(&f.studio), (true, false));
        assert!(f.studio.switch_timeline(b));
        assert!(f.studio.session.as_ref().unwrap().can_redo());
        f.studio.redo();
        assert_eq!(names(&f.studio), (true, true));
        assert_eq!(f.studio.valid_range_bounds(), Some((1.0, 8.0)));
        let mut reopened = save_and_reopen_fixture(&mut f, "r2h-reopened");
        assert_eq!(names(&reopened), (true, true));
        for (seq, id, seconds) in [(a, f.independent, 22.0), (b, clip_b, 10.0)] {
            assert!(reopened.switch_timeline(seq));
            let item = doc_view::item(reopened.committed(), id).unwrap();
            assert_eq!(doc_view::sequence_of(reopened.committed(), item), Some(seq));
            assert_eq!(reopened.duration(), seconds);
            assert_eq!((reopened.range_in, reopened.range_out), (None, None));
            assert!(reopened.selection.is_empty());
        }
    }

    #[test]
    fn r2d_cross_timeline_paste_changes_only_the_destination_timeline() {
        let mut f = edit_fixture();
        let source_seq = doc_view::showing(f.studio.committed()).expect("source timeline");
        let source_doc = f.studio.session.as_ref().unwrap().document();
        let source_items_before: Vec<(ItemId, Item)> = doc_view::items_of(&source_doc, source_seq)
            .into_iter()
            .map(|(id, item)| (id, item.clone()))
            .collect();
        let source_lanes_before = doc_view::lanes_of(&source_doc, source_seq);
        select_ids(&mut f.studio, &[f.video, f.sound]);
        f.studio.copy_clips(None);
        assert_eq!(f.studio.clipboard.len(), 2);

        let added_timeline = f.studio.apply_timeline_change(Command::AddTimeline);
        assert!(added_timeline.is_committed(), "a second timeline is added");
        f.studio.flush_commit();
        let dest_seq = doc_view::showing(f.studio.committed()).expect("destination timeline");
        assert_ne!(source_seq, dest_seq);
        f.studio.playhead = 0.0;
        f.studio.selection.clear();
        f.studio.flush_commit();
        let before_dest = f.studio.session.as_ref().unwrap().document();
        let before_dest_items = doc_view::items(&before_dest).len();
        let before_dest_revision = f.studio.revision;
        f.studio.paste_clips(None);
        assert_eq!(
            f.studio.revision,
            before_dest_revision + 1,
            "cross-timeline paste is one commit"
        );
        let after_dest = f.studio.session.as_ref().unwrap().document();
        assert_eq!(
            doc_view::items(&after_dest).len(),
            before_dest_items + 2,
            "both clips are added to the destination timeline"
        );
        let (_pv, _ps, _) = audit_pasted_pair(&f, &source_doc, &before_dest, 0.0, "cross-timeline");
        assert_eq!(
            f.studio.toast.kind,
            ToastKind::Done,
            "cross-timeline paste shows success"
        );

        assert!(
            f.studio.switch_timeline(source_seq),
            "switch back to the source timeline"
        );
        let source_after = f.studio.session.as_ref().unwrap().document();
        let source_items_after: Vec<(ItemId, Item)> = doc_view::items_of(&source_after, source_seq)
            .into_iter()
            .map(|(id, item)| (id, item.clone()))
            .collect();
        assert_eq!(
            source_items_after, source_items_before,
            "the source timeline's clips are unchanged by the paste into another timeline"
        );
        assert_eq!(
            doc_view::lanes_of(&source_after, source_seq),
            source_lanes_before,
            "the source timeline's lanes are unchanged"
        );
        assert_eq!(
            doc_view::item(&source_after, f.independent),
            doc_view::item(&source_doc, f.independent)
        );
        assert!(linked_audio_intact(&f.studio, &f));
    }

    #[test]
    fn r2d_magnetic_zero_collision_places_the_pair_whole_or_refuses_whole() {
        let mut f = edit_fixture();
        f.studio.prefs.set_magnetic(true);
        select_ids(&mut f.studio, &[f.video, f.sound]);
        f.studio.flush_commit();
        let original_doc = f.studio.session.as_ref().unwrap().document();
        f.studio.cut_selected_clips();
        let cut_doc = f.studio.session.as_ref().unwrap().document();
        let c_after_cut = doc_view::item(&cut_doc, f.independent)
            .expect("C survives the cut")
            .clone();
        assert!(
            (doc_view::start_s(&c_after_cut) - 2.0).abs() < 1e-4,
            "magnetic cut ripples C forward to 2s, got {:.3}",
            doc_view::start_s(&c_after_cut)
        );
        f.studio.playhead = 0.0;
        f.studio.flush_commit();
        let before_paste_doc = f.studio.session.as_ref().unwrap().document();
        let before = edit_state(&f.studio);
        f.studio.paste_clips(None);
        let after_doc = f.studio.session.as_ref().unwrap().document();
        let added: Vec<ItemId> = doc_view::items(&after_doc)
            .into_iter()
            .map(|(id, _)| id)
            .filter(|id| doc_view::item(&before_paste_doc, *id).is_none())
            .collect();
        assert_eq!(
            doc_view::item(&after_doc, f.independent),
            Some(&c_after_cut),
            "C is never overwritten or moved by the paste"
        );
        assert!(f.studio.prefs.magnetic(), "magnetic stays on");
        if added.is_empty() {
            assert_refused_unchanged(&f.studio, &before, "magnetic 0s collision");
            assert_eq!(f.studio.clipboard.len(), 2, "refusal keeps both clips held");
            assert_eq!(
                f.studio.toast.topic,
                Some(crate::studio::ToastTopic::Paste),
                "the refusal is a paste failure"
            );
        } else {
            assert_eq!(
                added.len(),
                2,
                "a complete landing keeps both clips, not a silent single drop"
            );
            let mut whole = None;
            let mut sound = None;
            for id in &added {
                let item = doc_view::item(&after_doc, *id).unwrap();
                if let Content::Media(cut) = &item.content {
                    match cut.take {
                        Take::Whole => whole = Some((*id, item)),
                        Take::Sound => sound = Some((*id, item)),
                        ref other => panic!("unexpected take {other:?}"),
                    }
                }
            }
            let (pv, pv_item) = whole.expect("whole picture copy");
            let (ps, ps_item) = sound.expect("detached sound copy");
            assert!(
                (doc_view::start_s(pv_item) - doc_view::start_s(ps_item)).abs() < 1e-4,
                "the pair lands whole at one base: V {:.3}, S {:.3}",
                doc_view::start_s(pv_item),
                doc_view::start_s(ps_item)
            );
            let base = doc_view::start_s(pv_item);
            let pasted = audit_pasted_pair(
                &f,
                &original_doc,
                &before_paste_doc,
                base,
                "magnetic 0s collision",
            );
            assert_eq!(pasted.0, pv);
            assert_eq!(pasted.1, ps);
            assert!(
                doc_view::end_s(pv_item) <= doc_view::start_s(&c_after_cut) + 1e-4
                    || doc_view::start_s(pv_item) >= doc_view::end_s(&c_after_cut) - 1e-4,
                "the landed pair does not overlap C"
            );
            assert_eq!(
                f.studio.revision,
                before.revision + 1,
                "complete landing is one commit"
            );
            f.studio.undo();
            assert!(
                f.studio
                    .session
                    .as_ref()
                    .unwrap()
                    .document()
                    .same_content(&before_paste_doc),
                "one undo removes the whole landed pair"
            );
            f.studio.redo();
            assert!(
                f.studio
                    .session
                    .as_ref()
                    .unwrap()
                    .document()
                    .same_content(&after_doc),
                "one redo restores both copies"
            );
        }
    }

    #[test]
    fn r2d_paste_notice_resolves_only_its_own_failure() {
        let mut f = edit_fixture();
        select_ids(&mut f.studio, &[f.video, f.sound]);
        f.studio.copy_clips(None);
        assert_eq!(f.studio.clipboard.len(), 2);
        f.studio.playhead = 30.0;
        f.studio.flush_commit();
        let before_doc = f.studio.session.as_ref().unwrap().document();

        // First failure.
        f.studio.paste_clips_failing_at(None, 1);
        let first_failed = f.studio.toast.token;
        assert!(f.studio.toast.up);
        assert_eq!(f.studio.toast.kind, ToastKind::Failed);
        assert_eq!(f.studio.toast.topic, Some(crate::studio::ToastTopic::Paste));
        assert!(
            f.studio.toast.message.contains("clip 2"),
            "{}",
            f.studio.toast.message
        );
        assert!(
            f.studio
                .session
                .as_ref()
                .unwrap()
                .document()
                .same_content(&before_doc),
            "first failed paste changes nothing"
        );
        assert_eq!(f.studio.clipboard.len(), 2, "clipboard survives failure");

        // Consecutive failure replaces the older failure's notice.
        f.studio.paste_clips_failing_at(None, 0);
        let second_failed = f.studio.toast.token;
        assert_ne!(second_failed, first_failed);
        assert!(f.studio.toast.up);
        assert_eq!(f.studio.toast.kind, ToastKind::Failed);
        assert!(
            f.studio.toast.message.contains("clip 1"),
            "{}",
            f.studio.toast.message
        );
        assert!(
            f.studio
                .session
                .as_ref()
                .unwrap()
                .document()
                .same_content(&before_doc),
            "second failed paste still changes nothing"
        );

        // The first failure's close callback is stale and cannot clear the
        // second, still-visible failure.
        f.studio.toast.gone(first_failed);
        assert!(f.studio.toast.up);
        assert_eq!(f.studio.toast.token, second_failed);

        // Let the second failure expire, then a success displays normally.
        f.studio.toast.gone(second_failed);
        assert!(!f.studio.toast.up);
        f.studio.paste_clips(None);
        let success = f.studio.toast.token;
        assert_ne!(success, second_failed);
        assert!(f.studio.toast.up);
        assert_eq!(f.studio.toast.kind, ToastKind::Done);
        assert_eq!(f.studio.toast.topic, Some(crate::studio::ToastTopic::Paste));
        assert!(
            f.studio.toast.message.contains('2'),
            "the success names both pasted clips: {}",
            f.studio.toast.message
        );

        // A late gone callback from either old failure must not dismiss the
        // new success.
        f.studio.toast.gone(first_failed);
        f.studio.toast.gone(second_failed);
        assert!(f.studio.toast.up);
        assert_eq!(f.studio.toast.token, success);
        assert_eq!(f.studio.toast.kind, ToastKind::Done);

        // Failure, then an unrelated failure; the later successful paste
        // commits but must not replace the unrelated failure's notice.
        f.studio.playhead = 60.0;
        f.studio.flush_commit();
        f.studio.paste_clips_failing_at(None, 1);
        assert_eq!(f.studio.toast.kind, ToastKind::Failed);
        assert_eq!(f.studio.toast.topic, Some(crate::studio::ToastTopic::Paste));
        f.studio.notify("Could not save", true);
        let unrelated = f.studio.toast.token;
        assert_eq!(f.studio.toast.kind, ToastKind::Failed);
        assert_eq!(f.studio.toast.topic, None);
        let before_other_doc = f.studio.session.as_ref().unwrap().document();
        let before_other_items = doc_view::items(&before_other_doc).len();
        let before_other_revision = f.studio.revision;
        f.studio.paste_clips(None);
        let after_other_doc = f.studio.session.as_ref().unwrap().document();
        assert_eq!(
            doc_view::items(&after_other_doc).len(),
            before_other_items + 2,
            "the paste itself still commits both copies"
        );
        assert_eq!(f.studio.revision, before_other_revision + 1);
        assert_eq!(
            f.studio.toast.token, unrelated,
            "unrelated failure keeps its notice"
        );
        assert_eq!(f.studio.toast.kind, ToastKind::Failed);
        assert_eq!(f.studio.toast.message, "Could not save");
        assert!(f.studio.toast.up);
    }

    #[test]
    fn r2d_paste_failure_and_success_are_readable_in_english_and_chinese() {
        let fixtures = [
            ("en", "Pasted 2 clip(s)", "Paste failed:"),
            ("zh-Hans", "已粘贴 2 个片段", "粘贴失败："),
        ]
        .map(|(code, success, failure)| (code, success, failure, edit_fixture()));
        let _language = crate::i18n::language_lock();
        for (code, success, failure, mut f) in fixtures {
            crate::i18n::select(code, &f.studio.host.dirs);
            select_ids(&mut f.studio, &[f.video, f.sound]);
            f.studio.copy_clips(None);
            f.studio.playhead = 30.0;
            f.studio.flush_commit();
            f.studio.paste_clips_failing_at(None, 1);
            assert!(
                f.studio.toast.message.starts_with(failure),
                "{code}: failure notice {:?}",
                f.studio.toast.message
            );
            assert!(
                f.studio.toast.message.contains("clip 2"),
                "{code}: failure reason names the clip: {:?}",
                f.studio.toast.message
            );
            let failed = f.studio.toast.token;
            f.studio.paste_clips(None);
            assert_eq!(f.studio.toast.kind, ToastKind::Done);
            assert_eq!(f.studio.toast.message, success, "{code}: success notice");
            assert_ne!(f.studio.toast.token, failed);
            assert!(f.studio.toast.up);
            crate::i18n::select("en", &f.studio.host.dirs);
        }
    }

    #[test]
    fn r2e_composed_commit_refuses_a_sibling_branch_with_the_current_base() {
        let mut f = edit_fixture();
        f.studio.flush_commit();
        let ancestor = f.studio.session.as_ref().unwrap().document();
        let (sibling, _) =
            concat_doc::commands::made(&ancestor, &Command::AddTrack { bottom: false })
                .expect("a valid sibling branch");
        assert!(
            f.studio
                .apply_timeline_change(Command::AddTimeline)
                .is_committed(),
            "another branch becomes the current edit"
        );
        f.studio.flush_commit();
        let current = f.studio.session.as_ref().unwrap().document();
        assert_eq!(sibling.revision(), current.revision());
        assert!(Document::same_lineage(&current, &sibling));
        assert!(!Document::derives_from(&current, &sibling));
        f.studio.selection = vec![f.independent.to_string()];
        let before = edit_state(&f.studio);
        let undo_label = f
            .studio
            .session
            .as_ref()
            .unwrap()
            .undo_label()
            .map(str::to_owned);

        let refused = f
            .studio
            .commit_composed(current.clone(), sibling, "Paste", vec![])
            .expect_err("a sibling branch is not derived from the current base");
        assert!(refused.contains("revision"), "reason: {refused}");
        assert!(Document::ptr_eq(
            &f.studio.session.as_ref().unwrap().document(),
            &current
        ));
        let after = edit_state(&f.studio);
        assert!(after.doc.same_content(&before.doc));
        assert_eq!(after.selection, before.selection);
        assert_eq!(after.dirty, before.dirty);
        assert_eq!(after.revision, before.revision);
        assert_eq!(after.can_undo, before.can_undo);
        assert_eq!(after.can_redo, before.can_redo);
        assert_eq!(after.toast_token, before.toast_token);
        assert_eq!(
            f.studio
                .session
                .as_ref()
                .unwrap()
                .undo_label()
                .map(str::to_owned),
            undo_label
        );
    }

    #[test]
    fn r2d_composed_commit_refuses_a_stale_base_and_keeps_the_later_edit() {
        let mut f = edit_fixture();
        f.studio.flush_commit();
        let base = f.studio.session.as_ref().unwrap().document();
        let (stale_after, applied) = concat_doc::commands::made(
            &base,
            &Command::DuplicateClips {
                items: vec![f.independent],
            },
        )
        .expect("a composed paste result from the old base");
        let copy = applied
            .created
            .and_then(|id| id.typed::<ItemId>())
            .expect("the composed copy id");
        assert!(
            f.studio
                .apply_timeline_change(Command::AddTimeline)
                .is_committed(),
            "edit B adds a timeline before the stale result is submitted"
        );
        f.studio.flush_commit();
        f.studio.selection = vec![f.independent.to_string()];
        let b_before = edit_state(&f.studio);
        let b_doc = f.studio.session.as_ref().unwrap().document();
        let undo_label = f
            .studio
            .session
            .as_ref()
            .unwrap()
            .undo_label()
            .map(str::to_owned);

        let refused = f
            .studio
            .commit_composed(base, stale_after, "Paste", vec![copy.to_string()])
            .expect_err("a composed result from before edit B is refused");
        assert!(refused.contains("revision"), "reason: {refused}");
        assert!(
            Document::ptr_eq(&f.studio.session.as_ref().unwrap().document(), &b_doc),
            "edit B's document object stays current"
        );
        let b_after = edit_state(&f.studio);
        assert!(b_after.doc.same_content(&b_before.doc), "B content");
        assert_eq!(b_after.selection, b_before.selection, "B selection");
        assert_eq!(b_after.dirty, b_before.dirty, "dirty flag");
        assert_eq!(b_after.revision, b_before.revision, "studio revision");
        assert_eq!(b_after.can_undo, b_before.can_undo, "can undo");
        assert_eq!(b_after.can_redo, b_before.can_redo, "can redo");
        assert_eq!(
            f.studio
                .session
                .as_ref()
                .unwrap()
                .undo_label()
                .map(str::to_owned),
            undo_label,
            "the refused snapshot added no history step"
        );
        assert_ne!(
            undo_label.as_deref(),
            Some("Paste"),
            "edit B's step is still the latest"
        );
        assert_eq!(
            b_after.toast_token, b_before.toast_token,
            "no notice raised"
        );
    }

    #[test]
    fn r2d_composed_commit_from_the_current_base_is_one_step_with_undo_redo() {
        let mut f = edit_fixture();
        f.studio.flush_commit();
        let base = f.studio.session.as_ref().unwrap().document();
        let (after, applied) = concat_doc::commands::made(
            &base,
            &Command::DuplicateClips {
                items: vec![f.independent],
            },
        )
        .expect("a valid composed document");
        let copy = applied
            .created
            .and_then(|id| id.typed::<ItemId>())
            .expect("the composed copy id");
        let revision = f.studio.revision;
        let undo_label = f
            .studio
            .session
            .as_ref()
            .unwrap()
            .undo_label()
            .map(str::to_owned);

        f.studio
            .commit_composed(base, after, "Paste", vec![copy.to_string()])
            .expect("the current base commits");
        assert_eq!(f.studio.revision, revision + 1, "one step");
        assert_eq!(
            f.studio.session.as_ref().unwrap().undo_label(),
            Some("Paste")
        );
        assert_eq!(f.studio.selection, vec![copy.to_string()]);
        assert!(
            doc_view::item(f.studio.committed(), copy).is_some(),
            "the composed clip is in the committed document"
        );

        f.studio.undo();
        assert!(
            doc_view::item(f.studio.committed(), copy).is_none(),
            "undo removes the whole composed step"
        );
        assert_eq!(
            f.studio
                .session
                .as_ref()
                .unwrap()
                .undo_label()
                .map(str::to_owned),
            undo_label,
            "undo lands on the step before the composed commit"
        );
        f.studio.redo();
        assert!(
            doc_view::item(f.studio.committed(), copy).is_some(),
            "redo puts the composed clip back"
        );
        assert_eq!(f.studio.selection, vec![copy.to_string()]);
    }

    #[test]
    fn range_delete_success_obeys_magnetic_playback_and_single_step_undo() {
        for magnetic in [false, true] {
            let mut f = edit_fixture();
            f.studio.prefs.set_magnetic(magnetic);
            select_ids(&mut f.studio, &[f.independent]);
            f.studio.range_in = Some(15.0);
            f.studio.range_out = Some(18.0);
            f.studio.playhead = 17.0;
            f.studio.flush_commit();
            let before_doc = f.studio.session.as_ref().unwrap().document();
            let before_rev = f.studio.revision;
            f.studio.range_delete();
            let after_doc = f.studio.session.as_ref().unwrap().document();
            assert_eq!(
                f.studio.revision,
                before_rev + 1,
                "magnetic={magnetic}: one commit"
            );
            assert_eq!(
                f.studio.toast.kind,
                ToastKind::Done,
                "magnetic={magnetic}: success notice: {}",
                f.studio.toast.message
            );
            assert!(
                f.studio.range_in.is_none(),
                "magnetic={magnetic}: range in cleared"
            );
            assert!(
                f.studio.range_out.is_none(),
                "magnetic={magnetic}: range out cleared"
            );
            assert!(
                (f.studio.playhead - 15.0).abs() < 0.01,
                "magnetic={magnetic}: playhead seeks to range start"
            );
            assert_eq!(
                doc_view::items(&after_doc).len(),
                4,
                "magnetic={magnetic}: C is split, V and S untouched"
            );
            assert!(
                linked_audio_intact(&f.studio, &f),
                "magnetic={magnetic}: linked V/S remain intact"
            );
            let mut main: Vec<(f64, f64)> = doc_view::items(&after_doc)
                .into_iter()
                .filter(|(_, item)| item.lane == f.video_lane)
                .map(|(_, item)| (doc_view::start_s(item), doc_view::len_s(item)))
                .collect();
            main.sort_by(|a, b| a.0.total_cmp(&b.0));
            let expected = if magnetic {
                vec![(0.0, 10.0), (12.0, 3.0), (15.0, 4.0)]
            } else {
                vec![(0.0, 10.0), (12.0, 3.0), (18.0, 4.0)]
            };
            for (got, want) in main.iter().zip(&expected) {
                assert!(
                    (got.0 - want.0).abs() < 0.02 && (got.1 - want.1).abs() < 0.02,
                    "magnetic={magnetic}: got {main:?}, want {expected:?}"
                );
            }
            assert_eq!(main.len(), expected.len());
            f.studio.undo();
            assert!(
                f.studio
                    .session
                    .as_ref()
                    .unwrap()
                    .document()
                    .same_content(&before_doc),
                "magnetic={magnetic}: one undo restores the original C"
            );
            f.studio.redo();
            assert!(
                f.studio
                    .session
                    .as_ref()
                    .unwrap()
                    .document()
                    .same_content(&after_doc),
                "magnetic={magnetic}: one redo returns to the deletion"
            );
        }
    }

    #[test]
    fn range_keep_is_refused_whole_when_a_track_is_locked() {
        let mut f = edit_fixture();
        copy_independent_as_old_clipboard(&mut f);
        f.studio.toggle_lock(&f.sound_lane.to_string());
        select_ids(&mut f.studio, &[f.independent]);
        f.studio.range_in = Some(12.0);
        f.studio.range_out = Some(20.0);
        f.studio.playhead = 13.0;
        f.studio.flush_commit();
        let before = edit_state(&f.studio);
        f.studio.range_keep();
        assert_refused_unchanged(&f.studio, &before, "keep range with locked track");
        assert!(linked_audio_intact(&f.studio, &f));
    }

    #[test]
    fn cutting_one_clip_of_a_group_is_refused_whole() {
        let mut f = edit_fixture();
        copy_independent_as_old_clipboard(&mut f);
        f.studio.apply(Command::GroupClips {
            items: vec![f.video, f.sound],
        });
        select_ids(&mut f.studio, &[f.video]);
        f.studio.flush_commit();
        let before = edit_state(&f.studio);
        f.studio.cut_selected_clips();
        assert_refused_unchanged(&f.studio, &before, "cut one clip of a group");
        assert!(linked_audio_intact(&f.studio, &f));
        let doc = f.studio.committed();
        let v = doc_view::item(doc, f.video).expect("V");
        let s = doc_view::item(doc, f.sound).expect("S");
        assert!(v.group.is_some(), "group stays on V");
        assert_eq!(v.group, s.group, "group stays together");
    }

    #[test]
    fn cutting_an_unknown_selected_id_is_refused_without_touching_the_clipboard() {
        let mut f = edit_fixture();
        copy_independent_as_old_clipboard(&mut f);
        f.studio.selection = vec!["not-an-item".to_owned()];
        f.studio.flush_commit();
        let before = edit_state(&f.studio);
        f.studio.cut_selected_clips();
        assert_refused_unchanged(&f.studio, &before, "cut unknown id");
        assert!(linked_audio_intact(&f.studio, &f));
    }

    #[test]
    fn keep_range_refuses_to_split_a_relation_when_linked_audio_is_trimmed() {
        let mut f = edit_fixture();
        f.studio.apply(Command::TrimClip {
            item: f.sound,
            edge: Edge::Tail,
            delta: doc_view::dur(-4.0),
            ripple: false,
        });
        f.studio.flush_commit();
        assert!(
            (doc_view::len_s(doc_view::item(f.studio.committed(), f.sound).unwrap()) - 6.0).abs()
                < 0.02,
            "S is trimmed to 6 s"
        );
        f.studio.range_in = Some(0.0);
        f.studio.range_out = Some(6.0);
        f.studio.playhead = 1.0;
        let before = edit_state(&f.studio);
        f.studio.range_keep();
        assert_refused_unchanged(&f.studio, &before, "keep range splitting a relation");
        assert!(linked_audio_intact(&f.studio, &f));
    }

    #[test]
    fn a_refused_cut_keeps_a_pending_title_edit_and_does_not_commit_it() {
        let mut f = edit_fixture();
        let title = f
            .studio
            .apply(Command::AddTextClip {
                start: doc_view::tick(0.0),
                len: Some(doc_view::len(10.0)),
                lane: None,
                above: true,
                offset_y: None,
                title: None,
            })
            .expect("title is added")
            .typed::<ItemId>()
            .expect("title id");
        let title_lane = doc_view::item(f.studio.committed(), title)
            .expect("title clip")
            .lane;
        f.studio.toggle_lock(&title_lane.to_string());
        select_ids(&mut f.studio, &[title]);
        f.studio
            .clip_set_text(crate::ui::ClipTextField::Content, "pending edit");
        assert!(f.studio.commit_pending, "the text edit is pending");
        assert_eq!(
            doc_view::item(f.studio.doc(), title)
                .expect("title in echo")
                .name,
            "pending edit",
            "the echo shows the pending words"
        );
        let session_before = f.studio.session.as_ref().unwrap().document();
        assert_ne!(
            doc_view::item(&session_before, title).unwrap().name,
            "pending edit",
            "the pending edit has not reached the session yet"
        );
        let before = edit_state(&f.studio);
        f.studio.cut_selected_clips();
        assert_refused_unchanged(&f.studio, &before, "cut on locked title with pending edit");
        assert!(f.studio.commit_pending, "the pending edit was not flushed");
        assert_eq!(
            doc_view::item(f.studio.doc(), title)
                .expect("title in echo")
                .name,
            "pending edit",
            "the pending words survive the refusal"
        );
    }

    #[test]
    fn batch_failure_in_a_real_session_saves_and_reopens_unchanged() {
        let mut f = edit_fixture();
        f.studio.flush_commit();
        let before_doc = f.studio.session.as_ref().unwrap().document();
        let before = edit_state(&f.studio);
        let result = f.studio.apply(Command::Batch {
            commands: vec![
                Command::UpdateClip {
                    item: f.independent,
                    patch: ItemPatch {
                        opacity: Some(0.25),
                        ..ItemPatch::default()
                    },
                },
                Command::KeepRange {
                    from: doc_view::tick(5.0),
                    to: doc_view::tick(2.0),
                },
            ],
        });
        assert!(result.is_none(), "the failed batch creates no id");
        assert_refused_unchanged(&f.studio, &before, "batch failure");
        assert_eq!(
            doc_view::item(f.studio.committed(), f.independent)
                .unwrap()
                .picture
                .opacity
                .value,
            1.0,
            "the valid first command was rolled back"
        );
        f.studio
            .session
            .as_mut()
            .unwrap()
            .save(None)
            .expect("the isolated project saves");
        let copy_root = f.root.join("copy");
        copy_dir_all(&f.project_path, &copy_root.join("project")).expect("isolated copy");
        let reopened_host =
            Host::start_for_test(AppDirs::under(&copy_root.join("app"))).expect("copy host");
        let mut reopened = Studio::new(reopened_host);
        reopened
            .open_project_at(copy_root.join("project").to_str().unwrap())
            .expect("the isolated copy opens");
        assert!(
            reopened
                .session
                .as_ref()
                .unwrap()
                .document()
                .same_content(&before_doc),
            "save and reopen the isolated copy shows the unchanged document"
        );
        assert_eq!(
            doc_view::item(reopened.committed(), f.independent)
                .unwrap()
                .picture
                .opacity
                .value,
            1.0,
            "the valid first command is still absent after reopening"
        );
    }

    #[test]
    fn paste_attributes_in_a_real_session_counts_skips_and_undoes_once() {
        let mut f = edit_fixture();
        let _language = crate::i18n::language_lock();
        crate::i18n::select("en", &f.studio.host.dirs);
        let media_id = match &doc_view::item(f.studio.committed(), f.video)
            .expect("V")
            .content
        {
            Content::Media(cut) => cut.media,
            _ => panic!("V is media"),
        };
        let same = f
            .studio
            .apply(Command::AddClip {
                media: media_id,
                lane: f.video_lane,
                start: doc_view::tick(30.0),
                ripple: false,
            })
            .expect("same clip is placed")
            .typed::<ItemId>()
            .expect("same id");
        let locked_lane = f
            .studio
            .apply(Command::AddTrack { bottom: false })
            .expect("a separate track for the locked target")
            .typed::<LaneId>()
            .expect("locked lane id");
        let locked = f
            .studio
            .apply(Command::AddClip {
                media: media_id,
                lane: locked_lane,
                start: doc_view::tick(0.0),
                ripple: false,
            })
            .expect("locked target clip is placed")
            .typed::<ItemId>()
            .expect("locked target id");
        for item in [f.independent, same] {
            f.studio.apply(Command::SetClipTransform {
                item,
                offset_x: None,
                offset_y: None,
                rotation: Some(12.0),
                scale: Some(1.5),
                stretch_x: None,
                stretch_y: None,
            });
        }
        f.studio.apply(Command::UpdateClip {
            item: f.independent,
            patch: ItemPatch {
                opacity: Some(0.5),
                ..ItemPatch::default()
            },
        });
        f.studio.apply(Command::UpdateClip {
            item: same,
            patch: ItemPatch {
                opacity: Some(0.5),
                ..ItemPatch::default()
            },
        });
        f.studio.flush_commit();
        // The fourth target is a video that would be modified if unlocked
        // (default rotation/opacity differ from the copied source), but its
        // track is locked before Paste Attributes opens.
        let locked_probe = doc_view::item(f.studio.committed(), locked)
            .expect("locked target")
            .clone();
        assert!(locked_probe.picture.rotation.value.abs() < 1e-3);
        assert!((locked_probe.picture.opacity.value - 1.0).abs() < 1e-3);
        f.studio.toggle_lock(&locked_lane.to_string());
        assert!(f.studio.lane_locked(locked_lane));
        f.studio.copy_settings(&f.independent.to_string());
        select_ids(&mut f.studio, &[f.video, locked, same, f.sound]);
        f.studio.paste_settings(None);
        assert!(f.studio.paste_session.is_some(), "paste sheet opens");
        {
            let session = f.studio.paste_session.as_ref().expect("session");
            assert!(
                session
                    .rows
                    .iter()
                    .any(|row| !row.header && row.key == "rotation"),
                "rotation option is offered"
            );
            assert!(
                session
                    .rows
                    .iter()
                    .any(|row| !row.header && row.key == "opacity_blend"),
                "opacity option is offered"
            );
        }
        f.studio.paste_attr_all(false);
        f.studio.paste_attr_toggle("rotation");
        f.studio.paste_attr_toggle("opacity_blend");
        let before = edit_state(&f.studio);
        let before_doc = f.studio.session.as_ref().unwrap().document();
        f.studio.paste_attr_confirm();
        assert!(f.studio.paste_session.is_none(), "paste sheet closes");
        assert_eq!(
            f.studio.toast.kind,
            ToastKind::Done,
            "paste succeeds: {}",
            f.studio.toast.message
        );
        assert_eq!(
            f.studio.toast.message,
            "Pasted to 1 clip(s); skipped 1 locked, 1 incompatible, 1 unchanged.",
            "actual entry counts modified/locked/incompatible/unchanged exactly once"
        );
        assert_eq!(f.studio.revision, before.revision + 1, "one batch commit");
        let after_doc = f.studio.session.as_ref().unwrap().document();
        let v = doc_view::item(&after_doc, f.video).expect("V");
        let same_item = doc_view::item(&after_doc, same).expect("same");
        let audio = doc_view::item(&after_doc, f.sound).expect("S");
        let locked_item = doc_view::item(&after_doc, locked).expect("locked target");
        assert!(
            (v.picture.rotation.value - 12.0).abs() < 1e-3,
            "V rotation changed"
        );
        assert!(
            (v.picture.opacity.value - 0.5).abs() < 1e-3,
            "V opacity changed"
        );
        assert_eq!(
            locked_item,
            doc_view::item(&before_doc, locked).expect("locked before"),
            "locked target is untouched"
        );
        assert_eq!(
            same_item,
            doc_view::item(&before_doc, same).expect("same before"),
            "unchanged target is untouched"
        );
        assert_eq!(
            audio,
            doc_view::item(&before_doc, f.sound).expect("audio before"),
            "incompatible audio target is untouched"
        );
        f.studio.undo();
        assert!(
            f.studio
                .session
                .as_ref()
                .unwrap()
                .document()
                .same_content(&before_doc),
            "one undo restores all four targets exactly"
        );
        f.studio.redo();
        assert!(
            f.studio
                .session
                .as_ref()
                .unwrap()
                .document()
                .same_content(&after_doc),
            "one redo restores the exact paste"
        );
        crate::i18n::select("en", &f.studio.host.dirs);
    }

    #[test]
    fn r2b_paste_attributes_all_locked_targets_report_nothing_to_paste_in_both_languages() {
        let fixtures = [
            ("en", "None of the selected attributes can be applied"),
            ("zh-Hans", "所选属性无法应用，或未勾选任何属性"),
        ]
        .map(|(code, expected)| (code, expected, edit_fixture()));
        let _language = crate::i18n::language_lock();
        for (code, expected, mut f) in fixtures {
            crate::i18n::select(code, &f.studio.host.dirs);
            f.studio.copy_settings(&f.independent.to_string());
            f.studio.toggle_lock(&f.video_lane.to_string());
            f.studio.toggle_lock(&f.sound_lane.to_string());
            select_ids(&mut f.studio, &[f.video, f.sound]);
            f.studio.flush_commit();
            let before = edit_state(&f.studio);
            let before_doc = f.studio.session.as_ref().unwrap().document();
            f.studio.paste_settings(None);
            assert!(
                f.studio.paste_session.is_none(),
                "{code}: no sheet opens when every target is locked"
            );
            assert_eq!(f.studio.toast.message, expected, "{code}: refusal prompt");
            assert_eq!(
                f.studio.toast.token,
                before.toast_token.wrapping_add(1),
                "{code}: one prompt"
            );
            assert!(
                f.studio
                    .session
                    .as_ref()
                    .unwrap()
                    .document()
                    .same_content(&before_doc),
                "{code}: document unchanged"
            );
            assert_eq!(f.studio.selection, before.selection, "{code}: selection");
            assert_eq!(f.studio.revision, before.revision, "{code}: revision");
            assert_eq!(f.studio.dirty, before.dirty, "{code}: dirty flag");
            assert_eq!(
                doc_view::item(f.studio.committed(), f.video).cloned(),
                doc_view::item(&before_doc, f.video).cloned(),
                "{code}: locked V unchanged"
            );
            assert_eq!(
                doc_view::item(f.studio.committed(), f.sound).cloned(),
                doc_view::item(&before_doc, f.sound).cloned(),
                "{code}: locked S unchanged"
            );
            crate::i18n::select("en", &f.studio.host.dirs);
        }
    }

    #[test]
    fn r2b_paste_attributes_relocks_before_confirm_and_reports_zero_paste_in_both_languages() {
        let fixtures = [
            (
                "en",
                "Pasted to 0 clip(s); skipped 1 locked, 0 incompatible, 0 unchanged.",
            ),
            (
                "zh-Hans",
                "已粘贴到 0 个片段；跳过锁定 1、不兼容 0、无变化 0。",
            ),
        ]
        .map(|(code, expected)| (code, expected, edit_fixture()));
        let _language = crate::i18n::language_lock();
        for (code, expected, mut f) in fixtures {
            crate::i18n::select(code, &f.studio.host.dirs);
            f.studio.apply(Command::SetClipTransform {
                item: f.independent,
                offset_x: None,
                offset_y: None,
                rotation: Some(12.0),
                scale: Some(1.5),
                stretch_x: None,
                stretch_y: None,
            });
            f.studio.apply(Command::UpdateClip {
                item: f.independent,
                patch: ItemPatch {
                    opacity: Some(0.5),
                    ..ItemPatch::default()
                },
            });
            f.studio.flush_commit();
            f.studio.copy_settings(&f.independent.to_string());
            select_ids(&mut f.studio, &[f.video]);
            f.studio.paste_settings(None);
            assert!(
                f.studio.paste_session.is_some(),
                "{code}: paste sheet opens while the target is editable"
            );
            f.studio.paste_attr_all(false);
            f.studio.paste_attr_toggle("rotation");
            f.studio.paste_attr_toggle("opacity_blend");
            // The lane becomes locked after the sheet has already opened.
            f.studio.toggle_lock(&f.video_lane.to_string());
            f.studio.flush_commit();
            assert!(f.studio.lane_locked(f.video_lane));
            let before = edit_state(&f.studio);
            let before_doc = f.studio.session.as_ref().unwrap().document();
            f.studio.paste_attr_confirm();
            assert_eq!(
                f.studio.toast.kind,
                ToastKind::Failed,
                "{code}: zero-modification confirmation is a failure notice"
            );
            assert_eq!(
                f.studio.toast.message, expected,
                "{code}: zero-paste prompt"
            );
            assert!(
                f.studio.paste_session.is_some(),
                "{code}: the sheet stays open for retry/cancel"
            );
            assert_refused_unchanged(
                &f.studio,
                &before,
                &format!("{code}: target locked after opening sheet"),
            );
            let v = doc_view::item(f.studio.committed(), f.video).expect("V");
            let old_v = doc_view::item(&before_doc, f.video).expect("old V");
            assert_eq!(v, old_v, "{code}: locked target content unchanged");
            assert!(v.picture.rotation.value.abs() < 1e-3);
            assert!((v.picture.opacity.value - 1.0).abs() < 1e-3);
            f.studio.paste_attr_cancel();
            assert!(f.studio.paste_session.is_none());
            crate::i18n::select("en", &f.studio.host.dirs);
        }
    }
}
