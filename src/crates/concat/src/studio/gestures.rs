// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors
//! Gestures in flight: drags, trims and moves, previewed on the echo.
//!
//! A drag on the lanes is previewed by making the edit it would end in on
//! the document as it stands, without recording it: the echo is what the
//! release would leave, by the same rules, so where a clip is drawn is
//! where it lands.

use super::*;

/// How far a pressed clip must travel before it moves or trims.
const DRAG_DEAD_ZONE: f32 = 4.0;

fn in_dead_zone(seconds: f32, pixels: f32, seconds_per_pixel: f32) -> bool {
    seconds.abs() / seconds_per_pixel.max(f32::EPSILON) < DRAG_DEAD_ZONE
        && pixels.abs() < DRAG_DEAD_ZONE
}

/// Every start moved by one shift, held so the earliest is not before
/// zero: the group keeps its shape against the start of the timeline.
fn shifted_starts(starts: &[Tick], shift: TickDur) -> Vec<Tick> {
    let earliest = starts.iter().copied().min().unwrap_or(Tick::ZERO);
    let shift = shift.max(Tick::ZERO - earliest);
    starts.iter().map(|start| *start + shift).collect()
}

/// One command as itself, several as one batch: one undo step either way.
fn one_or_batch(mut commands: Vec<Command>) -> Command {
    if commands.len() == 1 {
        commands.remove(0)
    } else {
        Command::Batch { commands }
    }
}

/// How far, on screen, a clip dragged into a neighbour still rests against
/// it on the lane under the pointer before it is lifted to the lane above.
const REST_PIXELS: f32 = 24.0;

/// How near a lifted clip must come back before it rests on the lane again:
/// less than `REST_PIXELS`, so the edge between the two cannot flicker.
const SETTLE_PIXELS: f32 = 12.0;

/// Where a dragged clip whose span on its lane is taken rests instead: at
/// `free`, the nearest start there that fits, when that is within reach of
/// where the pointer `wanted` it, measured on screen. `None` when it is too
/// far, and the clip is lifted to the lane above by the document's rule.
/// A clip pushed a hair into its neighbour stays on its lane (#943, #961).
fn resting_start(wanted: Tick, free: Tick, seconds_per_pixel: f32, lifted: bool) -> Option<Tick> {
    let away = doc_view::dur_secs(free - wanted).abs() as f32 / seconds_per_pixel.max(f32::EPSILON);
    let reach = if lifted { SETTLE_PIXELS } else { REST_PIXELS };
    (away <= reach).then_some(free)
}

/// A pace as the drag readout writes it: "1x", "1.5x", "0.25x".
fn rate_label(speed: f64) -> String {
    let text = format!("{:.2}", speed.abs());
    format!("{}x", text.trim_end_matches('0').trim_end_matches('.'))
}

/// How far a leading-edge rate stretch moves the head: positive drags it
/// right (shorter and faster), negative left (longer and slower), keeping
/// the tail at `start + len`. Stops at the previous clip's end, the
/// shortest allowed length and the engine's pace range.
fn head_stretch_shift(
    speed: f64,
    start: f64,
    len: f64,
    at: f64,
    previous_end: f64,
    floor: f64,
) -> f64 {
    let mut new_start = at.max(previous_end);
    let max_start = start + len - floor;
    if new_start > max_start {
        new_start = max_start.max(previous_end);
    }
    let mut new_len = (len - (new_start - start)).max(floor);
    // Keep the pace inside the engine's range, as RateStretch does.
    let ratio = speed * len / new_len.max(1e-6);
    if ratio > crate::speed_ramp::MAX_SPEED {
        new_len = speed * len / crate::speed_ramp::MAX_SPEED;
    } else if ratio < crate::speed_ramp::MIN_SPEED {
        new_len = speed * len / crate::speed_ramp::MIN_SPEED;
    }
    let low = previous_end - start;
    let high = (len - floor).max(low);
    (len - new_len).clamp(low, high)
}

