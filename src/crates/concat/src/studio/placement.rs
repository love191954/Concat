// SPDX-License-Identifier: AGPL-3.0-or-later
//! Explicit bin edits. Plan on the exact snapshot from which the batch will mint IDs.
use super::*;
use crate::doc_view as v;
use concat_doc::commands::{STILL_LEN, made};

type Plan = Result<Command, &'static str>;
const LOCKED: &str = "目标轨道已锁定";
const CONFLICT: &str = "剪点过近或发生轨道冲突，未改动时间线";
const LINK: &str = "操作会拆散关联片段，请先解除关联或调整剪点";

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Placement {
    #[default]
    Auto,
    Insert,
    Overwrite,
}

// The playhead and drop ghost cross Slint as f32 seconds. Restore the exact
// edge at that displayed time instead of leaving a sub-frame sliver.
fn exact_edge(d: &Doc, lane: LaneId, at: Tick) -> Tick {
    let shown = v::secs(at) as f32;
    v::on_lane(d, lane)
        .flat_map(|(_, c)| [c.start, v::end(c)])
        .find(|edge| v::secs(*edge) as f32 == shown)
        .unwrap_or(at)
}

fn magnet(d: &Doc, lane: LaneId, at: Tick) -> Tick {
    let mut edge = Tick::ZERO;
    for (_, clip) in v::on_lane(d, lane) {
        if clip.start == at || (clip.start < at && at < v::end(clip)) {
            return at;
        }
        if clip.start > at {
            break;
        }
        edge = v::end(clip);
    }
    edge
}

/// Whether `item` on another lane follows the main track under the
/// 联动设置 kinds: captions, titles, picture overlays (画中画), shapes,
/// effects and adjustments, and sound. Detached sound (a clip's own sound
/// set apart) keeps its own tie and never rides along here.
pub(super) fn linkage_follows(
    doc: &Doc,
    item: &Item,
    main: LaneId,
    kinds: &crate::prefs::LinkageKinds,
) -> bool {
    if item.lane == main {
        return false;
    }
    if item
        .link
        .as_ref()
        .is_some_and(|link| link.kind == model::LinkKind::SoundOf)
    {
        return false;
    }
    match v::kind(doc, item) {
        Kind::Text => {
            let caption = v::lane(doc, item.lane).is_some_and(|lane| lane.captions.is_some());
            if caption {
                kinds.captions
            } else {
                kinds.titles
            }
        }
        Kind::Video | Kind::Image => kinds.pip,
        Kind::Shape => kinds.shapes,
        Kind::Layer => kinds.effects,
        Kind::Audio | Kind::SoundLayer => kinds.audio,
        Kind::Transition | Kind::Other => false,
    }
}

fn protected(before: &Doc, after: &Doc, locked: impl Fn(LaneId) -> bool) -> bool {
    v::lanes(before)
        .into_iter()
        .filter(|&l| locked(l))
        .all(|l| v::on_lane(before, l).eq(v::on_lane(after, l)))
}

// Plan from the press snapshot. A preview must never become the next drag's input.
pub(super) fn storyboard(
    d: &Document<Doc>,
    main: LaneId,
    target: LaneId,
    moves: Vec<ClipMove>,
    pointer: f64,
    magnetic: bool,
    locked: impl Fn(LaneId) -> bool,
) -> Plan {
    storyboard_kinds(
        d,
        main,
        target,
        moves,
        pointer,
        magnetic,
        locked,
        &crate::prefs::LinkageKinds::default(),
    )
}

