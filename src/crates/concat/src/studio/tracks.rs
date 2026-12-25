// SPDX-License-Identifier: AGPL-3.0-or-later
//! Panel order is independent of render order. Never reorder the document to group sound.
use super::*;
use crate::doc_view as v;
use concat_doc::commands::{STILL_LEN, TITLE_LEN, TRANSITION_LEN, made};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    Empty,
    Video,
    Audio,
    Text,
    Caption,
    Shape,
    Filter,
    Effect,
    Adjustment,
    Transition,
    Sound,
    Mixed,
}
use Role::*;

impl Role {
    pub(super) fn of(k: ClipKind) -> Self {
        match k {
            ClipKind::Audio => Audio,
            ClipKind::SoundLayer => Sound,
            ClipKind::Text => Text,
            ClipKind::Shape => Shape,
            ClipKind::Filter => Filter,
            ClipKind::Effect => Effect,
            ClipKind::Adjustment => Adjustment,
            ClipKind::Transition => Transition,
            ClipKind::Image | ClipKind::Video => Video,
        }
    }
    fn audio(self) -> bool {
        matches!(self, Audio | Sound)
    }
    fn text(self) -> bool {
        matches!(self, Text | Caption)
    }
    /// Whether a clip of `other` belongs on a lane of this role: text and
    /// captions share their lanes, as detaching sound keeps sound and
    /// audio together.
    fn same_family(self, other: Self) -> bool {
        self == other || (self.text() && other.text()) || (self.audio() && other.audio())
    }
    /// Whether this kind can share a lane with the other picture-layer
    /// kinds under Mix media: pictures, text, shapes and the three layer
    /// kinds. Audio and transitions keep lanes of their own.
    fn mixable(self) -> bool {
        matches!(
            self,
            Video | Text | Caption | Shape | Filter | Effect | Adjustment | Mixed
        )
    }
    fn label(self) -> &'static str {
        match self {
            Empty => "叠加轨",
            Video => "叠加视频",
            Audio => "音频轨",
            Text => "文字层",
            Caption => "字幕层",
            Shape => "图形层",
            Filter => "滤镜层",
            Effect => "特效层",
            Adjustment => "调节层",
            Transition => "转场层",
            Sound => "音频效果",
            Mixed => "混合轨",
        }
    }
}

pub(crate) struct Row {
    pub id: LaneId,
    pub role: Role,
    pub main: bool,
    /// Whether this layout was built with Mix media on.
    pub mix: bool,
}
impl Row {
    pub(super) fn accepts(&self, role: Role) -> bool {
        if self.main {
            if role == Video {
                return true;
            }
            // Mix media lets text and shapes join a main lane that already
            // holds pictures, as in Jianying; an empty main lane stays
            // picture-only so it always reads as the main track, and
            // filters, effects and adjustments stay off it.
            return self.mix
                && !matches!(self.role, Empty)
                && matches!(role, Text | Caption | Shape);
        }
        if !self.mix {
            return self.role == Empty || self.role.same_family(role);
        }
        if self.role == Empty {
            return true;
        }
        if self.role.audio() || role.audio() {
            return self.role.same_family(role);
        }
        if self.role == Transition || role == Transition {
            return self.role == Transition && role == Transition;
        }
        if self.role == Mixed {
            return role.mixable();
        }
        self.role.mixable() && role.mixable()
    }
    pub(super) fn label(&self, rows: &[Row]) -> String {
        if self.main {
            return if self.role == Mixed {
                "主轨 · 混合".into()
            } else {
                "主视频轨".into()
            };
        }
        let n = rows
            .iter()
            .rev()
            .take_while(|r| r.id != self.id)
            .filter(|r| !r.main && r.role == self.role)
            .count()
            + 1;
        format!("{} {}", self.role.label(), n)
    }
    pub(super) fn band(&self) -> i32 {
        if self.main {
            1
        } else if self.role.audio() {
            2
        } else if matches!(self.role, Caption | Text) {
            3
        } else if matches!(self.role, Video | Empty) {
            0
        } else {
            4
        }
    }
}

pub(crate) fn rows(d: &Doc) -> Vec<Row> {
    rows_with(d, false, false)
}

/// The panel's rows for the two editing modes: with `free_layers` the
/// semantic band sort is skipped so the panel reads in the document's own
/// stack order (top row drawn last); `mix_media` is carried on every row
/// so `accepts` lets different picture-layer kinds share a lane.
pub(crate) fn rows_with(d: &Doc, free_layers: bool, mix_media: bool) -> Vec<Row> {
    let mut rows: Vec<_> = v::lanes(d)
        .into_iter()
        // A multicam group's angle lanes stay out of the panel while the
        // group is folded; the 多机位 page unfolds them.
        .filter(|id| !crate::multicam::is_folded(id))
        .map(|id| {
            let mut role = if v::lane(d, id).is_some_and(|l| l.captions.is_some()) {
                Caption
            } else {
                Empty
            };
            for (_, c) in v::on_lane(d, id) {
                let next = Role::of(kind_of(d, c));
                if role == Empty {
                    role = next
                } else if role != next && role.same_family(next) {
                    // Text and captions share a lane, shown as captions
                    // once the lane has a caption look.
                    if next == Caption || (role == Caption && next == Text) {
                        role = Caption;
                    }
                } else if role != next {
                    role = Mixed;
                    break;
                }
            }
            Row {
                id,
                role,
                main: false,
                mix: mix_media,
            }
        })
        .collect();
    // New sequences begin at the middle key. The toolbar's bottom command
    // allocates below it. A populated legacy lane always wins over this hint.
    let bottom = |r: &Row| {
        r.role == Empty && v::lane(d, r.id).is_some_and(|l| l.order < model::OrderKey::middle())
    };
    let main = rows
        .iter()
        .position(|r| {
            (matches!(r.role, Video | Empty) && !bottom(r))
                || (r.role == Mixed
                    && v::on_lane(d, r.id).any(|(_, c)| {
                        matches!(v::kind(d, c), Kind::Video | Kind::Image | Kind::Other)
                    }))
        })
        .or_else(|| rows.iter().position(|r| r.role == Empty));
    if let Some(i) = main {
        rows[i].main = true;
        for r in &mut rows[..i] {
            if bottom(r) {
                r.role = Audio
            }
        }
        // Reserve a sound lane on the four-lane blank timeline without
        // taking the last available picture overlay.
        if rows.len() >= i + 3
            && rows[i + 1].role == Empty
            && !rows[i + 1..].iter().any(|r| r.role == Audio)
        {
            rows[i + 1].role = Audio
        }
    }
    rows.reverse();
    if !free_layers {
        // Fixed hierarchy: picture layers, main lane, then audio.
        rows.sort_by_key(|r| {
            if r.role.audio() {
                2
            } else if r.main {
                1
            } else {
                0
            }
        });
    }
    rows
}
pub(crate) fn main_lane(d: &Doc) -> Option<LaneId> {
    rows(d).into_iter().find(|r| r.main).map(|r| r.id)
}