impl Studio {
    /// Picks the whole group too when a right-click lands on a grouped clip, so
    /// group actions see every member.
    pub fn select_group_at(&mut self, id: &str) {
        let Some(clip) = self.clip(id).cloned() else {
            return;
        };
        if self.selection.iter().any(|held| held == id) {
            return;
        }
        if let Some(group) = clip.group.clone() {
            let mut members: Vec<String> = self
                .clips()
                .into_iter()
                .filter(|(_, item)| item.group.as_deref() == Some(group.as_str()))
                .map(|(id, _)| id)
                .collect();
            if !members.iter().any(|held| held == id) {
                members.push(id.to_owned());
            }
            self.selection = members;
        } else {
            self.selection = vec![id.to_owned()];
        }
    }

    // ── gestures ──

    /// A press resolves the selection before anything moves, so a drag that
    /// starts on an already-selected clip carries the whole set.
    pub fn clip_pressed(
        &mut self,
        id: &str,
        additive: bool,
        edge: i32,
        pointer: f32,
        stretch: bool,
    ) {
        let Some(clip) = self.clip(id).cloned() else {
            return;
        };
        if self.lane_locked(clip.lane) {
            return;
        }
        // Whatever the inspector still holds for the clip selected until
        // now lands before the selection moves: a commit flushed after the
        // change would look for it on the newly selected clip and lose it.
        self.flush_commit();
        self.end_audition();
        self.media_focused = false;
        // A press on a transition's seam or handles selects the transition,
        // not the clip it rides into; a drag there still sets its length.
        if edge == 2
            && let Some(transition) = clip.cut_in.as_ref()
        {
            self.selection.clear();
            self.transition_selected = Some(id.to_owned());
            self.begin_echo();
            self.gesture = Gesture::TransitionResize {
                clip: id.to_owned(),
                original_duration: doc_view::len_secs(transition.len) as f32,
            };
            return;
        }
        self.transition_selected = None;
        let already = self.selection.iter().any(|held| held == id);
        // A grouped clip picks its whole group on the timeline showing.
        let members = match &clip.group {
            Some(group) => {
                let group = group.clone();
                let mut found: Vec<String> = self
                    .clips()
                    .into_iter()
                    .filter(|(_, item)| item.group.as_deref() == Some(group.as_str()))
                    .map(|(id, _)| id)
                    .collect();
                if !found.iter().any(|held| held == id) {
                    found.push(id.to_owned());
                }
                found
            }
            None => vec![id.to_owned()],
        };
        self.selection = if additive {
            let all = members
                .iter()
                .all(|member| self.selection.iter().any(|held| held == member));
            if all {
                self.selection
                    .iter()
                    .filter(|held| !members.iter().any(|member| member == *held))
                    .cloned()
                    .collect()
            } else {
                let mut next = self.selection.clone();
                for member in members {
                    if !next.iter().any(|held| held == &member) {
                        next.push(member);
                    }
                }
                next
            }
        } else if already {
            self.selection.clone()
        } else {
            members
        };

        self.begin_echo();
        // An edge trims. Pressed on a clip in a selection of several, it
        // trims them all at that end, as far as the pressed one goes: it
        // used to move the selection instead (#965).
        if edge >= 0 {
            // Alt (Option) + drag on an edge rate-stretches the clip: its
            // length and constant pace change together, keeping the same
            // source window, so the clip can be fitted to a slot by hand.
            // Only a linear clip can be re-paced; a curve is the Speed
            // panel's to change.
            if stretch {
                let edge = if edge == 0 { Edge::Start } else { Edge::End };
                if doc_view::constant_speed(&clip).is_none() {
                    self.notify(
                        "该片段不支持拖拽变速：仅线性变速的视频/音频片段可拉伸",
                        true,
                    );
                    return;
                }
                self.gesture = Gesture::Trim {
                    clip: id.to_owned(),
                    edge,
                    start: doc_view::start_s(&clip) as f32,
                    duration: doc_view::len_s(&clip) as f32,
                    started: false,
                    with: Vec::new(),
                    stretch: true,
                    stretch_plan: None,
                };
                return;
            }
            let with = if self.selection.iter().any(|held| held == id) {
                self.selection
                    .iter()
                    .filter(|held| held.as_str() != id)
                    .filter(|held| {
                        self.clip(held)
                            .is_some_and(|other| !self.lane_locked(other.lane))
                    })
                    .cloned()
                    .collect()
            } else {
                Vec::new()
            };
            self.gesture = Gesture::Trim {
                clip: id.to_owned(),
                edge: if edge == 0 { Edge::Start } else { Edge::End },
                start: doc_view::start_s(&clip) as f32,
                duration: doc_view::len_s(&clip) as f32,
                started: false,
                with,
                stretch: false,
                stretch_plan: None,
            };
            return;
        }
        // What moves is what is selected, and nothing else. A detached
        // sound is a clip of its own: it goes where it is dragged, and its
        // picture stays, as any two clips do. It used to travel with its
        // picture, which made Detach a split in name only (#265); the link
        // between them is kept for Reattach, not for the drag.
        let moving = if self.selection.iter().any(|held| held == id) {
            self.selection.clone()
        } else {
            vec![id.to_owned()]
        };
        let origins = moving
            .iter()
            .filter_map(|clip_id| {
                let clip = self.clip(clip_id)?;
                Some(MoveOrigin {
                    clip: clip_id.clone(),
                    row: self.row_of_lane(clip.lane),
                })
            })
            .collect();
        self.gesture = Gesture::Move {
            primary: id.to_owned(),
            origins,
            lanes: self.lane_heights(),
            started: false,
            lifted: false,
            pointer,
            story: None,
        };
    }