/// `storyboard` with the 联动设置 kinds: only clips of the kinds switched
/// on follow the main track.
#[allow(clippy::too_many_arguments)]
pub(super) fn storyboard_kinds(
    d: &Document<Doc>,
    main: LaneId,
    target: LaneId,
    mut moves: Vec<ClipMove>,
    pointer: f64,
    magnetic: bool,
    locked: impl Fn(LaneId) -> bool,
    kinds: &crate::prefs::LinkageKinds,
) -> Plan {
    if locked(target) {
        return Err(LOCKED);
    }
    if !magnetic
        && target == main
        && v::on_lane(d, main)
            .any(|(_, c)| !matches!(v::kind(d, c), Kind::Video | Kind::Image | Kind::Other))
    {
        return Err("混合轨含非画面素材，请先分轨再覆盖");
    }
    moves.sort_by_key(|m| v::item(d, m.item).map(|c| c.start));
    let ids: Vec<_> = moves.iter().map(|m| m.item).collect();
    let mut commands = Vec::new();
    if magnetic {
        let mut order: Vec<_> = v::on_lane(d, main)
            .filter(|(id, _)| !ids.contains(id))
            .collect();
        if target == main {
            // Measure in original coordinates so the opening gap cannot flip the drop side.
            let gap = order.partition_point(|(_, c)| v::start_s(c) + v::len_s(c) * 0.5 <= pointer);
            let incoming = ids
                .iter()
                .map(|&id| Ok((id, v::item(d, id).ok_or(CONFLICT)?)))
                .collect::<Result<Vec<_>, &str>>()?;
            order.splice(gap..gap, incoming);
            moves.clear();
        }
        let mut start = Tick::ZERO;
        for (item, c) in order {
            if c.start != start || c.lane != main {
                moves.push(ClipMove {
                    item,
                    start,
                    lane: Some(main),
                });
            }
            start = start.checked_add(c.len.dur()).ok_or(CONFLICT)?;
        }
        // Attach secondary items by their original start, never by the moving preview.
        if v::sequence(d).is_some_and(|s| s.linkage) {
            let mut anchors: Vec<_> = moves
                .iter()
                .filter_map(|m| {
                    let c = v::item(d, m.item)?;
                    (c.lane == main).then_some((c.start, v::end(c), m.start))
                })
                .collect();
            anchors.sort_by_key(|a| a.0);
            for (item, c) in v::items(d) {
                // Detached sound is independent. The tie only enables Reattach.
                if c.lane == main
                    || locked(c.lane)
                    || ids.contains(&item)
                    || c.link
                        .as_ref()
                        .is_some_and(|link| link.kind == model::LinkKind::SoundOf)
                    || !linkage_follows(d, c, main, kinds)
                {
                    continue;
                }
                let n = anchors.partition_point(|a| a.0 <= c.start);
                if n > 0 {
                    let (old, end, new) = anchors[n - 1];
                    if c.start < end {
                        let start = new.checked_add(c.start - old).ok_or(CONFLICT)?;
                        start.checked_add(c.len.dur()).ok_or(CONFLICT)?;
                        moves.push(ClipMove {
                            item,
                            start,
                            lane: None,
                        });
                    }
                }
            }
        }
    } else if target == main {
        let mut trial = d.clone();
        for m in &mut moves {
            let at = exact_edge(d, main, m.start);
            m.start = at;
            let end = at
                .checked_add(v::item(d, m.item).ok_or(CONFLICT)?.len.dur())
                .ok_or(CONFLICT)?;
            for point in [at, end] {
                let cut = v::on_lane(&trial, main)
                    .find(|(id, c)| !ids.contains(id) && c.start < point && point < v::end(c))
                    .map(|(id, _)| id);
                if let Some(id) = cut {
                    let split = Command::SplitClips {
                        items: vec![id],
                        at: point,
                    };
                    let (next, result) = made(&trial, &split).map_err(|_| CONFLICT)?;
                    result.created.ok_or(CONFLICT)?;
                    commands.push(split);
                    trial = next;
                }
            }
            let items: Vec<_> = v::on_lane(&trial, main)
                .filter(|(id, c)| !ids.contains(id) && c.start >= at && c.start < end)
                .map(|(id, _)| id)
                .collect();
            if !items.is_empty() {
                let remove = Command::RemoveClips {
                    items,
                    ripple: false,
                };
                trial = made(&trial, &remove).map_err(|_| CONFLICT)?.0;
                commands.push(remove);
            }
        }
    }
    if moves
        .iter()
        .all(|m| v::item(d, m.item).is_some_and(|c| Some(c.lane) == m.lane && c.start == m.start))
    {
        return Err("");
    }
    commands.push(Command::MoveClips { moves });
    let cmd = Command::Batch { commands };
    validate_moves(d, cmd, locked, Some((&ids, target, main, magnetic)))
}

fn validate(d: &Document<Doc>, cmd: Command, locked: impl Fn(LaneId) -> bool) -> Plan {
    validate_moves(d, cmd, locked, None)
}
fn validate_moves(
    d: &Document<Doc>,
    cmd: Command,
    locked: impl Fn(LaneId) -> bool,
    landing: Option<(&[ItemId], LaneId, LaneId, bool)>,
) -> Plan {
    let (after, _) = made(d, &cmd).map_err(|_| CONFLICT)?;
    if !protected(d, &after, locked) {
        return Err("操作会影响锁定轨道，已取消");
    }
    for (id, c) in v::items(d) {
        let new = v::item(&after, id);
        if let Some((ids, _, main, magnetic)) = landing
            && !magnetic
            && c.lane != main
            && !ids.contains(&id)
            && new != Some(c)
        {
            return Err(CONFLICT);
        }
        if let Some((ids, target, _, _)) = landing
            && ids.contains(&id)
        {
            if new.is_none_or(|n| n.lane != target || n.len != c.len) {
                return Err(CONFLICT);
            }
        } else if new.is_some_and(|n| n.lane != c.lane) {
            return Err(CONFLICT);
        }
        if let Some(link) = &c.link {
            let pair = v::item(d, link.to).ok_or(LINK)?;
            match (new, v::item(&after, link.to)) {
                (Some(a), Some(b))
                    if (a.start - c.start == b.start - pair.start
                        || (link.kind == model::LinkKind::SoundOf && a.link == c.link))
                        && a.len == c.len
                        && b.len == pair.len => {}
                (None, None) => {}
                _ => return Err(LINK),
            }
        }
    }
    Ok(cmd)
}

