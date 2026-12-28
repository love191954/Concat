// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors
//! The keyboard, and the menu's verbs.

use super::menus::PlayheadSide;
use super::*;

impl Studio {
    // ── the keyboard, and the menu's verbs ──

    /// A chord from the window's key table; see `Editor.shortcut`. The view
    /// chords - zoom, the playhead's ends, the sheets - go through the app
    /// menu's own handler in lib.rs, so a key and the row that advertises
    /// it are one thing.
    pub fn shortcut(&mut self, action: &str) {
        log::debug!("shortcut: {action}");
        match action {
            // The selected clips when there are any, as the tray's button
            // and the menu split: the chord cut every track under the
            // playhead whatever was selected, titles and music with it.
            "split" => {
                let at = self.playhead;
                self.split_at(at, true);
            }
            "split-selected" => {
                let at = self.playhead;
                self.split_at(at, true);
            }
            // B: the razor, on and off. A returns to the plain arrow.
            "split-tool" => {
                self.lanes.tool = if self.lanes.tool == TimelineTool::Split {
                    TimelineTool::Select
                } else {
                    TimelineTool::Split
                };
            }
            "select-tool" => self.lanes.tool = TimelineTool::Select,
            // T: a plain title at the playhead.
            "add-text" => self.place_at_playhead("text:default:Title"),
            // Q / W: the clip loses what is left, or right,
            // of the playhead.
            "delete-left" => self.delete_to_playhead(PlayheadSide::Left),
            "delete-right" => self.delete_to_playhead(PlayheadSide::Right),
            // C: the picture selected is cropped on the monitor, or let go.
            "crop" => self.toggle_crop(),
            "select-all" => self.select_all(),
            "select-captions" => self.select_all_captions(),
            // The phone's way out of the clip tools: nothing selected, the
            // way a press on an empty lane leaves it.
            "deselect" => {
                self.flush_commit();
                self.end_audition();
                self.selection.clear();
                self.transition_selected = None;
            }
            // ⇧⌫, from the key table; plain ⌫ comes in as its own callback.
            "ripple-delete" => self.ripple_delete_selected(),
            // Copy takes the whole selection; see `copy_clips`. Cut takes it off the
            // timeline and keeps it on the clipboard.
            "copy" => self.copy_clips(None),
            "cut" => self.cut_selected_clips(),
            // In / out points: on the source preview while one is open,
            // otherwise on the timeline. The same keys serve both, as in
            // Jianying and every NLE.
            "range-in" => {
                if self.source.is_some() {
                    self.source_mark_in();
                } else {
                    self.range_mark_in();
                }
            }
            "range-out" => {
                if self.source.is_some() {
                    self.source_mark_out();
                } else {
                    self.range_mark_out();
                }
            }
            "range-clear" => {
                if self.source.is_some() {
                    self.source_clear_range();
                } else {
                    self.range_clear();
                }
            }
            "range-select" => self.range_select(),
            "range-delete" => self.range_delete(),
            "range-keep" => self.range_keep(),
            "select-left" => self.select_side(true),
            "select-right" => self.select_side(false),
            "copy-settings" => {
                if let Some(id) = self.sole_selection() {
                    self.copy_settings(&id);
                }
            }
            "paste-settings" => self.paste_settings(None),
            "swap-clips" => self.swap_selected_clips(),
            "save-snapshot" => {
                self.save_snapshot(true);
            }
            "restore-snapshot" => self.restore_latest_snapshot(),
            "duplicate" | "mute" => {
                if let Some(id) = self.sole_selection() {
                    self.clip_action(&id, action);
                }
            }
            // Shift+D: the selected clips stop taking part in the picture,
            // the mix and the export, without leaving the lane; pressed
            // again they come back.
            "toggle-disabled" => self.toggle_disabled_selected(),
            // The tray's picture verbs. Mirror is the flip the H key does,
            // without the setting that gates the key: a button on the tray
            // is not a key someone might press by accident.
            "mirror" => self.toggle_flip_h(),
            "rotate" => self.rotate_selected(),
            "reverse" => {
                if let Some(id) = self.sole_selection() {
                    self.reverse_clip(&id);
                }
            }
            "freeze" => {
                self.menu_target = None;
                self.freeze_at_playhead();
            }
            // After the selected clip, on its lane, as the menu does; with
            // nothing selected, at the playhead on the rows copied from.
            "paste" => {
                let after = self.sole_selection();
                self.paste_clips(after.as_deref());
            }
            "roll-back" | "roll-forward" | "slip-back" | "slip-forward" | "slide-back"
            | "slide-forward" | "stretch-shorter" | "stretch-longer" => {
                if let Some(id) = self.sole_selection() {
                    if let Some(item) = doc_view::parse::<ItemId>(&id) {
                        self.trim_step(action, Some(item));
                    }
                }
            }
            // Picture framing on the selected clip.
            "fit" | "fill" => self.frame_selected(action == "fill"),
            // Verbs that live on the clip menu: one clip, unless grouping
            // takes everything selected.
            "enhance"
            | "lock"
            | "duck-audio"
            | "auto-reframe-vertical"
            | "auto-reframe-square"
            | "polish-captions"
            | "voice-keep"
            | "voice-remove"
            | "open-compound" => {
                if let Some(id) = self.sole_selection() {
                    self.clip_action(&id, action);
                }
            }
            "detach-audio" => {
                if let Some(id) = self.sole_selection() {
                    self.clip_action(&id, "detach");
                }
            }
            "group" | "ungroup" | "make-compound" => {
                if let Some(id) = self.selected_ids().first().copied() {
                    self.clip_action(&id.to_string(), action);
                }
            }
            "captions" => {
                self.handle(crate::panes::Msg::Captions(
                    crate::panes::captions::CaptionsMsg::Open,
                ));
            }
            "save-frame" => self.save_frame_as(),
            // Timeline markers (M is mute, so Shift+M marks).
            "marker-add" => self.marker_add(),
            "marker-delete" => self.marker_delete(),
            "marker-prev" => self.marker_step(false),
            "marker-next" => self.marker_step(true),
            _ => {}
        }
    }