    /// The echo as the document would be after `command`, by the
    /// document's own rules; the document as it is when they refuse it.
    fn preview_edit(&mut self, command: &Command) {
        let shown = doc_view::preview(&self.document, command)
            .unwrap_or_else(|| Doc::clone(&self.document));
        self.echo = Some(shown);
    }

    /// The rate-stretch edit for one clip edge dragged to `at` seconds on
    /// the timeline.
    ///
    /// The tail stretches in place through `Command::RateStretch`, as the
    /// stretch keys do. The head keeps the tail anchored: the same stretch
    /// is followed in one batch by moving the head and pulling back what
    /// the stretch pushed along, so the pointer drags the edge it holds.
    fn rate_stretch_plan(&self, id: ItemId, edge: Edge, at: f64) -> Option<Command> {
        let item = doc_view::item(self.doc(), id)?.clone();
        let speed = doc_view::constant_speed(&item)?.display().abs();
        let start = doc_view::start_s(&item);
        let len = doc_view::len_s(&item);
        let floor = doc_view::len_secs(concat_doc::commands::MIN_LEN.min(item.len)).max(1e-4);
        if edge == Edge::End {
            return Some(Command::RateStretch {
                item: id,
                delta: doc_view::dur(at - (start + len)),
                ripple: self.prefs.magnetic,
            });
        }

        // Leading edge: the head follows the pointer, the tail stays put.
        // It cannot pass the clip before it or the start of the timeline.
        let previous_end = doc_view::on_lane(self.doc(), item.lane)
            .filter(|(other, clip)| *other != id && clip.start + clip.len <= item.start)
            .map(|(_, clip)| doc_view::end_s(clip))
            .fold(0.0_f64, f64::max);
        let shift = head_stretch_shift(speed, start, len, at, previous_end, floor);
        let delta = doc_view::dur(-shift);
        if delta == TickDur::ZERO {
            return None;
        }
        let old_end = item.start + item.len;
        let shift_dur = doc_view::dur(shift);
        // What the stretch pushes right when it grows into a neighbour; the
        // move puts those clips back where they stood, so only the head
        // travels.
        let following: Vec<_> = doc_view::on_lane(self.doc(), item.lane)
            .filter(|(other, clip)| *other != id && clip.start >= old_end)
            .map(|(other, clip)| (other, clip.start))
            .collect();
        let blocked =
            delta > TickDur::ZERO && following.iter().any(|(_, start)| *start < old_end + delta);
        let mut moves = vec![ClipMove {
            item: id,
            start: item.start + shift_dur,
            lane: None,
        }];
        if blocked {
            for (other, other_start) in following {
                moves.push(ClipMove {
                    item: other,
                    start: other_start + shift_dur,
                    lane: None,
                });
            }
        }
        Some(Command::Batch {
            commands: vec![
                Command::RateStretch {
                    item: id,
                    delta,
                    ripple: false,
                },
                Command::MoveClips { moves },
            ],
        })
    }