fn placement(
    d: &Document<Doc>,
    lane: LaneId,
    at: Tick,
    media: Vec<MediaId>,
    mode: Placement,
    mix: bool,
    locked: impl Fn(LaneId) -> bool,
) -> Plan {
    placement_kinds(
        d,
        lane,
        at,
        media,
        mode,
        mix,
        locked,
        &crate::prefs::LinkageKinds::default(),
    )
}

#[allow(clippy::too_many_arguments)]
fn placement_kinds(
    d: &Document<Doc>,
    lane: LaneId,
    at: Tick,
    media: Vec<MediaId>,
    mode: Placement,
    mix: bool,
    locked: impl Fn(LaneId) -> bool,
    kinds: &crate::prefs::LinkageKinds,
) -> Plan {
    if locked(lane) {
        return Err(LOCKED);
    }
    let sound_only = tracks::rows_with(d, false, mix)
        .iter()
        .any(|r| r.id == lane && r.role == tracks::Role::Audio)
        && media
            .iter()
            .any(|&id| v::media(d, id).is_some_and(|m| m.kind == model::MediaKind::Video));
    if media.is_empty() || (mode == Placement::Auto && !sound_only) {
        return Err(CONFLICT);
    }
    let mut end = at;
    for &id in &media {
        let file = v::media(d, id).ok_or("找不到素材")?;
        if sound_only
            && !(file.kind == model::MediaKind::Audio
                || (file.kind == model::MediaKind::Video && file.has_sound))
        {
            return Err("素材没有音轨，无法提取声音");
        }
        let len = match file.kind {
            model::MediaKind::Video | model::MediaKind::Audio => file.length.unwrap_or(STILL_LEN),
            _ => STILL_LEN,
        };
        end = end.checked_add(len.dur()).ok_or(CONFLICT)?;
    }
    // Fill a free gap without changing the timing of later audio. Only
    // make room on collision or when Insert was explicitly selected.
    if mode == Placement::Auto && v::is_free(d, lane, at, (end - at).to_len().ok_or(CONFLICT)?, &[])
    {
        return validate(
            d,
            Command::AddSoundClips {
                media,
                lane,
                start: at,
            },
            locked,
        );
    }
    let mode = if mode == Placement::Auto {
        Placement::Insert
    } else {
        mode
    };
    if !mix
        && mode == Placement::Overwrite
        && v::on_lane(d, lane).any(|(_, c)| {
            c.start < end
                && at < v::end(c)
                && media.iter().any(|id| {
                    let audio = sound_only
                        || v::media(d, *id).is_some_and(|m| m.kind == model::MediaKind::Audio);
                    if audio {
                        v::kind(d, c) != Kind::Audio
                    } else {
                        !matches!(v::kind(d, c), Kind::Video | Kind::Image | Kind::Other)
                    }
                })
        })
    {
        return Err("不能覆盖其他类型的素材");
    }
    let mut trial = d.clone();
    let mut commands = vec![];
    for point in [at, end]
        .into_iter()
        .take(if mode == Placement::Insert { 1 } else { 2 })
    {
        let cut = v::on_lane(&trial, lane)
            .find(|(_, c)| c.start < point && point < v::end(c))
            .map(|(id, _)| id);
        if let Some(id) = cut {
            let split = Command::SplitClips {
                items: vec![id],
                at: point,
            };
            let (next, result) = made(&trial, &split).map_err(|_| CONFLICT)?;
            if result.created.is_none() {
                return Err(CONFLICT);
            }
            commands.push(split);
            trial = next;
        }
    }
    if mode == Placement::Overwrite {
        let items: Vec<_> = v::on_lane(&trial, lane)
            .filter(|(_, c)| c.start >= at && c.start < end)
            .map(|(id, _)| id)
            .collect();
        if !items.is_empty() {
            commands.push(Command::RemoveClips {
                items,
                ripple: false,
            });
        }
    } else {
        let linked =
            tracks::main_lane(d) == Some(lane) && v::sequence(d).is_some_and(|s| s.linkage);
        let main = tracks::main_lane(d);
        let mut moves = vec![];
        for (item, c) in v::items(&trial) {
            if c.start >= at
                && (c.lane == lane
                    || (linked
                        && !locked(c.lane)
                        && main.is_none_or(|m| linkage_follows(d, c, m, kinds))))
            {
                let start = c.start.checked_add(end - at).ok_or(CONFLICT)?;
                start.checked_add(c.len.dur()).ok_or(CONFLICT)?;
                moves.push(ClipMove {
                    item,
                    start,
                    lane: None,
                });
            }
        }
        if !moves.is_empty() {
            commands.push(Command::MoveClips { moves });
        }
    }
    commands.push(if sound_only {
        Command::AddSoundClips {
            media: media.clone(),
            start: at,
            lane,
        }
    } else {
        Command::AddClipsInSequence {
            media: media.clone(),
            start: at,
            lane: Some(lane),
            ripple: false,
        }
    });
    let cmd = validate(d, Command::Batch { commands }, locked)?;
    let (after, _) = made(d, &cmd).map_err(|_| CONFLICT)?;
    // Removal can sweep transitions from another lane before the replacement
    // arrives. Never commit an overwrite with collateral changes.
    if mode == Placement::Overwrite && !protected(d, &after, |other| other != lane) {
        return Err("覆盖会影响其他轨道的转场或关联片段，已取消");
    }
    let mut cursor = at;
    let mut inserted = v::on_lane(&after, lane).filter(|(_, c)| c.start >= at && c.start < end);
    for id in media {
        let (_, c) = inserted.next().ok_or(CONFLICT)?;
        if c.start != cursor
            || v::media_id(c) != Some(id)
            || (sound_only && v::kind(&after, c) != Kind::Audio)
        {
            return Err(CONFLICT);
        }
        cursor = v::end(c);
    }
    if cursor != end || inserted.next().is_some() {
        return Err(CONFLICT);
    }
    Ok(cmd)
}

