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
}
impl Row {
    pub(super) fn accepts(&self, role: Role) -> bool {
        if self.main {
            return role == Video;
        }
        self.role == Empty || self.role == role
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
                } else if role != next && !(role == Caption && next == Text) {
                    role = if role.audio() && next.audio() {
                        Audio
                    } else {
                        Mixed
                    };
                    if role == Mixed {
                        break;
                    }
                }
            }
            Row {
                id,
                role,
                main: false,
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
    rows.sort_by_key(|r| {
        if r.role.audio() {
            2
        } else if r.main {
            1
        } else {
            0
        }
    });
    rows
}
pub(crate) fn main_lane(d: &Doc) -> Option<LaneId> {
    rows(d).into_iter().find(|r| r.main).map(|r| r.id)
}

fn pick(rows: &[Row], role: Role, ok: impl Fn(LaneId) -> bool) -> Option<LaneId> {
    rows.iter()
        .rev()
        .filter(|r| r.accepts(role) && ok(r.id))
        .min_by_key(|r| {
            if r.main {
                0
            } else if r.role == role {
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
    mut cmd: Command,
    locked: impl Fn(LaneId) -> bool,
) -> Result<Command, &'static str> {
    let media_role = |id| {
        if v::media(d, id).is_some_and(|m| m.kind == model::MediaKind::Audio) {
            Audio
        } else {
            Video
        }
    };
    let length = |id| v::media(d, id).and_then(|m| m.length).unwrap_or(STILL_LEN);
    let (role, start, len) = match &cmd {
        Command::AddClipAtFirstFree { media, start } => {
            (media_role(*media), *start, length(*media))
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
        _ => return Ok(cmd),
    };
    let layout = rows(d);
    let mut create = None;
    let lane = if let Some(id) = pick(&layout, role, |id| {
        !locked(id) && v::is_free(d, id, start, len, &[])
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
        route(&self.document, cmd, |id| self.lane_locked(id))
    }
    pub(super) fn landing_row(&self, row: i32, kind: ClipKind) -> Option<i32> {
        let layout = rows(self.doc());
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
}