    /// The pointer moved: the echo follows it.
    pub fn clip_dragged(&mut self, seconds: f32, pixels: f32) {
        let mut gesture = std::mem::replace(&mut self.gesture, Gesture::None);
        if let Gesture::Move { started, .. } | Gesture::Trim { started, .. } = &mut gesture
            && !*started
        {
            if in_dead_zone(seconds, pixels, self.lanes.seconds_per_pixel) {
                self.gesture = gesture;
                return;
            }
            *started = true;
        }
        let mut now_lifted = None;
        let mut pending = None;
        match &gesture {
            Gesture::Move {
                primary,
                origins,
                lanes,
                lifted,
                pointer,
                ..
            } => {
                let Some(anchor) = origins.iter().find(|origin| &origin.clip == primary) else {
                    self.gesture = gesture;
                    return;
                };
                let threshold = 8.0 * f64::from(self.lanes.seconds_per_pixel);
                // Where each clip was at the press, exactly: the echo
                // already holds the last move.
                let before: Vec<(ItemId, Item)> = origins
                    .iter()
                    .filter_map(|origin| {
                        let id = doc_view::parse::<ItemId>(&origin.clip)?;
                        Some((id, doc_view::item(self.committed(), id)?.clone()))
                    })
                    .collect();
                let rows = nearest_row(lanes, row_top(lanes, anchor.row) + pixels) - anchor.row;
                let layout = self.layout();
                let count = layout.len() as i32;
                // The lane each clip lands on: the pointer's rows away from
                // its own, or its own when that one is locked.
                let wanted: Vec<LaneId> = before
                    .iter()
                    .map(|(_, item)| {
                        let origin =
                            layout.iter().position(|r| r.id == item.lane).unwrap_or(0) as i32;
                        let row = (origin + rows).clamp(0, count - 1);
                        layout
                            .get(row as usize)
                            .map(|r| r.id)
                            .filter(|lane| !self.lane_locked(*lane))
                            .unwrap_or(item.lane)
                    })
                    .collect();
                // A mixed-kind group stays on its own kinds of lane when the
                // pointer moves up or down; horizontal moves still work.
                let committed = self.committed();
                let fits = before.iter().zip(&wanted).all(|((_, item), lane)| {
                    layout.iter().find(|r| r.id == *lane).is_some_and(|r| {
                        *lane == item.lane || r.accepts(tracks::Role::of(kind_of(committed, item)))
                    })
                });
                let lands_on: Vec<LaneId> = if fits || before.len() < 2 {
                    wanted
                } else {
                    before.iter().map(|(_, item)| item.lane).collect()
                };
                // Every moving clip's two edges, where the pointer would
                // put them, and the shift that lands the nearest on a target.
                let moving: Vec<&str> = origins.iter().map(|origin| origin.clip.as_str()).collect();
                let edges: Vec<(f64, LaneId)> = before
                    .iter()
                    .zip(&lands_on)
                    .flat_map(|((_, item), lane)| {
                        let start = doc_view::start_s(item) + f64::from(seconds);
                        [(start, *lane), (start + doc_view::len_s(item), *lane)]
                    })
                    .collect();
                let shift = f64::from(seconds) + self.snap_shift(&edges, threshold, &moving);
                let starts: Vec<Tick> = before.iter().map(|(_, item)| item.start).collect();
                let landed_at = shifted_starts(&starts, doc_view::dur(shift));
                let mut moves: Vec<ClipMove> = before
                    .iter()
                    .zip(landed_at)
                    .zip(lands_on)
                    .map(|(((id, _), start), lane)| ClipMove {
                        item: *id,
                        start,
                        lane: Some(lane),
                    })
                    .collect();
                let ids: Vec<ItemId> = before.iter().map(|(id, _)| *id).collect();
                let doc = self.committed();
                let invalid = before.iter().zip(&moves).any(|((_, c), m)| {
                    let Some(lane) = m.lane else {
                        return false;
                    };
                    let Some(dest) = layout.iter().find(|r| r.id == lane) else {
                        return true;
                    };
                    self.lane_locked(lane)
                        || (dest.id != c.lane && !dest.accepts(tracks::Role::of(kind_of(doc, c))))
                });
                if invalid {
                    self.echo = Some(Doc::clone(&self.document));
                    pending = Some(Err("目标轨道已锁定或类型不匹配"));
                } else if let (Some(main), Some((_, first)), Some(target)) = (
                    layout.iter().find(|r| r.main).map(|r| r.id),
                    before.first(),
                    moves.first().and_then(|m| m.lane),
                ) && before.iter().all(|(_, c)| c.lane == first.lane)
                    && (target == main || first.lane == main)
                {
                    let row = (anchor.row + rows).clamp(0, count - 1);
                    let plan = if self.row_track(row).is_some_and(|l| self.lane_locked(l)) {
                        Err("目标轨道已锁定")
                    } else {
                        placement::storyboard_kinds(
                            &self.document,
                            main,
                            target,
                            moves,
                            f64::from(*pointer + seconds),
                            self.prefs.magnetic,
                            |l| self.lane_locked(l),
                            &self.prefs.linkage_kinds,
                        )
                    };
                    match &plan {
                        Ok(cmd) => self.preview_edit(cmd),
                        Err(_) => self.echo = Some(Doc::clone(&self.document)),
                    }
                    pending = Some(plan.map(Box::new));
                } else {
                    // One clip pushed into a neighbour rests against it on the
                    // lane under the pointer, and is lifted to the lane above
                    // only once pushed well in. A group keeps its shape and
                    // goes by the document's rule alone.
                    if let ([only], [(_, item)]) = (moves.as_mut_slice(), before.as_slice())
                        && let Some(lane) = only.lane
                    {
                        let doc = self.committed();
                        if doc_view::is_free(doc, lane, only.start, item.len, &ids) {
                            now_lifted = Some(false);
                        } else {
                            let free =
                                doc_view::nearest_free_start(doc, lane, only.start, item.len, &ids);
                            match resting_start(
                                only.start,
                                free,
                                self.lanes.seconds_per_pixel,
                                *lifted,
                            ) {
                                Some(rest) => {
                                    only.start = rest;
                                    now_lifted = Some(false);
                                }
                                None => now_lifted = Some(true),
                            }
                        }
                    }
                    let command =
                        doc_view::sweep_strays(&self.document, Command::MoveClips { moves }, &ids);
                    // The echo shows where the clips will land by the
                    // document's own rule, or back where they started when it
                    // would refuse the move.
                    self.preview_edit(&command);
                    if !tracks::safe_preview(&layout, self.committed(), self.doc(), &ids, |l| {
                        self.lane_locked(l)
                    }) {
                        self.echo = Some(Doc::clone(&self.document));
                        pending = Some(Err("移动会挤入锁定轨道或其他类型的轨道"));
                    }
                }
            }
            Gesture::Trim {
                clip,
                edge,
                start,
                duration,
                with,
                stretch,
                ..
            } => {
                let (id, edge) = (clip.clone(), *edge);
                let (start, duration) = (*start, *duration);
                let threshold = 8.0 * self.lanes.seconds_per_pixel;
                let Some(item) = doc_view::parse::<ItemId>(&id) else {
                    self.gesture = gesture;
                    return;
                };
                if *stretch {
                    // Snap against the original cuts, never a neighbour pushed
                    // by the preceding pointer event.
                    self.echo = None;
                    let at = if edge == Edge::Start {
                        self.snapped(start + seconds, threshold, &id)
                    } else {
                        self.snapped(start + duration + seconds, threshold, &id)
                    };
                    let planned = self.rate_stretch_plan(item, edge, f64::from(at));
                    if let Some(command) = &planned {
                        self.preview_edit(command);
                        if let Some(after) =
                            self.echo.as_ref().and_then(|doc| doc_view::item(doc, item))
                        {
                            let shown = rate_label(doc_view::speed(after));
                            let len = doc_view::len_s(after);
                            self.rate_tip = format!("{shown} · {len:.2}s");
                        }
                    } else {
                        // Back where the drag started: the preview returns
                        // to the committed clip and no stretch will land.
                        self.echo = Some(Doc::clone(&self.document));
                        self.rate_tip.clear();
                    }
                    self.gesture = gesture;
                    if let Gesture::Trim { stretch_plan, .. } = &mut self.gesture {
                        *stretch_plan = planned.map(Box::new);
                    }
                    return;
                }
                // The trim the release will make, previewed by the same
                // rules: it stops at the neighbours, at the ends of the
                // footage and at the shortest clip, and a magnetic one
                // moves what follows instead.
                let (trim_edge, delta) = if edge == Edge::Start {
                    let at = self.snapped(start + seconds, threshold, &id);
                    (TrimEdge::Head, at - start)
                } else {
                    let at = self.snapped(start + duration + seconds, threshold, &id);
                    (TrimEdge::Tail, at - (start + duration))
                };
                let items: Vec<ItemId> = std::iter::once(item)
                    .chain(
                        with.iter()
                            .filter_map(|other| doc_view::parse::<ItemId>(other)),
                    )
                    .collect();
                let trims = items
                    .iter()
                    .map(|item| Command::TrimClip {
                        item: *item,
                        edge: trim_edge,
                        delta: doc_view::dur(f64::from(delta)),
                        // Magnetic: the lane closes behind the edge.
                        ripple: self.prefs.magnetic,
                    })
                    .collect();
                let command = doc_view::sweep_strays(&self.document, one_or_batch(trims), &items);
                self.preview_edit(&command);
                // Trim follow: the playhead on the new first frame, or on
                // the new last frame - one frame inside the edge, since at
                // the edge itself the clip has already ended and the
                // monitor would show what comes after it.
                if self.prefs.trim_follow
                    && let Some(trimmed) = self.clip(&id)
                {
                    let (first, end) = (doc_view::start_s(trimmed), doc_view::end_s(trimmed));
                    if edge == Edge::Start {
                        self.seek(first as f32);
                    } else {
                        let frame = 1.0 / f64::from(self.frame_rate().max(1.0));
                        self.seek((end - frame).max(first) as f32);
                    }
                }
            }
            Gesture::TransitionResize {
                clip,
                original_duration,
            } => {
                let id = clip.clone();
                let original_duration = *original_duration;
                if let Some(clip_ref) = self.clip(&id).cloned() {
                    let wanted = f64::from((original_duration + seconds).max(0.0));
                    if let Some(duration) = self.transition_duration(&clip_ref, wanted) {
                        self.echo_edit(&id, |echo_clip| {
                            if let Some(cut) = echo_clip.cut_in.as_mut() {
                                cut.len = doc_view::len(duration);
                            }
                        });
                    }
                }
            }
            // A stage gesture is the monitor's; the lanes have nothing to
            // add to it.
            Gesture::None
            | Gesture::StageMove { .. }
            | Gesture::StageScale { .. }
            | Gesture::StageRotate { .. }
            | Gesture::StageStretch { .. }
            | Gesture::StageCrop { .. }
            | Gesture::TextWidth { .. }
            | Gesture::TextHeight { .. }
            | Gesture::StageMask { .. }
            | Gesture::Paint { .. } => {}
        }
        if let Gesture::Move { story, .. } = &mut gesture {
            *story = pending;
        }
        if let (Some(now), Gesture::Move { lifted, .. }) = (now_lifted, &mut gesture) {
            *lifted = now;
        }
        self.gesture = gesture;
    }