fn close_gaps(d: &Document<Doc>, locked: impl Fn(LaneId) -> bool) -> Plan {
    close_gaps_kinds(d, locked, &crate::prefs::LinkageKinds::default())
}

/// `close_gaps` with the 联动设置 kinds: only lanes whose clips are of a
/// linked kind ride along when the gaps close.
fn close_gaps_kinds(
    d: &Document<Doc>,
    locked: impl Fn(LaneId) -> bool,
    kinds: &crate::prefs::LinkageKinds,
) -> Plan {
    let main = tracks::main_lane(d).ok_or(CONFLICT)?;
    if locked(main) {
        return Err(LOCKED);
    }
    let mut end = Tick::ZERO;
    let mut gaps = vec![];
    for (_, c) in v::on_lane(d, main) {
        if c.start > end {
            gaps.push((end, c.start));
        }
        end = v::end(c);
    }
    if gaps.is_empty() {
        return Err("主轨没有空隙");
    }
    let linked = v::sequence(d).is_some_and(|s| s.linkage);
    let mut moves = vec![];
    for lane in v::lanes(d) {
        if lane != main && (!linked || locked(lane)) {
            continue;
        }
        let mut shift = TickDur::ZERO;
        let mut remaining = gaps.iter().peekable();
        for (item, c) in v::on_lane(d, lane) {
            // Under linkage, a lane follows only through clips of a linked
            // kind: an audio lane left out of 联动设置 stays put.
            if lane != main && !linkage_follows(d, c, main, kinds) {
                continue;
            }
            while let Some(&&(left, right)) = remaining.peek() {
                if right > c.start {
                    break;
                }
                shift = shift + (right - left);
                remaining.next();
            }
            if shift != TickDur::ZERO {
                moves.push(ClipMove {
                    item,
                    start: c.start - shift,
                    lane: None,
                });
            }
        }
    }
    validate(d, Command::MoveClips { moves }, locked)
}

