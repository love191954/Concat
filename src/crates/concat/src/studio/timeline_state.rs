// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors
//! Per-timeline view state and the one rule every switch follows: save the
//! old timeline before the command, commit the switch, then restore the new
//! timeline's own selection, playhead and in/out marks. A failed switch
//! leaves the old state untouched.

use concat_doc::commands::Command;

use super::edit::EditOutcome;
use super::*;

#[derive(Clone, Debug, Default)]
pub(crate) struct TimelineViewState {
    pub selection: Vec<String>,
    pub playhead: f32,
    pub range_in: Option<f32>,
    pub range_out: Option<f32>,
}

/// Keep only ids that are actual items of `sequence` in `doc`.
fn legal_selection(doc: &Doc, sequence: SequenceId, ids: &[String]) -> Vec<String> {
    ids.iter()
        .filter(|id| {
            doc_view::parse::<ItemId>(id).is_some_and(|item| {
                doc_view::item(doc, item)
                    .is_some_and(|clip| doc_view::sequence_of(doc, clip) == Some(sequence))
            })
        })
        .cloned()
        .collect()
}

fn clamped_playhead(playhead: f32, duration: f32) -> f32 {
    if playhead.is_finite() {
        playhead.clamp(0.0, duration.max(0.0))
    } else {
        0.0
    }
}

impl Studio {
    pub(crate) fn clear_timeline_states(&mut self) {
        self.timeline_states.clear();
    }

    /// Keep an open export sheet bound to the timeline currently shown.
    pub(crate) fn sync_export_timeline(&mut self) {
        if !self.export.open {
            return;
        }
        let showing = doc_view::showing(self.committed());
        let project = self
            .session
            .as_ref()
            .map(|session| session.path().to_owned());
        let valid = self.valid_range_bounds().is_some();
        let name = doc_view::sequence(self.committed())
            .map(|sequence| sequence.name.clone())
            .unwrap_or_default();
        self.export
            .sync_timeline(showing, project.as_deref(), valid, &name);
    }

    fn capture_timeline_state(&self) -> TimelineViewState {
        TimelineViewState {
            selection: self.selection.clone(),
            playhead: self.playhead,
            range_in: self.range_in,
            range_out: self.range_out,
        }
    }

    pub(crate) fn remember_timeline_state(&mut self, sequence: SequenceId) {
        let state = self.capture_timeline_state();
        self.timeline_states.insert(sequence, state);
    }

    /// Drop selected ids that no longer belong to `sequence` (deleted clips,
    /// clips of another timeline, or an id that is not an item at all).
    fn valid_selection_for(&self, sequence: SequenceId) -> Vec<String> {
        legal_selection(self.committed(), sequence, &self.selection)
    }

    fn restore_timeline_state(&mut self, sequence: SequenceId, state: TimelineViewState) {
        let duration = self.duration().max(0.0);
        self.selection = legal_selection(self.committed(), sequence, &state.selection);
        self.playhead = clamped_playhead(state.playhead, duration);
        self.range_in = state.range_in.filter(|v| v.is_finite() && *v >= 0.0);
        self.range_out = state.range_out.filter(|v| v.is_finite() && *v >= 0.0);
        self.transition_selected = None;
        self.hover = None;
        self.crop_mode = None;
    }

    /// Cancel transient views tied to the timeline being left: selected
    /// transition, audition, hover preview and the drag echo. Commits a
    /// pending inspector edit first so it lands on the timeline it was made
    /// for.
    fn leave_timeline_view(&mut self) {
        self.flush_commit();
        self.transition_selected = None;
        self.hover = None;
        self.crop_mode = None;
        self.end_audition();
        self.echo = None;
        self.commit_pending = false;
        self.gesture = Gesture::None;
    }

    fn remember_removed_timelines(&mut self) {
        if self.session.is_none() {
            self.timeline_states.clear();
            return;
        }
        let existing: HashSet<SequenceId> = self.doc().sequences.ids().collect();
        self.timeline_states.retain(|seq, _| existing.contains(seq));
    }

    /// Switch the visible timeline without losing either timeline's own
    /// selection, playhead, or in/out marks. Failure keeps the old state.
    pub(crate) fn switch_timeline(&mut self, target: SequenceId) -> bool {
        let Some(current) = doc_view::showing(self.committed()) else {
            return false;
        };
        if current == target {
            return true;
        }
        if !self.committed().sequences.contains(target) {
            self.notify(&t("studio.timelineGone"), true);
            return false;
        }
        if self.playing {
            self.pause();
        }
        self.leave_timeline_view();
        let old_state = self.capture_timeline_state();
        let resume_preview = std::mem::replace(&mut self.defer_preview, true);
        let outcome = self.apply_result(Command::SelectTimeline { sequence: target });
        self.defer_preview = resume_preview;
        match outcome {
            EditOutcome::Committed(_) => {
                if self.committed().sequences.contains(current) {
                    self.timeline_states.insert(current, old_state);
                }
                let next = self
                    .timeline_states
                    .get(&target)
                    .cloned()
                    .unwrap_or_default();
                self.restore_timeline_state(target, next);
                self.remember_removed_timelines();
                self.sync_export_timeline();
                self.host.playback.seek(f64::from(self.playhead));
                self.request_preview();
                true
            }
            EditOutcome::Unchanged(_) => true,
            EditOutcome::Refused(error) => {
                // apply_result did not edit the document; keep the old
                // state exactly as it was before the attempt.
                self.selection = old_state.selection;
                self.playhead = old_state.playhead;
                self.range_in = old_state.range_in;
                self.range_out = old_state.range_out;
                self.notify(&tf("studio.timelineSwitchFailed", &[&error]), true);
                false
            }
        }
    }

