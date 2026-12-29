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
    use concat_doc::model::{Content, LaneId, Media, MediaId, Size};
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
        let mut f = edit_fixture();
        copy_independent_as_old_clipboard(&mut f);
        f.studio.prefs.set_magnetic(false);
        f.studio.toggle_lock(&f.sound_lane.to_string());
        assert!(f.studio.lane_locked(f.sound_lane));
        select_ids(&mut f.studio, &[f.video]);
        f.studio.flush_commit();
        let before = edit_state(&f.studio);
        f.studio.delete_selected();
        assert_refused_unchanged(&f.studio, &before, "plain delete");
        assert!(linked_audio_intact(&f.studio, &f));
    }

    #[test]
    fn r2b_clip_menu_delete_protects_the_locked_audio_dependency() {
        let mut f = edit_fixture();
        copy_independent_as_old_clipboard(&mut f);
        f.studio.prefs.set_magnetic(false);
        f.studio.toggle_lock(&f.sound_lane.to_string());
        assert!(f.studio.lane_locked(f.sound_lane));
        select_ids(&mut f.studio, &[f.video]);
        f.studio.flush_commit();
        let before = edit_state(&f.studio);
        f.studio.clip_action(&f.video.to_string(), "delete");
        assert_refused_unchanged(&f.studio, &before, "clip menu delete");
        assert!(linked_audio_intact(&f.studio, &f));
    }

    #[test]
    fn l4_unlocked_linked_pair_cuts_once_and_undo_redo_restore_the_relation() {
        let mut f = edit_fixture();
        select_ids(&mut f.studio, &[f.video, f.sound]);
        f.studio.flush_commit();
        let before = edit_state(&f.studio);
        let original_doc = f.studio.session.as_ref().unwrap().document();
        let v_start = doc_view::start_s(doc_view::item(&original_doc, f.video).unwrap());
        let s_start = doc_view::start_s(doc_view::item(&original_doc, f.sound).unwrap());
        let v_len = doc_view::len_s(doc_view::item(&original_doc, f.video).unwrap());
        let s_len = doc_view::len_s(doc_view::item(&original_doc, f.sound).unwrap());

        f.studio.cut_selected_clips();
        assert_eq!(f.studio.revision, before.revision + 1, "L4 one commit");
        let after_cut_doc = f.studio.session.as_ref().unwrap().document();
        assert!(
            doc_view::item(f.studio.committed(), f.video).is_none(),
            "L4 V is cut"
        );
        assert!(
            doc_view::item(f.studio.committed(), f.sound).is_none(),
            "L4 S is cut"
        );
        assert_eq!(f.studio.clipboard.len(), 2, "L4 both clips are held");
        assert_eq!(f.studio.toast.kind, ToastKind::Done);

        f.studio.undo();
        let after_undo = f.studio.session.as_ref().unwrap().document();
        let v = doc_view::item(&after_undo, f.video).expect("L4 undo restores V");
        let s = doc_view::item(&after_undo, f.sound).expect("L4 undo restores S");
        assert!(v.link.is_none(), "L4 undo keeps V unlinked");
        assert_eq!(
            s.link.as_ref().map(|link| link.to),
            Some(f.video),
            "L4 undo restores S -> V"
        );
        assert_eq!((v.lane, s.lane), (f.video_lane, f.sound_lane));
        assert_eq!(
            (doc_view::start_s(v), doc_view::start_s(s)),
            (v_start, s_start),
            "L4 undo restores starts"
        );
        assert_eq!(
            (doc_view::len_s(v), doc_view::len_s(s)),
            (v_len, s_len),
            "L4 undo restores lengths"
        );

        f.studio.redo();
        assert!(
            f.studio
                .session
                .as_ref()
                .unwrap()
                .document()
                .same_content(&after_cut_doc),
            "L4 redo returns to the same cut document"
        );
        assert!(doc_view::item(f.studio.committed(), f.video).is_none());
        assert!(doc_view::item(f.studio.committed(), f.sound).is_none());

        // Pasting the cut pair back does not leave a dangling link: under
        // the project's existing copy rules, copies start unlinked.
        f.studio.playhead = 0.0;
        let before_paste = doc_view::items(f.studio.committed()).len();
        f.studio.paste_clips(None);
        let pasted_count = doc_view::items(f.studio.committed()).len() - before_paste;
        eprintln!(
            "L4 paste after cutting the linked pair: {pasted_count} clip(s) placed, selection={:?}, toast={}",
            f.studio.selection, f.studio.toast.message
        );
        assert!(
            pasted_count == 2,
            "L4 expected two clips, got {pasted_count}: selection={:?} toast={}",
            f.studio.selection,
            f.studio.toast.message
        );
        let pasted: Vec<(String, &concat_doc::model::Item)> = f
            .studio
            .clips()
            .into_iter()
            .filter(|(id, _)| f.studio.selection.contains(id))
            .collect();
        assert_eq!(pasted.len(), pasted_count, "L4 pasted clips are selected");
        assert!(
            pasted
                .iter()
                .all(|(_, item)| item.link.as_ref().is_none_or(|link| {
                    doc_view::item(f.studio.committed(), link.to).is_some()
                })),
            "L4 pasted clips have no dangling link"
        );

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
        f.studio.copy_settings(&f.independent.to_string());
        select_ids(&mut f.studio, &[f.video, same, f.sound]);
        f.studio.paste_settings(None);
        assert!(f.studio.paste_session.is_some(), "paste sheet opens");
        f.studio.paste_attr_all(false);
        f.studio.paste_attr_toggle("rotation");
        f.studio.paste_attr_toggle("opacity_blend");
        let before = edit_state(&f.studio);
        f.studio.paste_attr_confirm();
        assert!(f.studio.paste_session.is_none(), "paste sheet closes");
        assert_eq!(
            f.studio.toast.kind,
            ToastKind::Done,
            "paste succeeds: {}",
            f.studio.toast.message
        );
        eprintln!("04 paste notice: {}", f.studio.toast.message);
        assert_eq!(f.studio.revision, before.revision + 1, "one batch commit");
        let doc = f.studio.committed();
        let v = doc_view::item(doc, f.video).expect("V");
        let same_item = doc_view::item(doc, same).expect("same");
        let audio = doc_view::item(doc, f.sound).expect("S");
        assert!(
            (v.picture.rotation.value - 12.0).abs() < 1e-3,
            "V rotation changed"
        );
        assert!(
            (v.picture.opacity.value - 0.5).abs() < 1e-3,
            "V opacity changed"
        );
        assert!(
            (same_item.picture.rotation.value - 12.0).abs() < 1e-3,
            "same target stays 12 degrees"
        );
        assert!(
            (same_item.picture.opacity.value - 0.5).abs() < 1e-3,
            "same target stays 0.5 opacity"
        );
        assert!(
            (audio.picture.rotation.value).abs() < 1e-3,
            "audio target is untouched"
        );
        f.studio.undo();
        let undone = doc_view::item(f.studio.committed(), f.video).expect("V");
        assert!(undone.picture.rotation.value.abs() < 1e-3, "undo rotation");
        assert!(
            (undone.picture.opacity.value - 1.0).abs() < 1e-3,
            "undo opacity"
        );
        f.studio.redo();
        let redone = doc_view::item(f.studio.committed(), f.video).expect("V");
        assert!(
            (redone.picture.rotation.value - 12.0).abs() < 1e-3,
            "redo rotation"
        );
        assert!(
            (redone.picture.opacity.value - 0.5).abs() < 1e-3,
            "redo opacity"
        );
    }
}