fn pick(rows: &[Row], role: Role, ok: impl Fn(LaneId) -> bool) -> Option<LaneId> {
    // Auto-placement keeps overlays off the main picture lane even with
    // Mix media on: only pictures route themselves to main.
    let main_ok = role == Video;
    rows.iter()
        .rev()
        .filter(|r| r.accepts(role) && ok(r.id) && (main_ok || !r.main))
        .min_by_key(|r| {
            if r.main {
                0
            } else if r.role == Mixed || r.role.same_family(role) {
                1
            } else {
                2
            }
        })
        .map(|r| r.id)
}

// Plan the lane creation and first clip together, so a single undo removes both.
fn route(
    d: &Document<Doc>,
    cmd: Command,
    locked: impl Fn(LaneId) -> bool,
) -> Result<Command, &'static str> {
    route_with(d, cmd, locked, false)
}

fn route_with(
    d: &Document<Doc>,
    cmd: Command,
    locked: impl Fn(LaneId) -> bool,
    mix_media: bool,
) -> Result<Command, &'static str> {
    route_with_locked(d, cmd, &locked, mix_media)
}

fn route_with_locked(
    d: &Document<Doc>,
    mut cmd: Command,
    locked: &dyn Fn(LaneId) -> bool,
    mix_media: bool,
) -> Result<Command, &'static str> {
    if let Command::Batch { commands } = cmd {
        let mut staged = d.clone();
        let count = commands.len();
        let mut routed = Vec::with_capacity(count);
        let mut pending = Vec::new();
        for (index, command) in commands.into_iter().enumerate() {
            if !pending.is_empty()
                && !matches!(
                    &command,
                    Command::RemoveClips { .. } | Command::TrimClip { .. }
                )
            {
                return Err("批量编辑尚未完成前一项，无法继续放置素材");
            }
            let command = route_with_locked(&staged, command, locked, mix_media)?;
            pending.push(command.clone());
            routed.push(command);
            if index + 1 < count {
                if let Ok((after, _)) = made(
                    &staged,
                    &Command::Batch {
                        commands: pending.clone(),
                    },
                ) {
                    staged = after;
                    pending.clear();
                }
            }
        }
        return Ok(Command::Batch { commands: routed });
    }
    let media_role = |id| {
        if v::media(d, id).is_some_and(|m| m.kind == model::MediaKind::Audio) {
            Audio
        } else {
            Video
        }
    };
    let length = |id| v::media(d, id).and_then(|m| m.length).unwrap_or(STILL_LEN);
    let layout = rows_with(d, false, mix_media);
    // Keep every kind of material to lanes of its own kind: a lane's
    // role from its contents, or Empty for a fresh lane, decides.
    let check = |lane: LaneId, want: Role| -> Result<(), &'static str> {
        if let Some(row) = layout.iter().find(|r| r.id == lane)
            && !row.accepts(want)
        {
            return Err("不能把素材放到其他类型的轨道");
        }
        Ok(())
    };
    match &cmd {
        Command::AddClip { media, lane, .. } => check(*lane, media_role(*media))?,
        Command::AddSoundClips { lane, .. } => check(*lane, Audio)?,
        Command::AddClipsInSequence {
            media,
            lane: Some(lane),
            ..
        } => {
            for &id in media {
                check(*lane, media_role(id))?;
            }
        }
        Command::AddTextClip {
            lane: Some(lane), ..
        } => check(*lane, Text)?,
        Command::AddShapeClip {
            lane: Some(lane), ..
        } => check(*lane, Shape)?,
        Command::AddTransitionClip {
            lane: Some(lane), ..
        } => check(*lane, Transition)?,
        Command::AddLayerClip {
            lane: Some(lane),
            package,
            sound,
            ..
        } => check(
            *lane,
            if *sound {
                Sound
            } else {
                Role::of(layer_kind(Some(package)))
            },
        )?,
        Command::MoveClips { moves } => {
            for mv in moves {
                if let Some(lane) = mv.lane
                    && let Some(item) = v::item(d, mv.item)
                    && item.lane != lane
                {
                    check(lane, Role::of(kind_of(d, item)))?;
                }
            }
        }
        Command::MakeCompound {
            lane: Some(lane), ..
        } => check(*lane, Video)?,
        _ => {}
    }
    let (role, start, len) = match &cmd {
        Command::AddClipAtFirstFree { media, start } => {
            (media_role(*media), *start, length(*media))
        }
        Command::AddClipRangeAtFirstFree {
            media,
            start,
            source_in,
            source_out,
            lane: None,
        } => {
            let len = source_out
                .checked_since(*source_in)
                .and_then(concat_doc::TickDur::to_len)
                .ok_or("素材入出点无效")?;
            (media_role(*media), *start, len)
        }
        Command::AddClipsInSequence {
            media,
            lane: None,
            start,
            ..
        } if !media.is_empty() => {
            let role = media_role(media[0]);
            if media.iter().any(|&id| media_role(id) != role) {
                return Err("请将音频和视频分开添加");
            }
            let mut end = *start;
            for &id in media {
                end = end
                    .checked_add(length(id).dur())
                    .ok_or("素材时长超出范围")?;
            }
            (role, *start, (end - *start).to_len().ok_or("素材时长无效")?)
        }
        Command::AddTextClip {
            lane: None,
            start,
            len,
            ..
        } => (Text, *start, len.unwrap_or(TITLE_LEN)),
        Command::AddShapeClip {
            lane: None,
            start,
            len,
            ..
        } => (Shape, *start, len.unwrap_or(TITLE_LEN)),
        Command::AddTransitionClip {
            lane: None,
            start,
            len,
            ..
        } => (Transition, *start, len.unwrap_or(TRANSITION_LEN)),
        Command::AddLayerClip {
            lane: None,
            start,
            len,
            package,
            sound,
            ..
        } => (
            if *sound {
                Sound
            } else {
                Role::of(layer_kind(Some(package)))
            },
            *start,
            len.unwrap_or(TITLE_LEN),
        ),
        Command::PlaceCaptions {
            cues, lane: None, ..
        } => {
            // Captions join an existing visible text or caption lane when
            // every cue fits on it; otherwise the document reuses the top
            // empty lane or makes a caption lane there.
            let mut sorted: Vec<_> = cues
                .iter()
                .filter(|cue| !cue.words.trim().is_empty())
                .collect();
            sorted.sort_by_key(|cue| cue.start);
            let mut spans: Vec<(Tick, TickLen)> = Vec::new();
            for (n, cue) in sorted.iter().enumerate() {
                let at = cue.start.max(Tick::ZERO);
                let mut end = at + cue.len;
                if let Some(next) = sorted.get(n + 1)
                    && next.start > at
                {
                    end = end.min(next.start);
                }
                if let Some(len) = (end - at).to_len() {
                    spans.push((at, len));
                }
            }
            let chosen = layout
                .iter()
                .filter(|row| {
                    matches!(row.role, Caption | Text)
                        && !locked(row.id)
                        && v::lane(d, row.id).is_some_and(|l| l.visible)
                        && spans
                            .iter()
                            .all(|(at, len)| v::is_free(d, row.id, *at, *len, &[]))
                })
                .min_by_key(|row| if row.role == Caption { 0 } else { 1 })
                .map(|row| row.id);
            if let Some(lane) = chosen
                && let Command::PlaceCaptions { lane: target, .. } = &mut cmd
            {
                *target = Some(lane);
            }
            return Ok(cmd);
        }
        _ => return Ok(cmd),
    };
    let mut create = None;
    let lane = if let Some(id) = pick(&layout, role, |id| {
        !locked(id)
            && v::lane(d, id).is_some_and(|lane| lane.visible)
            && v::is_free(d, id, start, len, &[])
    }) {
        id
    } else {
        let add = Command::AddTrack {
            bottom: role == Audio,
        };
        let (_, out) = made(d, &add).map_err(|_| "无法创建轨道")?;
        create = Some(add);
        out.created
            .and_then(|id| id.typed::<LaneId>())
            .ok_or("无法定位新轨道")?
    };
    match &mut cmd {
        Command::AddClipRangeAtFirstFree { lane: target, .. } => *target = Some(lane),
        Command::AddClipAtFirstFree { media, .. } => {
            cmd = Command::AddClip {
                media: *media,
                lane,
                start,
                ripple: false,
            }
        }
        Command::AddClipsInSequence { lane: l, .. }
        | Command::AddTextClip { lane: l, .. }
        | Command::AddShapeClip { lane: l, .. }
        | Command::AddLayerClip { lane: l, .. }
        | Command::AddTransitionClip { lane: l, .. } => *l = Some(lane),
        _ => unreachable!(),
    }
    Ok(if let Some(add) = create {
        Command::Batch {
            commands: vec![add, cmd],
        }
    } else {
        cmd
    })
}
fn drop_row(
    layout: &[Row],
    row: i32,
    want: Role,
    overwrite: bool,
    locked: impl Fn(LaneId) -> bool,
) -> Option<i32> {
    let here = layout.get(row as usize)?;
    if locked(here.id) {
        return None;
    }
    if here.accepts(want) {
        return Some(row);
    }
    if overwrite {
        return None;
    }
    let id = pick(layout, want, |id| !locked(id))?;
    layout.iter().position(|r| r.id == id).map(|n| n as i32)
}
pub(super) fn safe_preview(
    layout: &[Row],
    before: &Doc,
    after: &Doc,
    ids: &[ItemId],
    locked: impl Fn(LaneId) -> bool,
) -> bool {
    ids.iter().all(|&id| {
        let (Some(old), Some(new)) = (v::item(before, id), v::item(after, id)) else {
            return false;
        };
        !locked(new.lane)
            && (old.lane == new.lane
                || layout
                    .iter()
                    .find(|r| r.id == new.lane)
                    .is_none_or(|r| r.accepts(Role::of(kind_of(before, old)))))
    })
}
// The document's generic Detach picks the lowest gap, which can be the
// empty main picture lane. Redirect the new sound in the same undo step.
pub(super) fn detach_to_audio(
    d: &Document<Doc>,
    video: ItemId,
    cmd: Command,
    locked: impl Fn(LaneId) -> bool,
) -> Result<Command, &'static str> {
    let picture = v::item(d, video).ok_or("找不到视频")?;
    if locked(picture.lane) {
        return Err("视频轨已锁定");
    }
    let dest = rows(d).into_iter().find(|r| {
        r.role == Audio && !locked(r.id) && v::is_free(d, r.id, picture.start, picture.len, &[])
    });
    let mut commands = Vec::new();
    let lane = if let Some(r) = dest {
        r.id
    } else {
        let add = Command::AddTrack { bottom: true };
        let (_, out) = made(d, &add).map_err(|_| "无法新建音频轨")?;
        commands.push(add);
        out.created
            .and_then(|id| id.typed::<LaneId>())
            .ok_or("无法定位新音频轨")?
    };
    commands.push(cmd);
    let mut batch = Command::Batch { commands };
    let (trial, out) = made(d, &batch).map_err(|_| "无法分离音频")?;
    let sound = out
        .created
        .and_then(|id| id.typed::<ItemId>())
        .ok_or("没有可分离的音频")?;
    if v::item(&trial, sound).is_none_or(|c| c.lane != lane) {
        if let Command::Batch { commands } = &mut batch {
            commands.push(Command::MoveClips {
                moves: vec![ClipMove {
                    item: sound,
                    start: picture.start,
                    lane: Some(lane),
                }],
            });
        }
        let (after, _) = made(d, &batch).map_err(|_| "无法移动分离的音频")?;
        if v::item(&after, sound).is_none_or(|c| c.lane != lane) {
            return Err("音频轨有冲突");
        }
    }
    Ok(batch)
}
impl Studio {
    pub(super) fn routed(&self, cmd: Command) -> Result<Command, &'static str> {
        route_with(
            &self.document,
            cmd,
            |id| self.lane_locked(id),
            self.prefs.mix_media,
        )
    }

    /// The panel's rows under this studio's two timeline modes.
    pub(crate) fn layout(&self) -> Vec<Row> {
        rows_with(self.doc(), self.prefs.free_layers, self.prefs.mix_media)
    }

    /// Move the lane at `row` one place up or down the stack. Only
    /// meaningful with Free layer order on, where the panel is the stack.
    pub fn move_track(&mut self, row: i32, up: bool) {
        if !self.prefs.free_layers {
            self.notify("请先开启工具栏的“自由层级”再调整轨道顺序", true);
            return;
        }
        let Some(lane) = self.row_track(row) else {
            return;
        };
        if self.lane_locked(lane) {
            self.notify("轨道已锁定，无法移动", true);
            return;
        }
        self.apply(Command::MoveTrack {
            lane,
            offset: if up { 1 } else { -1 },
        });
    }

    /// Merge same-kind tracks from the menu on the row at `row`: clips of
    /// the same role family, shown and muted alike, are packed into as
    /// few lanes as their spans need; lanes left with nothing are removed.
    pub fn merge_same_tracks(&mut self, row: i32) {
        let Some(lane) = self.row_track(row) else {
            return;
        };
        let doc = self.doc();
        let Some(clicked) = v::lane(doc, lane) else {
            return;
        };
        let clicked_visible = clicked.visible;
        let clicked_muted = clicked.muted;
        if self.lane_locked(lane) {
            self.notify("轨道已锁定，无法合并", true);
            return;
        }
        if !clicked_visible {
            self.notify("请先显示这条轨道再合并", true);
            return;
        }
        let layout = rows_with(doc, self.prefs.free_layers, self.prefs.mix_media);
        let Some(here) = layout.iter().find(|r| r.id == lane) else {
            return;
        };
        let role = here.role;
        if here.main {
            self.notify("主轨请单独使用；请点击同类型的叠加轨进行合并", false);
            return;
        }
        if matches!(role, Empty | Mixed) {
            self.notify("这条轨道没有可合并的同类轨道", false);
            return;
        }
        // Only lanes that look and sound the same are merged together, so
        // packing never shows hidden material or unmutes muted material.
        let candidates: Vec<Row> = layout
            .iter()
            .filter(|r| {
                !r.main
                    && r.role.same_family(role)
                    && !self.lane_locked(r.id)
                    && v::lane(doc, r.id).is_some_and(|l| l.visible && l.muted == clicked_muted)
            })
            .map(|r| Row {
                id: r.id,
                role: r.role,
                main: r.main,
                mix: r.mix,
            })
            .collect();
        if candidates.len() < 2 {
            self.notify("没有其他同类型轨道需要合并", false);
            return;
        }
        let mut clips: Vec<(ItemId, Tick, TickLen)> = Vec::new();
        for candidate in &candidates {
            for (id, item) in v::on_lane(doc, candidate.id) {
                clips.push((id, item.start, item.len));
            }
        }
        if clips.is_empty() {
            return;
        }
        clips.sort_by_key(|(id, start, _)| (*start, *id));
        // Interval-graph colouring: each clip takes the first lane whose
        // last clip ends before it starts, else a fresh lane.
        let mut last_ends: Vec<Tick> = Vec::new();
        let mut assigned: Vec<usize> = Vec::with_capacity(clips.len());
        for (_, start, len) in &clips {
            let end = *start + *len;
            if let Some(bin) = last_ends.iter().position(|last| *last <= *start) {
                last_ends[bin] = end;
                assigned.push(bin);
            } else {
                last_ends.push(end);
                assigned.push(last_ends.len() - 1);
            }
        }
        let mut targets: Vec<LaneId> = vec![lane];
        for candidate in &candidates {
            if candidate.id != lane {
                targets.push(candidate.id);
            }
        }
        if last_ends.len() > targets.len() {
            self.notify("同类轨道存在无法排开的时间重叠，已取消合并", true);
            return;
        }
        let kept = &targets[..last_ends.len()];
        let mut commands: Vec<Command> = Vec::new();
        let mut moves: Vec<ClipMove> = Vec::new();
        for ((id, start, _), bin) in clips.iter().zip(&assigned) {
            let target = targets[*bin];
            if v::item(doc, *id).is_some_and(|c| c.lane != target) {
                moves.push(ClipMove {
                    item: *id,
                    start: *start,
                    lane: Some(target),
                });
            }
        }
        if !moves.is_empty() {
            commands.push(Command::MoveClips { moves });
        }
        for candidate in &candidates {
            if !kept.contains(&candidate.id) {
                commands.push(Command::RemoveTrack { lane: candidate.id });
            }
        }
        if commands.is_empty() {
            self.notify("同类轨道已经合并完成", false);
            return;
        }
        let count = kept.len();
        let removed = candidates.len().saturating_sub(count);
        self.apply(Command::Batch { commands });
        if removed > 0 {
            self.notify(&format!("已合并为 {count} 条同类轨道"), false);
        }
    }

    /// Spread the lane at `row` so each clip after the first gets a lane
    /// of its own directly above, keeping its place in time.
    pub fn expand_track(&mut self, row: i32) {
        let Some(lane) = self.row_track(row) else {
            return;
        };
        if self.lane_locked(lane) {
            self.notify("轨道已锁定，无法展开", true);
            return;
        }
        let count = v::on_lane(self.doc(), lane).count();
        if count < 2 {
            self.notify("这条轨道只有一个素材，无需展开", false);
            return;
        }
        self.apply(Command::ExpandTrack { lane });
    }
    pub(super) fn landing_row(&self, row: i32, kind: ClipKind) -> Option<i32> {
        let layout = self.layout();
        let want = Role::of(kind);
        drop_row(
            &layout,
            row,
            want,
            self.placement == super::placement::Placement::Overwrite,
            |id| self.lane_locked(id),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use v::bench::Bench;
    fn apply(b: &mut Bench, cmd: Command) -> ItemId {
        let command = route(&b.document, cmd, |_| false).unwrap();
        b.apply(&command)
            .created
            .unwrap()
            .typed::<ItemId>()
            .unwrap()
    }
    #[test]
    fn incompatible_overwrite_and_locked_collision_are_rejected() {
        let mut b = Bench::new();
        let layout = rows(&b.document);
        assert_eq!(drop_row(&layout, 3, Video, true, |_| false), None);
        assert_eq!(drop_row(&layout, 3, Video, false, |_| false), Some(2));
        let l = layout[1].id;
        let above = layout[0].id;
        let m = b.add_media("a.mp4", model::MediaKind::Video, 3.);
        let a = b.add_clip(m, l, 0.);
        b.add_clip(m, l, 3.);
        let cmd = Command::MoveClips {
            moves: vec![ClipMove {
                item: a,
                lane: Some(l),
                start: v::tick(3.),
            }],
        };
        let (after, _) = made(&b.document, &cmd).unwrap();
        assert_eq!(v::item(&after, a).unwrap().lane, above);
        assert!(!safe_preview(&layout, &b.document, &after, &[a], |id| id == above));
    }
    #[test]
    fn mixed_non_picture_is_not_main() {
        let mut b = Bench::new();
        let low = b.main_lane();
        let picture = v::lanes(&b.document)[1];
        let m = b.add_media("music.wav", model::MediaKind::Audio, 3.);
        b.add_clip(m, low, 0.);
        b.apply(&Command::AddTextClip {
            start: v::tick(4.),
            lane: Some(low),
            len: None,
            above: true,
            title: None,
            offset_y: None,
        });
        let video = b.add_media("v.mp4", model::MediaKind::Video, 3.);
        b.add_clip(video, picture, 0.);
        assert_eq!(main_lane(&b.document), Some(picture));
    }
    #[test]
    fn automatic_placement_avoids_hidden_main_lane() {
        let mut b = Bench::new();
        let main = b.main_lane();
        let media = b.add_media("scene.mp4", model::MediaKind::Video, 10.);
        b.apply(&Command::SetTrackFlag {
            lane: main,
            flag: concat_doc::commands::LaneFlag::Visible,
            value: false,
        });
        for cmd in [
            Command::AddClipAtFirstFree {
                media,
                start: v::tick(1.),
            },
            Command::AddClipRangeAtFirstFree {
                media,
                start: v::tick(4.),
                source_in: v::tick(2.),
                source_out: v::tick(3.),
                lane: None,
            },
        ] {
            let routed = route(&b.document, cmd, |_| false).unwrap();
            let clip: ItemId = b.apply(&routed).created.unwrap().typed().unwrap();
            let lane = v::item(&b.document, clip).unwrap().lane;
            assert_ne!(lane, main);
            assert!(v::lane(&b.document, lane).unwrap().visible);
        }
    }

    #[test]
    fn batch_auto_placement_uses_visible_unlocked_lanes_and_staged_edits() {
        let mut b = Bench::new();
        let main = b.main_lane();
        let media = b.add_media("scene.mp4", model::MediaKind::Video, 10.);
        b.apply(&Command::SetTrackFlag {
            lane: main,
            flag: concat_doc::commands::LaneFlag::Visible,
            value: false,
        });
        let before = b.document.clone();
        let batch = Command::Batch {
            commands: vec![
                Command::AddClipAtFirstFree {
                    media,
                    start: v::tick(1.),
                },
                Command::Batch {
                    commands: vec![Command::AddClipRangeAtFirstFree {
                        media,
                        start: v::tick(1.),
                        source_in: v::tick(2.),
                        source_out: v::tick(4.),
                        lane: None,
                    }],
                },
            ],
        };
        let routed = route(&b.document, batch, |_| false).unwrap();
        let (after, _) = made(&b.document, &routed).unwrap();
        let placed = v::items(&after);
        assert_eq!(placed.len(), 2);
        assert_ne!(placed[0].1.lane, placed[1].1.lane);
        for (_, clip) in placed {
            assert_ne!(clip.lane, main);
            assert!(v::lane(&after, clip.lane).unwrap().visible);
        }
        let range = Command::Batch {
            commands: vec![Command::AddClipRangeAtFirstFree {
                media,
                start: v::tick(1.),
                source_in: v::tick(2.),
                source_out: v::tick(4.),
                lane: None,
            }],
        };
        let unblocked = route(&before, range.clone(), |_| false).unwrap();
        let (without_lock, _) = made(&before, &unblocked).unwrap();
        let locked = v::items(&without_lock)[0].1.lane;
        let routed = route(&before, range, |id| id == locked).unwrap();
        let (after_locked, _) = made(&before, &routed).unwrap();
        assert!(
            v::items(&after_locked)
                .iter()
                .all(|(_, clip)| clip.lane != locked)
        );
    }

    #[test]
    fn routing_preserves_transition_cleanup_in_one_batch() {
        let mut b = Bench::new();
        let lane = b.main_lane();
        let media = b.add_media("scene.mp4", model::MediaKind::Video, 4.);
        let clip = b.add_clip(media, lane, 0.);
        let over = b.lane(0);
        let transition: ItemId = b
            .apply(&Command::AddTransitionClip {
                start: v::tick(1.),
                len: Some(v::len(1.)),
                package: "concat.cross-fade".into(),
                name: "Fade".into(),
                lane: Some(over),
            })
            .created
            .unwrap()
            .typed()
            .unwrap();
        let move_clip = Command::MoveClips {
            moves: vec![ClipMove {
                item: clip,
                start: v::tick(10.),
                lane: None,
            }],
        };
        let swept = v::sweep_strays(&b.document, move_clip, &[clip]);
        let routed = route(&b.document, swept, |_| false).unwrap();
        b.apply(&routed);
        assert!(v::item(&b.document, transition).is_none());
        assert_eq!(v::item(&b.document, clip).unwrap().start, v::tick(10.));
    }

    #[test]
    fn routing_preserves_multi_trim_transition_cleanup() {
        let mut b = Bench::new();
        let main = b.main_lane();
        let media = b.add_media("scene.mp4", model::MediaKind::Video, 4.);
        let first = b.add_clip(media, main, 0.);
        let second = b.add_clip(media, main, 6.);
        let overlay = b.lane(0);
        let transition: ItemId = b
            .apply(&Command::AddTransitionClip {
                start: v::tick(1.),
                len: Some(v::len(1.)),
                package: "concat.cross-fade".into(),
                name: "Fade".into(),
                lane: Some(overlay),
            })
            .created
            .unwrap()
            .typed()
            .unwrap();
        let trims = Command::Batch {
            commands: vec![
                Command::TrimClip {
                    item: first,
                    edge: TrimEdge::Head,
                    delta: v::dur(3.),
                    ripple: false,
                },
                Command::TrimClip {
                    item: second,
                    edge: TrimEdge::Tail,
                    delta: v::dur(-1.),
                    ripple: false,
                },
            ],
        };
        let swept = v::sweep_strays(&b.document, trims, &[first, second]);
        let routed = route(&b.document, swept, |_| false).unwrap();
        b.apply(&routed);
        assert!(v::item(&b.document, transition).is_none());
        assert_eq!(v::item(&b.document, first).unwrap().start, v::tick(3.));
        assert_eq!(v::item(&b.document, second).unwrap().len, v::len(3.));
    }

    #[test]
    fn routing_refuses_placement_before_transition_cleanup() {
        let mut b = Bench::new();
        let main = b.main_lane();
        let video = b.add_media("scene.mp4", model::MediaKind::Video, 4.);
        let audio = b.add_media("music.wav", model::MediaKind::Audio, 4.);
        let clip = b.add_clip(video, main, 0.);
        let overlay = b.lane(0);
        b.apply(&Command::AddTransitionClip {
            start: v::tick(1.),
            len: Some(v::len(1.)),
            package: "concat.cross-fade".into(),
            name: "Fade".into(),
            lane: Some(overlay),
        });
        let destination = v::lanes(&b.document)
            .into_iter()
            .find(|lane| {
                *lane != main && *lane != overlay && v::on_lane(&b.document, *lane).next().is_none()
            })
            .unwrap();
        let move_clip = Command::MoveClips {
            moves: vec![ClipMove {
                item: clip,
                start: v::tick(10.),
                lane: Some(destination),
            }],
        };
        let swept = v::sweep_strays(&b.document, move_clip, &[clip]);
        let Command::Batch { mut commands } = swept else {
            panic!("a stranded transition needs cleanup");
        };
        commands.insert(
            1,
            Command::AddClip {
                media: audio,
                lane: destination,
                start: v::tick(0.),
                ripple: false,
            },
        );
        assert!(route(&b.document, Command::Batch { commands }, |_| false).is_err());
    }

    #[test]
    fn source_range_routing_respects_locked_and_audio_lanes() {
        let mut b = Bench::new();
        let main = b.main_lane();
        let audio = b.add_media("music.wav", model::MediaKind::Audio, 10.);
        let range = Command::AddClipRangeAtFirstFree {
            media: audio,
            start: v::tick(1.),
            source_in: v::tick(3.),
            source_out: v::tick(5.),
            lane: None,
        };
        let cmd = route(&b.document, range, |id| id == main).unwrap();
        let created: ItemId = b.apply(&cmd).created.unwrap().typed().unwrap();
        let clip = v::item(&b.document, created).unwrap();
        assert_ne!(clip.lane, main);
        assert_eq!(clip.offset, v::tick(3.));
        assert_eq!(
            clip.len,
            concat_doc::TickLen::new(2 * concat_doc::TICKS_PER_SECOND).unwrap()
        );
    }

    #[test]
    fn detaching_from_overlay_preserves_empty_main_and_locked_audio() {
        let mut b = Bench::new();
        let main = b.main_lane();
        let layout = rows(&b.document);
        let audio = layout.last().unwrap().id;
        let src = b.add_media("video.mp4", model::MediaKind::Video, 3.);
        let video = b.add_clip(src, layout[0].id, 0.);
        for locked in [false, true] {
            let cmd = detach_to_audio(
                &b.document,
                video,
                Command::DetachAudio { item: video },
                |l| locked && l == audio,
            )
            .unwrap();
            let (after, out) = made(&b.document, &cmd).unwrap();
            let sound = out.created.unwrap().typed::<ItemId>().unwrap();
            let c = v::item(&after, sound).unwrap();
            assert_eq!(c.lane == audio, !locked);
            assert_eq!(v::on_lane(&after, main).count(), 0);
            assert_eq!(main_lane(&after), Some(main));
            assert!(v::row_of(&after, c.lane) > v::row_of(&after, main));
        }
    }
    #[test]
    fn blank_audio_first_and_video() {
        let mut b = Bench::new();
        let main = b.main_lane();
        let check = |d: &Doc| {
            let layout = rows(d);
            assert_eq!(layout.iter().filter(|r| r.main).count(), 1);
            assert_eq!(main_lane(d), Some(main));
            assert_eq!(layout.last().unwrap().role, Audio);
            for (row, r) in layout.iter().enumerate() {
                assert_eq!(v::row_of(d, r.id), Some(row));
                assert_eq!(v::lane_at_row(d, row), Some(r.id));
            }
        };
        check(&b.document);
        let music = b.add_media("music.wav", model::MediaKind::Audio, 3.);
        let video = b.add_media("v.mp4", model::MediaKind::Video, 3.);
        let a = apply(
            &mut b,
            Command::AddClipAtFirstFree {
                media: music,
                start: Tick::ZERO,
            },
        );
        let x = apply(
            &mut b,
            Command::AddClipAtFirstFree {
                media: video,
                start: Tick::ZERO,
            },
        );
        check(&b.document);
        assert_ne!(v::item(&b.document, a).unwrap().lane, main);
        assert_eq!(v::item(&b.document, x).unwrap().lane, main);
        b.apply(&Command::AddTrack { bottom: true });
        check(&b.document);
        assert_eq!(
            rows(&b.document).iter().filter(|r| r.role == Audio).count(),
            2
        );
    }
    #[test]
    fn overlay_title_and_filter_stay_above_main() {
        let mut b = Bench::new();
        let main = b.main_lane();
        apply(
            &mut b,
            Command::AddTextClip {
                lane: None,
                start: Tick::ZERO,
                len: None,
                above: true,
                title: None,
                offset_y: None,
            },
        );
        apply(
            &mut b,
            Command::AddLayerClip {
                lane: None,
                start: Tick::ZERO,
                len: None,
                name: "look".into(),
                package: "test.filter".into(),
                sound: false,
            },
        );
        let d = &b.document;
        assert_eq!(main_lane(d), Some(main));
        assert_eq!(v::on_lane(d, main).count(), 0);
        let layout = rows(d);
        assert_eq!(
            layout.iter().map(|r| r.role).collect::<Vec<_>>(),
            [Filter, Text, Empty, Audio]
        );
        let add = Command::AddTextClip {
            lane: None,
            start: Tick::ZERO,
            len: None,
            above: true,
            title: None,
            offset_y: None,
        };
        let id = apply(&mut b, add);
        assert_eq!(
            rows(&b.document)[0].id,
            v::item(&b.document, id).unwrap().lane
        );
    }
    #[test]
    fn legacy_mixed_and_locked_tracks_keep_their_contents() {
        let mut b = Bench::new();
        let main = b.main_lane();
        let music = b.add_media("music.wav", model::MediaKind::Audio, 3.);
        let video = b.add_media("v.mp4", model::MediaKind::Video, 3.);
        b.add_clip(video, main, 0.);
        b.add_clip(music, main, 3.);
        let before = rows(&b.document);
        assert!(before.iter().any(|r| r.main && r.role == Mixed));
        let cmd = route(
            &b.document,
            Command::AddClipAtFirstFree {
                media: music,
                start: v::tick(8.),
            },
            |_| true,
        )
        .unwrap();
        let (after, _) = made(&b.document, &cmd).unwrap();
        assert!(
            before
                .iter()
                .all(|r| v::on_lane(&b.document, r.id).eq(v::on_lane(&after, r.id)))
        );
        assert_eq!(rows(&after).len(), before.len() + 1);
        assert_eq!(main_lane(&after), Some(main));
    }
    #[test]
    fn text_and_captions_share_a_lane_and_other_types_are_refused() {
        let mut b = Bench::new();
        let main = b.main_lane();
        let video = b.add_media("v.mp4", model::MediaKind::Video, 5.);
        b.add_clip(video, main, 0.);
        let add_text = |start: f64| Command::AddTextClip {
            lane: None,
            start: v::tick(start),
            len: None,
            above: true,
            title: None,
            offset_y: None,
        };
        assert!(
            route(
                &b.document,
                Command::AddTextClip {
                    lane: Some(main),
                    start: v::tick(0.),
                    len: None,
                    above: true,
                    title: None,
                    offset_y: None,
                },
                |_| false,
            )
            .is_err(),
            "text cannot go on the main video lane"
        );
        let cmd = route(&b.document, add_text(0.), |_| false).unwrap();
        let first: ItemId = b.apply(&cmd).created.unwrap().typed().unwrap();
        let text_lane = v::item(&b.document, first).unwrap().lane;
        let before = rows(&b.document).len();
        let cmd = route(&b.document, add_text(10.), |_| false).unwrap();
        let second: ItemId = b.apply(&cmd).created.unwrap().typed().unwrap();
        assert_eq!(v::item(&b.document, second).unwrap().lane, text_lane);
        assert_eq!(
            rows(&b.document).len(),
            before,
            "a second text reuses its lane"
        );
        assert!(
            route(
                &b.document,
                Command::AddShapeClip {
                    lane: Some(text_lane),
                    start: v::tick(30.),
                    len: None,
                    name: "图形".into(),
                    style: None,
                    above: true,
                },
                |_| false,
            )
            .is_err(),
            "a shape cannot go on a text lane"
        );
        assert!(
            route(
                &b.document,
                Command::MoveClips {
                    moves: vec![ClipMove {
                        item: first,
                        lane: Some(main),
                        start: v::tick(0.),
                    }],
                },
                |_| false,
            )
            .is_err(),
            "text cannot be moved onto the main video lane"
        );
        let captions = Command::PlaceCaptions {
            cues: vec![concat_doc::commands::Cue {
                start: v::tick(20.),
                len: v::len(1.),
                words: "字幕".into(),
                times: Vec::new(),
                heard: None,
            }],
            look: model::CaptionLook::default(),
            lane: None,
        };
        let routed = route(&b.document, captions, |_| false).unwrap();
        assert!(matches!(
            &routed,
            Command::PlaceCaptions { lane: Some(lane), .. } if *lane == text_lane
        ));
        let applied = b.apply(&routed);
        assert_eq!(
            applied.created.unwrap().typed::<LaneId>().unwrap(),
            text_lane
        );
        assert_eq!(v::on_lane(&b.document, text_lane).count(), 3);
    }

    #[test]
    fn free_layer_order_and_mix_media_open_the_stack_and_lanes() {
        let mut b = Bench::new();
        let main = b.main_lane();
        let text = Command::AddTextClip {
            lane: None,
            start: Tick::ZERO,
            len: None,
            above: true,
            title: None,
            offset_y: None,
        };
        let cmd = route_with(&b.document, text, |_| false, true).unwrap();
        let first: ItemId = b.apply(&cmd).created.unwrap().typed().unwrap();
        let lane = v::item(&b.document, first).unwrap().lane;
        assert_ne!(lane, main, "auto-placement keeps text off the main lane");
        assert!(
            route_with(
                &b.document,
                Command::AddTextClip {
                    lane: Some(main),
                    start: Tick::ZERO,
                    len: None,
                    above: true,
                    title: None,
                    offset_y: None,
                },
                |_| false,
                true,
            )
            .is_err(),
            "an empty main lane stays picture-only under mix media"
        );

        // Mix media lets a picture join the text lane in one undo step.
        let movie = b.add_media("mix.mp4", model::MediaKind::Video, 3.);
        let join = Command::AddClip {
            media: movie,
            lane,
            start: v::tick(10.),
            ripple: false,
        };
        let cmd = route_with(&b.document, join, |_| false, true).unwrap();
        b.apply(&cmd);
        assert_eq!(v::on_lane(&b.document, lane).count(), 2);
        // Audio and the three layer kinds still respect the mixed rules.
        let music = b.add_media("mix.wav", model::MediaKind::Audio, 3.);
        assert!(
            route_with(
                &b.document,
                Command::AddClip {
                    media: music,
                    lane,
                    start: v::tick(20.),
                    ripple: false,
                },
                |_| false,
                true,
            )
            .is_err(),
            "audio stays off a mixed picture lane"
        );
        assert!(
            route_with(
                &b.document,
                Command::AddLayerClip {
                    lane: Some(main),
                    start: Tick::ZERO,
                    len: None,
                    name: "look".into(),
                    package: "test.filter".into(),
                    sound: false,
                },
                |_| false,
                true,
            )
            .is_err(),
            "a filter cannot land on the main lane even with mix media on"
        );

        // With free layers on, the panel is the document's stack reversed.
        let free = rows_with(&b.document, true, true);
        let stack: Vec<LaneId> = v::lanes(&b.document).into_iter().rev().collect();
        assert_eq!(free.iter().map(|r| r.id).collect::<Vec<_>>(), stack);
        assert!(free[0].mix && free.iter().all(|r| r.mix));

        // Moving the second row up swaps it above the top row in the panel,
        // and the move is one document command.
        let moving = free[1].id;
        let before_top = free[0].id;
        let (after, _) = made(
            &b.document,
            &Command::MoveTrack {
                lane: moving,
                offset: 1,
            },
        )
        .unwrap();
        let moved = rows_with(&after, true, true);
        assert_eq!(moved[0].id, moving);
        assert_eq!(moved[1].id, before_top);
    }
}
