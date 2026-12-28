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
            if item.group.is_none() && item.link.is_none() {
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
    fn range_relation_conflict(&self, targets: &[ItemId], _keep_whole: bool) -> bool {
        let doc = self.doc();
        let ids: HashSet<ItemId> = targets.iter().copied().collect();
        let all: Vec<(ItemId, &Item)> = doc_view::items(doc);
        let mut related: Vec<ItemId> = Vec::new();
        for id in targets {
            let Some(item) = doc_view::item(doc, *id) else {
                continue;
            };
            if let Some(group) = item.group.as_deref() {
                for (other, _) in &all {
                    if doc_view::item(doc, *other)
                        .is_some_and(|i| i.group.as_deref() == Some(group))
                    {
                        related.push(*other);
                    }
                }
            }
            if let Some(link) = &item.link {
                related.push(link.to);
                for (other, other_item) in &all {
                    if other_item.link.as_ref().is_some_and(|l| l.to == *id) {
                        related.push(*other);
                    }
                }
            }
        }
        related.iter().any(|other| {
            !ids.contains(other) || {
                doc_view::item(doc, *other).is_some_and(|item| self.lane_locked(item.lane))
            }
        })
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
        if self.range_relation_conflict(&items, false) {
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
        if self.range_relation_conflict(&targets, false) {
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
    use concat_doc::commands::{Command, ItemPatch};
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
}