    /// Timeline markers of the sequence showing, in time order, as the ruler
    /// draws them.
    pub fn timeline_markers(&self) -> Vec<MarkerMarkData> {
        let mut markers: Vec<_> = doc_view::sequence(self.doc())
            .map(|sequence| {
                sequence
                    .markers
                    .iter()
                    .filter_map(|entry| entry.known())
                    .map(|marker| {
                        let color = marker
                            .color
                            .unwrap_or_else(|| model::Color::rgb(255, 159, 10));
                        MarkerMarkData {
                            at: doc_view::secs(marker.at) as f32,
                            name: marker.name.clone().into(),
                            color: doc_view::to_slint(color),
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        markers.sort_by(|a, b| a.at.total_cmp(&b.at));
        markers
    }

    /// Adds a coloured marker at the playhead. A second press within a
    /// twentieth of a second says one is already there instead of stacking.
    pub fn marker_add(&mut self) {
        self.flush_commit();
        let Some(sequence) = doc_view::sequence(self.doc()).cloned() else {
            self.notify(&t("studio.markerNone"), true);
            return;
        };
        let at_seconds = f64::from(self.playhead).max(0.0);
        let existing: Vec<f64> = sequence
            .markers
            .iter()
            .filter_map(|entry| entry.known())
            .map(|marker| doc_view::secs(marker.at))
            .collect();
        if existing
            .iter()
            .any(|seconds| (seconds - at_seconds).abs() < 0.05)
        {
            self.notify(&t("studio.markerExists"), false);
            return;
        }
        let Some(at) = concat_doc::Tick::from_display_seconds(at_seconds) else {
            return;
        };
        let palette = [
            (255, 159, 10),
            (52, 199, 89),
            (10, 132, 255),
            (175, 82, 222),
            (255, 69, 58),
            (255, 214, 10),
        ];
        let (red, green, blue) = palette[existing.len() % palette.len()];
        let color = model::Color::rgb(red, green, blue);
        let name = tf("studio.markerName", &[&(existing.len() + 1).to_string()]);
        self.apply(Command::AddMarker {
            at,
            name: name.clone(),
            color: Some(color),
        });
        self.notify(&tf("studio.markerAdded", &[&name]), false);
    }

    /// Removes the marker nearest the playhead, if one is within half a
    /// second.
    pub fn marker_delete(&mut self) {
        self.flush_commit();
        let Some(sequence) = doc_view::sequence(self.doc()).cloned() else {
            self.notify(&t("studio.markerNone"), true);
            return;
        };
        let playhead = f64::from(self.playhead).max(0.0);
        let nearest = sequence
            .markers
            .iter()
            .filter_map(|entry| entry.known())
            .map(|marker| (marker.id, (doc_view::secs(marker.at) - playhead).abs()))
            .filter(|(_, distance)| *distance <= 0.5)
            .min_by(|a, b| a.1.total_cmp(&b.1));
        let Some((marker, _)) = nearest else {
            self.notify(&t("studio.markerNoNearby"), false);
            return;
        };
        self.apply(Command::RemoveMarker { marker });
        self.notify(&t("studio.markerRemoved"), false);
    }

    /// Jumps the playhead to the next or previous marker.
    pub fn marker_step(&mut self, forward: bool) {
        let Some(sequence) = doc_view::sequence(self.doc()).cloned() else {
            self.notify(&t("studio.markerNone"), true);
            return;
        };
        let playhead = f64::from(self.playhead);
        let mut markers: Vec<(f64, String)> = sequence
            .markers
            .iter()
            .filter_map(|entry| entry.known())
            .map(|marker| (doc_view::secs(marker.at), marker.name.clone()))
            .collect();
        markers.sort_by(|a, b| a.0.total_cmp(&b.0));
        let found = if forward {
            markers
                .iter()
                .find(|(seconds, _)| *seconds > playhead + 0.0001)
        } else {
            markers
                .iter()
                .rev()
                .find(|(seconds, _)| *seconds < playhead - 0.0001)
        };
        let Some((seconds, name)) = found.cloned() else {
            self.notify(&t("studio.markerNoMore"), false);
            return;
        };
        self.pause();
        self.seek(seconds as f32);
        self.notify(&tf("studio.markerJumped", &[&name]), false);
    }

    /// The sounds detached from an item, as the panels hold their ids.
    pub(super) fn detached_from(&self, id: ItemId) -> Vec<String> {
        self.doc()
            .items
            .index()
            .tied_to(id)
            .filter(|other| {
                doc_view::item(self.doc(), *other).is_some_and(|item| {
                    item.link
                        .as_ref()
                        .is_some_and(|link| link.kind == model::LinkKind::SoundOf)
                })
            })
            .map(|other| other.to_string())
            .collect()
    }

    /// Takes a video clip's sound off onto a lane of its own, and selects
    /// what came off: the lane it lands on may be a new one, out of view,
    /// and a detach that changed nothing anyone could see read as one that
    /// did nothing. One that cannot happen says why instead of nothing.
    /// https://github.com/jub0t/Concat/issues/310
    fn detach_audio(&mut self, id: &str) {
        let (Some(item_id), Some(clip)) = (doc_view::parse::<ItemId>(id), self.clip(id)) else {
            return;
        };
        let has_audio = doc_view::has_sound(self.doc(), clip);
        let detached = !self.detached_from(item_id).is_empty();
        let plan = detach_plan(self.kind(clip), clip.sound.muted, has_audio, detached);
        let detach = Command::DetachAudio { item: item_id };
        let command = match plan {
            DetachPlan::NoSound => {
                self.notify(&t("studio.detachNoSound"), false);
                return;
            }
            DetachPlan::Already => {
                self.notify(&t("studio.detachAlready"), false);
                return;
            }
            DetachPlan::Detach => detach,
            // Its sound was taken off once and that clip deleted, which
            // left the picture silent with nothing to reattach. Unmuted
            // and taken off again, as one step: the sound comes back as a
            // clip, which is what was asked for.
            DetachPlan::Again => Command::Batch {
                commands: vec![
                    Command::UpdateClip {
                        item: item_id,
                        patch: ItemPatch {
                            muted: Some(false),
                            ..Default::default()
                        },
                    },
                    detach,
                ],
            },
        };
        self.flush_commit();
        let command = match tracks::detach_to_audio(&self.document, item_id, command, |l| {
            self.lane_locked(l)
        }) {
            Ok(cmd) => cmd,
            Err(msg) => {
                self.notify(msg, true);
                return;
            }
        };
        let token = self.toast.token;
        self.apply(command);
        let sounds = self.detached_from(item_id);
        if sounds.is_empty() {
            // A failure has said so already.
            if self.toast.token == token {
                self.notify(&t("studio.detachNoSound"), false);
            }
            return;
        }
        self.transition_selected = None;
        self.selection = sounds;
    }

    /// One of the clip menu's verbs on clip `id`. The menu's rows and the
    /// keyboard's chords both land here, so a shortcut and the row that
    /// advertises it cannot disagree.
    /// Disables or re-enables the selected clips as one edit: when every
    /// one of them is already disabled they all come back, otherwise they
    /// all go quiet. The clips stay on their lanes where they were.
    pub fn toggle_disabled_selected(&mut self) {
        let items: Vec<ItemId> = self.selected_ids();
        self.toggle_disabled(&items);
    }

    /// [`Self::toggle_disabled_selected`] for a stated set of clips.
    fn toggle_disabled(&mut self, items: &[ItemId]) {
        if items.is_empty() {
            return;
        }
        let turn_off = !items
            .iter()
            .all(|id| self.doc().items.get(*id).is_some_and(|item| item.disabled));
        let commands: Vec<Command> = items
            .iter()
            .map(|item| Command::UpdateClip {
                item: *item,
                patch: ItemPatch {
                    disabled: Some(turn_off),
                    ..Default::default()
                },
            })
            .collect();
        self.apply(if commands.len() == 1 {
            commands.into_iter().next().unwrap()
        } else {
            Command::Batch { commands }
        });
    }

    pub fn clip_action(&mut self, id: &str, action: &str) {
        log::debug!("clip menu: {action} on {id}");
        // The edits this makes say they came from the clip's menu, unless a
        // shortcut brought them here.
        let _asked = Asked::by("clip menu");
        let (Some(item_id), Some(clip)) = (doc_view::parse::<ItemId>(id), self.clip(id).cloned())
        else {
            return;
        };
        match action {
            "copy" => self.copy_clips(Some(id)),
            "replace-media" => self.replace_media_dialog(item_id),
            "copy-settings" => self.copy_settings(id),
            "paste-settings" => self.paste_settings(Some(id)),
            "swap-clips" if self.selection.iter().any(|s| s == id) => self.swap_selected_clips(),
            "duplicate" => self.duplicate_selected(),
            // Pasted after the clip that was right-clicked, on its lane.
            "paste" => self.paste_clips(Some(id)),
            "split" => {
                let at = self.playhead;
                self.flush_commit();
                self.selection = vec![id.to_owned()];
                self.split_at(at, true);
            }
            "freeze" => self.freeze_at_playhead(),
            // The clip right-clicked, or the selection when it is one of
            // it, as Delete takes it.
            "delete-left" | "delete-right" => {
                let ids =
                    if self.selection.len() > 1 && self.selection.iter().any(|held| held == id) {
                        self.selection.clone()
                    } else {
                        vec![id.to_owned()]
                    };
                let side = if action == "delete-left" {
                    PlayheadSide::Left
                } else {
                    PlayheadSide::Right
                };
                self.delete_clips_to_playhead(&ids, side);
            }
            "merge" => self.merge(),
            // On the clip that was right-clicked, which becomes the
            // selection, as Enhance's row makes it.
            "fit" | "fill" => {
                self.flush_commit();
                self.selection = vec![id.to_owned()];
                self.transition_selected = None;
                self.frame_selected(action == "fill");
            }
            // The menu opens the clip's Enhance in the inspector, where its
            // switch starts it and later turns it off and on again.
            "enhance" => {
                self.flush_commit();
                self.selection = vec![id.to_owned()];
                self.transition_selected = None;
                self.inspector_jump = (self.inspector_jump.0 + 1, "Video", "Enhance");
            }
            "export-audio" => self.export_clip_audio(id),
            // One of the two ways, or back to the recording when that way
            // is the one already on; on the selection when the clip is in
            // it, else on the clip alone.
            "voice-keep" | "voice-remove" => {
                self.flush_commit();
                if !self.selection.iter().any(|held| held == id) {
                    self.selection = vec![id.to_owned()];
                    self.transition_selected = None;
                }
                // The kind the clip had; speech apart from noise else.
                let kind = clip
                    .sound
                    .voice
                    .as_ref()
                    .map_or(model::VoiceKind::Speech, |mix| mix.kind.clone());
                let wanted = if action == "voice-keep" {
                    doc_view::keep_voice(kind)
                } else {
                    doc_view::remove_voice(kind)
                };
                let on = clip.sound.voice.as_ref().is_some_and(|mix| {
                    (mix.voice == 0.0) == (wanted.voice == 0.0)
                        && (mix.background == 0.0) == (wanted.background == 0.0)
                });
                self.set_voice((!on).then_some(wanted));
            }
            "detach" => self.detach_audio(id),
            "reattach" => {
                self.apply(Command::ReattachAudio { item: item_id });
            }
            "mute" => {
                let volume = if clip.sound.volume.value <= 0.0 {
                    1.0
                } else {
                    0.0
                };
                self.apply(Command::UpdateClip {
                    item: item_id,
                    patch: ItemPatch {
                        volume: Some(volume),
                        ..Default::default()
                    },
                });
            }
            "lock" => self.toggle_lock(&clip.lane.to_string()),
            "toggle-disabled" => {
                if self.selection.iter().any(|s| s == id) {
                    self.toggle_disabled_selected();
                } else {
                    self.toggle_disabled(&[item_id]);
                }
            }
            "group" => {
                let mut items = self.selected_ids();
                if !items.contains(&item_id) {
                    items.push(item_id);
                }
                if items.len() < 2 {
                    self.notify("请先选择至少两个素材再组合", false);
                } else if items.iter().any(|id| {
                    doc_view::item(self.doc(), *id).is_some_and(|c| self.lane_locked(c.lane))
                }) {
                    self.notify("锁定轨道上的素材不能组合", true);
                } else {
                    self.apply(Command::GroupClips { items });
                }
            }
            "ungroup" => {
                let mut items = self.selected_ids();
                if !items.contains(&item_id) {
                    items.push(item_id);
                }
                if items.iter().any(|id| {
                    doc_view::item(self.doc(), *id).is_some_and(|c| self.lane_locked(c.lane))
                }) {
                    self.notify("锁定轨道上的素材不能解组", true);
                } else {
                    self.apply(Command::UngroupClips { items });
                }
            }
            "make-compound" => {
                let mut items = self.selected_ids();
                if !items.contains(&item_id) {
                    items.push(item_id);
                }
                let doc = self.doc();
                if items
                    .iter()
                    .any(|id| doc_view::item(doc, *id).is_some_and(|c| self.lane_locked(c.lane)))
                {
                    self.notify("锁定轨道上的素材不能新建复合片段", true);
                    return;
                }
                let mut span_start: Option<Tick> = None;
                let mut span_end: Option<Tick> = None;
                for id in &items {
                    if let Some(c) = doc_view::item(doc, *id) {
                        span_start = Some(span_start.map_or(c.start, |at| at.min(c.start)));
                        let end = c.start + c.len;
                        span_end = Some(span_end.map_or(end, |at| at.max(end)));
                    }
                }
                let (Some(at), Some(end)) = (span_start, span_end) else {
                    return;
                };
                let Some(len) = (end - at).to_len() else {
                    return;
                };
                let preferred = items
                    .iter()
                    .find_map(|id| doc_view::item(doc, *id).map(|c| c.lane));
                let layout = self.layout();
                let target = layout
                    .iter()
                    .filter(|r| {
                        r.accepts(tracks::Role::Video)
                            && !self.lane_locked(r.id)
                            && doc_view::is_free(doc, r.id, at, len, &items)
                    })
                    .min_by_key(|r| {
                        if Some(r.id) == preferred {
                            0
                        } else if r.main {
                            1
                        } else {
                            2
                        }
                    })
                    .map(|r| r.id);
                let command = if let Some(lane) = target {
                    Command::MakeCompound {
                        items,
                        name: None,
                        lane: Some(lane),
                    }
                } else {
                    let add = Command::AddTrack { bottom: false };
                    let Some(lane) = concat_doc::commands::made(&self.document, &add)
                        .ok()
                        .and_then(|(_, out)| out.created)
                        .and_then(|id| id.typed::<LaneId>())
                    else {
                        self.notify("无法创建复合片段轨道", true);
                        return;
                    };
                    Command::Batch {
                        commands: vec![
                            add,
                            Command::MakeCompound {
                                items,
                                name: None,
                                lane: Some(lane),
                            },
                        ],
                    }
                };
                self.apply(command);
            }
            "open-compound" => {
                if let Content::Nest(nest) = &clip.content {
                    self.flush_commit();
                    self.apply(Command::SelectTimeline {
                        sequence: nest.sequence,
                    });
                }
            }
            // A clip that is part of the selection takes the selection with
            // it: Delete on one of five selected clips means the five.
            "duck-audio" => self.duck_audio(Some(item_id)),
            "auto-reframe-vertical" => {
                self.auto_reframe(super::auto_edit::ReframeAspect::Vertical, Some(item_id))
            }
            "auto-reframe-square" => {
                self.auto_reframe(super::auto_edit::ReframeAspect::Square, Some(item_id))
            }
            "polish-captions" => self.polish_captions(Some(item_id)),
            "matte-use-selected" => self.set_matte_from_selection(item_id, model::MatteMode::Luma),
            "matte-use-inverted" => {
                self.set_matte_from_selection(item_id, model::MatteMode::LumaInverted)
            }
            "matte-clear" => self.clear_matte(item_id),
            "trim-roll" => self.trim_step("roll-forward", Some(item_id)),
            "trim-slip" => self.trim_step("slip-forward", Some(item_id)),
            "trim-slide" => self.trim_step("slide-forward", Some(item_id)),
            "trim-stretch" => self.trim_step("stretch-longer", Some(item_id)),
            "delete" | "ripple-delete" => {
                let whole =
                    self.selection.len() > 1 && self.selection.iter().any(|held| held == id);
                let ripple = action == "ripple-delete" || self.prefs.magnetic();
                if whole {
                    self.remove_selected(ripple);
                } else {
                    self.apply(Command::RemoveClips {
                        items: vec![item_id],
                        ripple,
                    });
                }
                self.menu_target = None;
            }
            _ => {}
        }
    }

    /// Every clip on an unlocked lane — or every visible media card when
    /// the bin had the last press (#696).
    pub fn select_all(&mut self) {
        self.flush_commit();
        if self.media_focused {
            self.handle(crate::panes::Msg::Media(
                crate::panes::media_bin::MediaMsg::SelectAll,
            ));
            return;
        }
        self.selection = self
            .clips()
            .into_iter()
            .filter(|(_, clip)| !self.lane_locked(clip.lane))
            .map(|(id, _)| id)
            .collect();
    }

    /// Every caption on the caption lane the selection is already on, or
    /// every caption in the cut when no caption is selected. One press, then
    /// the look and transform knobs act on the whole batch together.
    pub fn select_all_captions(&mut self) {
        self.flush_commit();
        self.end_audition();
        let focused_lane = self
            .selection
            .iter()
            .filter_map(|id| self.clip(id))
            .find_map(|clip| {
                (self.kind(clip) == Kind::Text
                    && doc_view::lane(self.doc(), clip.lane)
                        .is_some_and(|lane| lane.captions.is_some()))
                .then_some(clip.lane)
            });
        let ids: Vec<String> = self
            .clips()
            .into_iter()
            .filter(|(_, clip)| {
                self.kind(clip) == Kind::Text
                    && !self.lane_locked(clip.lane)
                    && focused_lane.is_none_or(|lane| clip.lane == lane)
                    && doc_view::lane(self.doc(), clip.lane)
                        .is_some_and(|lane| lane.captions.is_some())
            })
            .map(|(id, _)| id)
            .collect();
        if !ids.is_empty() {
            self.selection = ids;
            self.single_caption = None;
            self.transition_selected = None;
        }
    }

    /// Tab `from` dropped at `slot`, a position counted over the strip as
    /// it stands; the command counts with the tab already removed.
    pub fn move_timeline(&mut self, from: i32, slot: i32) {
        let Some(from) = usize::try_from(from).ok() else {
            return;
        };
        let Some(sequence) = self.doc().view.tabs.get(from).copied() else {
            return;
        };
        let slot = slot.max(0) as usize;
        let index = if from < slot { slot - 1 } else { slot };
        if index == from {
            return;
        }
        self.apply(Command::MoveTimeline { sequence, index });
    }
}
