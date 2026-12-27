// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors
//! In and out points on the timeline: mark a range, select what crosses it,
//! remove it, keep only it, or hand it to the export.

use concat_doc::commands::Command;
use concat_doc::model::MediaKind;
use concat_doc::{Tick, TickDur};

use super::*;

impl Studio {
    /// Where the timeline's in/out marks stand, normalised so the in point
    /// is never after the out point. Both marks are needed for a range.
    pub fn range_bounds(&self) -> Option<(f32, f32)> {
        let (a, b) = (self.range_in?, self.range_out?);
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        (hi - lo > 1e-4).then_some((lo.max(0.0), hi.max(0.0)))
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
        let (a, b) = self.range_bounds()?;
        Some((doc_view::tick(f64::from(a)), doc_view::tick(f64::from(b))))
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
            self.notify(&t("studio.rangeNeedsBoth"), true);
            return;
        };
        let items = self.range_candidates();
        if items.is_empty() {
            self.notify(&t("studio.rangeNoClips"), true);
            return;
        }
        let Some((a, _)) = self.range_bounds() else {
            return;
        };
        self.flush_commit();
        self.pause();
        self.apply(Command::RemoveRange {
            items,
            from,
            to,
            ripple: self.prefs.magnetic(),
        });
        self.range_in = None;
        self.range_out = None;
        self.seek(a);
        self.notify(&t("studio.rangeDeleted"), false);
    }

    /// Keep only what is inside the marked range: everything outside is
    /// removed and what stays slides to the start of the timeline.
    pub fn range_keep(&mut self) {
        if self.range_bounds().is_none() {
            self.notify(&t("studio.rangeNeedsBoth"), true);
            return;
        }
        let Some((from, to)) = self.range_ticks() else {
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
        self.flush_commit();
        self.pause();
        self.apply(Command::KeepRange { from, to });
        self.range_in = None;
        self.range_out = None;
        self.seek(0.0);
        self.notify(&t("studio.rangeKept"), false);
    }

    /// Ctrl+X: put the selection on the clipboard and take it off the
    /// timeline, closing the gap when the timeline is magnetic.
    pub fn cut_selected_clips(&mut self) {
        if self.selection.is_empty() {
            return;
        }
        self.copy_clips(None);
        if self.clipboard.is_empty() {
            return;
        }
        self.end_audition();
        self.remove_selected(self.prefs.magnetic());
        self.transition_selected = None;
        self.notify(&t("studio.cutSelection"), false);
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