    /// Run a command that may add, remove, import or otherwise switch the
    /// shown timeline, applying the same save-before/restore-after rule.
    pub(crate) fn apply_timeline_change(&mut self, command: Command) -> EditOutcome {
        if self.playing {
            self.pause();
        }
        self.leave_timeline_view();
        let old_seq = doc_view::showing(self.committed());
        let old_state = self.capture_timeline_state();
        let resume_preview = std::mem::replace(&mut self.defer_preview, true);
        let outcome = self.apply_result(command);
        self.defer_preview = resume_preview;
        if outcome.is_committed() {
            let new_seq = doc_view::showing(self.committed());
            if let Some(old) = old_seq
                && Some(old) != new_seq
                && self.committed().sequences.contains(old)
            {
                self.timeline_states.insert(old, old_state);
            }
            if new_seq != old_seq {
                if let Some(new) = new_seq {
                    let state = self.timeline_states.get(&new).cloned().unwrap_or_default();
                    self.restore_timeline_state(new, state);
                } else {
                    self.selection.clear();
                    self.playhead = 0.0;
                    self.range_in = None;
                    self.range_out = None;
                }
            }
            self.remember_removed_timelines();
            self.sync_export_timeline();
            self.host.playback.seek(f64::from(self.playhead));
            self.request_preview();
        } else if let EditOutcome::Refused(error) = &outcome {
            self.selection = old_state.selection;
            self.playhead = old_state.playhead;
            self.range_in = old_state.range_in;
            self.range_out = old_state.range_out;
            let error = error.clone();
            self.notify(&error, true);
        }
        outcome
    }

    /// Call after an edit, undo or redo: if the showing timeline changed
    /// under history, keep both timelines' saved view state straight.
    pub(crate) fn sync_timeline_after_history(&mut self, before: Option<SequenceId>) {
        let after = doc_view::showing(self.committed());
        if after == before {
            // Same timeline: keep the selection history gave, but only
            // valid ids of this timeline survive.
            if let Some(seq) = after {
                self.selection = self.valid_selection_for(seq);
            } else {
                self.selection.clear();
            }
            let duration = self.duration().max(0.0);
            if !self.playhead.is_finite() {
                self.playhead = 0.0;
            }
            self.playhead = self.playhead.clamp(0.0, duration);
            return;
        }
        if let Some(new) = after {
            let state = self.timeline_states.get(&new).cloned().unwrap_or_default();
            self.restore_timeline_state(new, state);
        } else {
            self.selection.clear();
            self.playhead = 0.0;
            self.range_in = None;
            self.range_out = None;
        }
        self.remember_removed_timelines();
        if after != before {
            self.sync_export_timeline();
        }
    }

    /// After undo/redo on the same timeline, an explicit selection restored
    /// by history wins, provided every id is legal on this timeline.
    pub(crate) fn adopt_history_selection(&mut self, selection: Option<&[ItemId]>) {
        let Some(seq) = doc_view::showing(self.committed()) else {
            self.selection.clear();
            return;
        };
        if let Some(selection) = selection {
            let ids: Vec<String> = selection.iter().map(ItemId::to_string).collect();
            self.selection = legal_selection(self.committed(), seq, &ids);
        } else {
            self.selection = self.valid_selection_for(seq);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{TimelineViewState, clamped_playhead, legal_selection};
    use crate::doc_view;
    use crate::doc_view::bench::Bench;
    use concat_doc::commands::Command;
    use concat_doc::model::MediaKind;

    #[test]
    fn selection_is_filtered_to_the_timeline_it_belongs_to() {
        let mut bench = Bench::new();
        let seq_a = doc_view::showing(bench.doc()).expect("timeline A");
        let media = bench.add_media("a.mov", MediaKind::Video, 5.0);
        let lane_a = bench.main_lane();
        let clip_a = bench.add_clip(media, lane_a, 0.0);
        bench.apply(&Command::AddTimeline);
        let seq_b = doc_view::showing(bench.doc()).expect("timeline B");
        assert_ne!(seq_a, seq_b);
        let lane_b = bench.main_lane();
        let clip_b = bench.add_clip(media, lane_b, 0.0);
        let ids = vec![clip_a.to_string(), clip_b.to_string()];
        assert_eq!(
            legal_selection(bench.doc(), seq_a, &ids),
            vec![clip_a.to_string()]
        );
        assert_eq!(
            legal_selection(bench.doc(), seq_b, &ids),
            vec![clip_b.to_string()]
        );
        assert_eq!(
            legal_selection(bench.doc(), seq_a, &["not-an-item".into()]),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_fresh_timeline_state_has_no_marks_selection_and_a_clamped_playhead() {
        let fresh = TimelineViewState::default();
        assert!(fresh.selection.is_empty());
        assert_eq!(fresh.range_in, None);
        assert_eq!(fresh.range_out, None);
        assert_eq!(clamped_playhead(12.0, 5.0), 5.0);
        assert_eq!(clamped_playhead(-2.0, 5.0), 0.0);
        assert_eq!(clamped_playhead(f32::NAN, 5.0), 0.0);
        assert_eq!(clamped_playhead(2.5, 0.0), 0.0);
    }
}