impl Studio {
    pub fn set_placement(&mut self, value: i32) {
        self.placement = match value {
            1 => Placement::Insert,
            2 => Placement::Overwrite,
            _ => Placement::Auto,
        };
        self.notify(
            match self.placement {
                Placement::Auto => "自动放置 · 使用原有轨道规则",
                Placement::Insert => "插入 · 后段右移，开启磁吸时主轨空白吸到前一剪点",
                Placement::Overwrite => "覆盖 · 仅替换目标范围，后段不移动",
            },
            false,
        );
    }
    pub fn placement_index(&self) -> i32 {
        self.placement as i32
    }
    pub fn close_main_gaps(&mut self) {
        self.flush_commit();
        match close_gaps_kinds(
            &self.document,
            |l| self.lane_locked(l),
            &self.prefs.linkage_kinds,
        ) {
            Ok(cmd) => {
                self.apply(cmd);
            }
            Err(message) => self.notify(message, false),
        }
    }
    pub(super) fn drop_point(&self, lane: LaneId, at: Tick) -> Tick {
        let at = exact_edge(self.doc(), lane, at);
        if self.placement == Placement::Insert
            && self.prefs.magnetic()
            && tracks::main_lane(self.doc()) == Some(lane)
        {
            magnet(self.doc(), lane, at)
        } else {
            at
        }
    }
    pub(super) fn place_files(
        &mut self,
        lane: LaneId,
        at: Tick,
        files: Vec<MediaId>,
    ) -> Option<String> {
        self.flush_commit();
        let point = self.drop_point(lane, at);
        match placement_kinds(
            &self.document,
            lane,
            point,
            files,
            self.placement,
            self.prefs.mix_media,
            |l| self.lane_locked(l),
            &self.prefs.linkage_kinds,
        ) {
            Ok(cmd) => self.apply_making(cmd),
            Err(message) => {
                self.notify(message, true);
                None
            }
        }
    }
    pub(super) fn ripple_locked(&self, cmd: &Command) -> bool {
        fn ripples(cmd: &Command) -> bool {
            match cmd {
                Command::RemoveClips { ripple: true, .. }
                | Command::RemoveRange { ripple: true, .. }
                | Command::TrimClip { ripple: true, .. }
                | Command::AddClip { ripple: true, .. }
                | Command::AddClipRange { ripple: true, .. }
                | Command::AddClipsInSequence { ripple: true, .. }
                | Command::SetClipSpeed { ripple: true, .. } => true,
                Command::Batch { commands } => commands.iter().any(ripples),
                _ => false,
            }
        }
        if !ripples(cmd) {
            return false;
        }
        if !v::lanes(&self.document)
            .into_iter()
            .any(|l| self.lane_locked(l))
        {
            return false;
        }
        made(&self.document, cmd)
            .is_ok_and(|(next, _)| !protected(&self.document, &next, |l| self.lane_locked(l)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use v::bench::Bench;
    fn drag(id: ItemId, lane: LaneId, at: f64) -> ClipMove {
        ClipMove {
            item: id,
            lane: Some(lane),
            start: v::tick(at),
        }
    }
    #[test]
    fn storyboard_reorders_in_both_directions_and_extracts() {
        let mut b = Bench::new();
        let l = b.main_lane();
        let top = v::lanes(&b.document)[1];
        let m = b.add_media("a.mp4", model::MediaKind::Video, 3.);
        let [a, x, c, e] = [0., 3., 6., 9.].map(|t| b.add_clip(m, l, t));
        for (id, at, order) in [
            (x, 9.1, [a, c, x, e]),
            (e, 3.2, [a, e, x, c]),
            (a, 14., [x, c, e, a]),
            (c, 0., [c, a, x, e]),
        ] {
            let cmd = storyboard(&b.document, l, l, vec![drag(id, l, at)], at, true, |_| {
                false
            })
            .unwrap();
            let (after, _) = made(&b.document, &cmd).unwrap();
            assert_eq!(
                v::on_lane(&after, l)
                    .map(|(i, c)| (i, v::start_s(c)))
                    .collect::<Vec<_>>(),
                order.into_iter().zip([0., 3., 6., 9.]).collect::<Vec<_>>()
            );
        }
        let cmd = storyboard(
            &b.document,
            l,
            top,
            vec![drag(x, top, 2.)],
            2.,
            true,
            |_| false,
        )
        .unwrap();
        let (after, _) = made(&b.document, &cmd).unwrap();
        assert_eq!(v::item(&after, x).unwrap().lane, top);
        assert_eq!(v::start_s(v::item(&after, c).unwrap()), 3.);
        assert!(
            storyboard(&b.document, l, top, vec![drag(x, top, 2.)], 2., true, |t| t
                == top)
            .is_err()
        );
        let cmd = storyboard(&after, l, l, vec![drag(x, l, 0.)], 0., true, |_| false).unwrap();
        let (back, _) = made(&after, &cmd).unwrap();
        assert_eq!(
            v::on_lane(&back, l).map(|(i, _)| i).collect::<Vec<_>>(),
            [x, a, c, e]
        );
    }
    #[test]
    fn storyboard_off_overwrites_only_the_destination() {
        let (mut b, l, m) = setup();
        let x = b.add_clip(m, l, 22.);
        let cmd = storyboard(&b.document, l, l, vec![drag(x, l, 4.)], 5., false, |_| {
            false
        })
        .unwrap();
        let (after, _) = made(&b.document, &cmd).unwrap();
        assert_eq!(
            spans(&after, l),
            vec![(0., 4., 0.), (4., 3., 0.), (7., 3., 7.), (12., 10., 0.)]
        );
        assert_eq!(v::start_s(v::item(&after, x).unwrap()), 4.);
    }
    #[test]
    fn storyboard_group_preserves_order_and_respects_locked_overlays() {
        let mut b = Bench::new();
        let l = b.main_lane();
        let top = v::lanes(&b.document)[1];
        let m = b.add_media("a.mp4", model::MediaKind::Video, 3.);
        let [a, x, c, e] = [0., 3., 6., 9.].map(|t| b.add_clip(m, l, t));
        let overlay = b.add_clip(m, top, 3.5);
        for locked in [true, false] {
            let cmd = storyboard(
                &b.document,
                l,
                l,
                vec![drag(c, l, 12.), drag(x, l, 9.)],
                13.,
                true,
                |t| locked && t == top,
            )
            .unwrap();
            let (after, _) = made(&b.document, &cmd).unwrap();
            assert_eq!(
                v::on_lane(&after, l).map(|(id, _)| id).collect::<Vec<_>>(),
                [a, e, x, c]
            );
            assert_eq!(
                v::start_s(v::item(&after, overlay).unwrap()),
                if locked { 3.5 } else { 6.5 }
            );
        }
        assert!(matches!(
            storyboard(&b.document, l, l, vec![drag(x, l, 3.)], 4., true, |_| false),
            Err("")
        ));
    }
    #[test]
    fn detached_video_can_return_to_main_without_dragging_its_sound() {
        let mut b = Bench::new();
        let main = b.main_lane();
        let upper = v::lanes(&b.document)[2];
        let src = b.add_media("shot.mp4", model::MediaKind::Video, 3.);
        b.add_clip(src, main, 0.);
        let video = b.add_clip(src, upper, 1.);
        let sound = b
            .apply(&Command::DetachAudio { item: video })
            .created
            .unwrap()
            .typed::<ItemId>()
            .unwrap();
        let audio = v::item(&b.document, sound).unwrap();
        for magnetic in [true, false] {
            let cmd = storyboard(
                &b.document,
                main,
                main,
                vec![drag(video, main, 3.)],
                4.,
                magnetic,
                |_| false,
            )
            .unwrap();
            let (after, _) = made(&b.document, &cmd).unwrap();
            let picture = v::item(&after, video).unwrap();
            assert!(picture.sound.muted);
            assert_eq!(picture.lane, main);
            assert_eq!(picture.start, v::tick(3.));
            assert_eq!(v::item(&after, sound), Some(audio));
        }
    }

    #[test]
    fn sound_drop_before_detached_audio_preserves_gap_unless_inserting() {
        let mut b = Bench::new();
        let main = b.main_lane();
        let src = b.add_media("video.mp4", model::MediaKind::Video, 3.);
        let video = b.add_clip(src, main, 5.);
        let sound = b
            .apply(&Command::DetachAudio { item: video })
            .created
            .unwrap()
            .typed::<ItemId>()
            .unwrap();
        let audio = v::item(&b.document, sound).unwrap();
        for (mode, expected) in [(Placement::Auto, 5.), (Placement::Insert, 8.)] {
            let cmd = placement(
                &b.document,
                audio.lane,
                Tick::ZERO,
                vec![src],
                mode,
                false,
                |_| false,
            )
            .unwrap();
            let (after, _) = made(&b.document, &cmd).unwrap();
            let old = v::item(&after, sound).unwrap();
            assert_eq!(old.start, v::tick(expected));
            assert_eq!(old.link, audio.link);
            assert_eq!(v::item(&after, video), v::item(&b.document, video));
            assert_eq!(v::on_lane(&after, audio.lane).count(), 2);
        }
    }
    #[test]
    fn bin_video_on_audio_lane_has_no_picture_or_link() {
        let mut b = Bench::new();
        let main = b.main_lane();
        let audio = v::lanes(&b.document)[1];
        let file = b.add_media("av.mp4", model::MediaKind::Video, 3.);
        let voice = b.add_media("sound.wav", model::MediaKind::Audio, 10.);
        b.add_clip(file, main, 0.);
        b.add_clip(voice, audio, 0.);
        for mode in [Placement::Auto, Placement::Insert, Placement::Overwrite] {
            let cmd = placement(
                &b.document,
                audio,
                v::tick(2.),
                vec![file, file],
                mode,
                false,
                |_| false,
            )
            .unwrap();
            let (after, _) = made(&b.document, &cmd).unwrap();
            assert!(v::on_lane(&b.document, main).eq(v::on_lane(&after, main)));
            let cuts: Vec<_> = v::on_lane(&after, audio)
                .filter(|(_, c)| v::media_id(c) == Some(file))
                .collect();
            assert_eq!(cuts.len(), 2);
            assert!(
                cuts.iter()
                    .all(|(_, c)| v::kind(&after, c) == Kind::Audio && c.link.is_none())
            );
            assert_eq!(
                v::lane_end(&after, audio),
                v::tick(if mode == Placement::Overwrite {
                    10.
                } else {
                    16.
                })
            );
        }
        let mut silent = v::media(&b.document, file).unwrap().clone();
        silent.path = "silent-video.mp4".into();
        silent.has_sound = false;
        let id = b
            .apply(&Command::AddMedia { media: silent })
            .created
            .unwrap()
            .typed::<MediaId>()
            .unwrap();
        assert!(
            placement(
                &b.document,
                audio,
                Tick::ZERO,
                vec![id],
                Placement::Overwrite,
                false,
                |_| false
            )
            .is_err()
        );
        assert!(
            placement(
                &b.document,
                audio,
                Tick::ZERO,
                vec![file],
                Placement::Auto,
                false,
                |l| l == audio
            )
            .is_err()
        );
    }

    fn setup() -> (Bench, LaneId, MediaId) {
        let mut b = Bench::new();
        let lane = b.main_lane();
        let src = b.add_media("old.mp4", model::MediaKind::Video, 10.);
        let new = b.add_media("new.mp4", model::MediaKind::Video, 3.);
        b.add_clip(src, lane, 0.);
        b.add_clip(src, lane, 12.);
        (b, lane, new)
    }
    fn spans(d: &Doc, l: LaneId) -> Vec<(f64, f64, f64)> {
        v::on_lane(d, l)
            .map(|(_, c)| (v::start_s(c), v::len_s(c), v::in_point_s(c)))
            .collect()
    }
    #[test]
    fn insert_splits_and_preserves_gap() {
        let (b, l, m) = setup();
        let cmd = placement(
            &b.document,
            l,
            v::tick(4.),
            vec![m],
            Placement::Insert,
            false,
            |_| false,
        )
        .unwrap();
        let (after, _) = made(&b.document, &cmd).unwrap();
        assert_eq!(
            spans(&after, l),
            vec![(0., 4., 0.), (4., 3., 0.), (7., 6., 4.), (15., 10., 0.)]
        );
        assert_eq!(spans(&b.document, l).len(), 2);
    }
    #[test]
    fn overwrite_only_intersection() {
        let (b, l, m) = setup();
        for (at, expected) in [
            (
                4.,
                vec![(0., 4., 0.), (4., 3., 0.), (7., 3., 7.), (12., 10., 0.)],
            ),
            (9., vec![(0., 9., 0.), (9., 3., 0.), (12., 10., 0.)]),
        ] {
            let cmd = placement(
                &b.document,
                l,
                v::tick(at),
                vec![m],
                Placement::Overwrite,
                false,
                |_| false,
            )
            .unwrap();
            assert_eq!(spans(&made(&b.document, &cmd).unwrap().0, l), expected);
        }
        let cmd = placement(
            &b.document,
            l,
            v::tick(8.),
            vec![m, m],
            Placement::Overwrite,
            false,
            |_| false,
        )
        .unwrap();
        assert_eq!(
            spans(&made(&b.document, &cmd).unwrap().0, l),
            vec![(0., 8., 0.), (8., 3., 0.), (11., 3., 0.), (14., 8., 2.)]
        );
    }
    #[test]
    fn overwrite_never_removes_an_upper_transition() {
        let (mut b, l, m) = setup();
        let upper = v::lanes(&b.document)[1];
        b.apply(&Command::AddTransitionClip {
            start: v::tick(5.),
            len: Some(v::len(1.)),
            package: "dissolve".into(),
            name: "fade".into(),
            lane: Some(upper),
        });
        assert_eq!(v::on_lane(&b.document, upper).count(), 1);
        if let Ok(cmd) = placement(
            &b.document,
            l,
            v::tick(4.),
            vec![m],
            Placement::Overwrite,
            false,
            |_| false,
        ) {
            let (after, _) = made(&b.document, &cmd).unwrap();
            assert!(v::on_lane(&b.document, upper).eq(v::on_lane(&after, upper)));
        }
        assert_eq!(v::on_lane(&b.document, upper).count(), 1);
    }

    #[test]
    fn batch_undo_and_reopen() {
        use concat_host::{projects, session::Session};
        let temp = std::env::temp_dir();
        let name = format!(
            "concat-r2-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let info = projects::create(
            temp.to_str().unwrap(),
            &name,
            320,
            180,
            25,
            1,
            [0, 0, 0, 255],
        )
        .unwrap();
        let mut s = Session::open_info(&info).unwrap();
        let (b, _, _) = setup();
        let mut ids = vec![];
        for (_, m) in v::bin(&b.document) {
            ids.push(
                s.apply(&Command::AddMedia { media: m.clone() })
                    .unwrap()
                    .applied
                    .created
                    .unwrap()
                    .typed::<MediaId>()
                    .unwrap(),
            );
        }
        let lane = v::lanes(&s.document())[0];
        for start in [0., 12.] {
            s.apply(&Command::AddClip {
                media: ids[0],
                lane,
                start: v::tick(start),
                ripple: false,
            })
            .unwrap();
        }
        let before = spans(&s.document(), lane);
        let first = v::on_lane(&s.document(), lane).next().unwrap().0;
        for magnetic in [true, false] {
            let cmd = storyboard(
                &s.document(),
                lane,
                lane,
                vec![drag(first, lane, 14.)],
                19.,
                magnetic,
                |_| false,
            )
            .unwrap();
            s.apply(&cmd).unwrap();
            let edited = spans(&s.document(), lane);
            assert_ne!(edited, before);
            s.undo().unwrap();
            assert_eq!(spans(&s.document(), lane), before);
            s.redo().unwrap();
            assert_eq!(spans(&s.document(), lane), edited);
            s.undo().unwrap();
        }
        for mode in [Placement::Insert, Placement::Overwrite] {
            let cmd = placement(
                &s.document(),
                lane,
                v::tick(4.),
                vec![ids[1]],
                mode,
                false,
                |_| false,
            )
            .unwrap();
            s.apply(&cmd).unwrap();
            let edited = spans(&s.document(), lane);
            assert_ne!(edited, before);
            s.undo().unwrap();
            assert_eq!(spans(&s.document(), lane), before);
            s.redo().unwrap();
            assert_eq!(spans(&s.document(), lane), edited);
            s.undo().unwrap();
        }
        s.apply(&close_gaps(&s.document(), |_| false).unwrap())
            .unwrap();
        let closed = spans(&s.document(), lane);
        assert_eq!(closed[1].0, 10.);
        s.undo().unwrap();
        assert_eq!(spans(&s.document(), lane), before);
        s.redo().unwrap();
        s.save(None).unwrap();
        drop(s);
        let reopened = Session::open_info(&projects::open(&info.path).unwrap()).unwrap();
        assert_eq!(spans(&reopened.document(), lane), closed);
        drop(reopened);
        let dir = std::path::Path::new(&info.path);
        assert_eq!(dir.parent(), Some(temp.as_path()));
        assert_eq!(dir.file_name().unwrap(), name.as_str());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn subframe_precision_survives_preview_round_trip() {
        let mut b = Bench::new();
        let lane = b.main_lane();
        let file = b.add_media("edge.mp4", model::MediaKind::Video, 10.12);
        b.add_clip(file, lane, 0.);
        let end = v::lane_end(&b.document, lane);
        let shown = v::tick(f64::from(v::secs(end) as f32));
        assert_ne!(shown, end);
        assert_eq!(exact_edge(&b.document, lane, shown), end);
    }
    #[test]
    fn main_magnet_and_locked_tracks() {
        let (mut b, l, m) = setup();
        let other = v::lanes(&b.document)[1];
        b.add_clip(m, other, 15.);
        let d = &b.document;
        assert_eq!(magnet(d, l, v::tick(11.)), v::tick(10.));
        assert_eq!(magnet(d, l, v::tick(6.)), v::tick(6.));
        assert_eq!(magnet(d, l, v::tick(35.)), v::tick(22.));
        assert!(
            placement(d, l, v::tick(2.), vec![m], Placement::Insert, false, |x| x
                == l)
            .is_err()
        );
        assert!(close_gaps(d, |x| x == l).is_err());
        let (after, _) = made(d, &close_gaps(d, |x| x == other).unwrap()).unwrap();
        assert_eq!(spans(&after, l)[1].0, 10.);
        assert_eq!(spans(&after, other), spans(d, other));
        let (linked, _) = made(d, &close_gaps(d, |_| false).unwrap()).unwrap();
        assert_eq!(spans(&linked, other)[0].0, 13.);
    }
}