    /// The pointer let go: the whole gesture becomes one command.
    pub fn clip_released(&mut self, cancelled: bool) {
        let gesture = std::mem::replace(&mut self.gesture, Gesture::None);
        self.rate_tip.clear();
        let Some(echo) = self.echo.take() else {
            return;
        };
        if cancelled
            && matches!(
                gesture,
                Gesture::Move { .. } | Gesture::Trim { .. } | Gesture::TransitionResize { .. }
            )
        {
            return;
        }
        match gesture {
            Gesture::Move {
                story: Some(plan), ..
            } => match plan {
                Ok(cmd) => {
                    self.apply(*cmd);
                }
                Err("") => {}
                Err(msg) => self.notify(msg, true),
            },
            Gesture::Move { origins, .. } => {
                let moves: Vec<ClipMove> = origins
                    .iter()
                    .filter_map(|origin| {
                        let id = doc_view::parse::<ItemId>(&origin.clip)?;
                        let after = doc_view::item(&echo, id)?;
                        Some(ClipMove {
                            item: id,
                            start: after.start,
                            lane: Some(after.lane),
                        })
                    })
                    .collect();
                // A press and a release with no drag between them is a
                // click: nothing moved, and a MoveClips of the clips onto
                // their own places is still an undo step and still a pass
                // through the rules, which can put a clip elsewhere.
                // https://github.com/jub0t/Concat/issues/247
                if moved_any(&moves, |id| doc_view::item(self.committed(), id)) {
                    let ids: Vec<ItemId> = moves.iter().map(|wanted| wanted.item).collect();
                    let command =
                        doc_view::sweep_strays(&self.document, Command::MoveClips { moves }, &ids);
                    self.apply(command);
                }
            }
            Gesture::Trim {
                clip,
                edge,
                with,
                stretch,
                stretch_plan,
                ..
            } => {
                if stretch {
                    // The stretch was previewed on the echo move by move;
                    // release lands exactly the last plan as one command.
                    if !cancelled && let Some(command) = stretch_plan {
                        self.apply(*command);
                    }
                    return;
                }
                // Each clip's own trim, read off the echo: the pressed one
                // and the rest of the selection went as far as each could.
                let trims: Vec<(ItemId, TickDur)> = std::iter::once(&clip)
                    .chain(with.iter())
                    .filter_map(|id| {
                        let id = doc_view::parse::<ItemId>(id)?;
                        let after = doc_view::item(&echo, id)?;
                        let before = doc_view::item(self.committed(), id)?;
                        // The window moves with a head trim whatever closes
                        // up behind it; a tail trim is the length alone.
                        let delta = match edge {
                            Edge::Start => after.offset - before.offset,
                            Edge::End => after.len.dur() - before.len.dur(),
                        };
                        (delta != TickDur::ZERO).then_some((id, delta))
                    })
                    .collect();
                if !trims.is_empty() {
                    let items: Vec<ItemId> = trims.iter().map(|(id, _)| *id).collect();
                    let commands = trims
                        .into_iter()
                        .map(|(item, delta)| Command::TrimClip {
                            item,
                            edge: match edge {
                                Edge::Start => TrimEdge::Head,
                                Edge::End => TrimEdge::Tail,
                            },
                            delta,
                            // Magnetic: the lane closes behind the edge.
                            // https://github.com/jub0t/Concat/issues/106
                            ripple: self.prefs.magnetic,
                        })
                        .collect();
                    let command =
                        doc_view::sweep_strays(&self.document, one_or_batch(commands), &items);
                    self.apply(command);
                    // Trim follow: a magnetic head trim slides the clip back
                    // into the gap, and the playhead goes with its first
                    // frame.
                    if self.prefs.trim_follow
                        && edge == Edge::Start
                        && let Some(start) = self.clip(&clip).map(doc_view::start_s)
                    {
                        self.seek(start as f32);
                    }
                }
            }
            Gesture::TransitionResize {
                clip,
                original_duration,
            } => {
                let Some(after) = doc_view::item_by(&echo, &clip) else {
                    return;
                };
                let new_duration = after
                    .cut_in
                    .as_ref()
                    .map_or(0.0, |cut| doc_view::len_secs(cut.len));
                if (new_duration - f64::from(original_duration)).abs() > 1e-4 {
                    self.set_clip_transition_duration(&clip, new_duration);
                }
            }
            Gesture::None => {}
            // Not a lane gesture: hand it back untouched, echo and all.
            other @ (Gesture::StageMove { .. }
            | Gesture::StageScale { .. }
            | Gesture::StageRotate { .. }
            | Gesture::StageStretch { .. }
            | Gesture::StageCrop { .. }
            | Gesture::TextWidth { .. }
            | Gesture::TextHeight { .. }
            | Gesture::StageMask { .. }
            | Gesture::Paint { .. }) => {
                self.echo = Some(echo);
                self.gesture = other;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{head_stretch_shift, in_dead_zone, rate_label, resting_start, shifted_starts};

    /// #943, #961: at 0.01 s a pixel, a clip pushed 10 px into its
    /// neighbour rests against it; 30 px in, it is lifted; once lifted it
    /// comes down only within 12 px, so 20 px keeps it up.
    #[test]
    fn a_clip_pushed_a_little_into_a_neighbour_rests_against_it() {
        let free = tick(5.0);
        assert_eq!(resting_start(tick(4.9), free, 0.01, false), Some(free));
        assert_eq!(resting_start(tick(4.7), free, 0.01, false), None);
        assert_eq!(resting_start(tick(4.8), free, 0.01, true), None);
        assert_eq!(resting_start(tick(4.9), free, 0.01, true), Some(free));
        // The same 10 px is a longer time zoomed out, and still rests.
        assert_eq!(resting_start(tick(4.0), free, 0.1, false), Some(free));
    }
    use crate::doc_view::{dur, tick};

    #[test]
    fn a_wobbling_click_is_not_a_drag() {
        let spp = 0.25;
        assert!(in_dead_zone(3.0 * spp, -3.0, spp));
        assert!(!in_dead_zone(4.0 * spp, 0.0, spp));
        assert!(!in_dead_zone(0.0, 4.0, spp));
    }

    /// Leading-edge rate stretch: the head follows the pointer, the tail
    /// stays, and the pace = speed * old length / new length. It stops at
    /// the previous clip, the shortest length and the 1/16x..16x range.
    #[test]
    fn a_leading_edge_stretch_keeps_the_tail_and_clamps() {
        // A 10 s clip at 1x from 5 to 15, floor 0.1 s.
        assert!((head_stretch_shift(1.0, 5.0, 10.0, 7.0, 0.0, 0.1) - 2.0).abs() < 1e-9);
        assert!((head_stretch_shift(1.0, 5.0, 10.0, 4.0, 0.0, 0.1) + 1.0).abs() < 1e-9);
        // A previous clip ending at 4.5 s blocks the head going past it.
        assert!((head_stretch_shift(1.0, 5.0, 10.0, 2.0, 4.5, 0.1) + 0.5).abs() < 1e-9);
        // Shortest allowed: 9.9 s right (a clip already at 1/16x can still
        // shrink to its floor without leaving the pace range).
        assert!((head_stretch_shift(0.0625, 5.0, 10.0, 50.0, 0.0, 0.1) - 9.9).abs() < 1e-9);
        // 16x: the new length cannot be under 10 / 16 s.
        let fast = head_stretch_shift(1.0, 5.0, 10.0, 50.0, 0.0, 0.05);
        assert!((fast - (10.0 - 10.0 / 16.0)).abs() < 1e-9);
        // 1/16x: the new length cannot be over 160 s.
        let slow = head_stretch_shift(1.0, 200.0, 10.0, 0.0, 0.0, 0.1);
        assert!((slow + 150.0).abs() < 1e-9);
        // Already at 2x: the same drag gives twice the pace.
        let shift = head_stretch_shift(2.0, 5.0, 10.0, 10.0, 0.0, 0.1);
        assert!(((2.0 * 10.0 / (10.0 - shift)) - 4.0).abs() < 1e-9);
    }

    #[test]
    fn a_rate_readout_drops_trailing_zeroes() {
        assert_eq!(rate_label(1.0), "1x");
        assert_eq!(rate_label(1.5), "1.5x");
        assert_eq!(rate_label(0.25), "0.25x");
        assert_eq!(rate_label(-2.0), "2x");
    }

    #[test]
    fn a_group_keeps_its_shape_against_the_start() {
        let starts = [tick(1.0), tick(3.0)];
        assert_eq!(
            shifted_starts(&starts, dur(2.0)),
            vec![tick(3.0), tick(5.0)]
        );
        assert_eq!(
            shifted_starts(&starts, dur(-4.0)),
            vec![tick(0.0), tick(2.0)]
        );
    }
}
