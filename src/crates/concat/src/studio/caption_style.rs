// SPDX-License-Identifier: AGPL-3.0-or-later
//! Apply a reusable look without copying the source caption's words or geometry.
use super::*;
use crate::doc_view as v;

fn restyle(old: &Title, style: &Title) -> Title {
    Title {
        content: old.content.clone(),
        runs: old.runs.clone(),
        words: old.words.clone(),
        word_looks: old.word_looks.clone(),
        align: old.align.clone(),
        max_width: old.max_width,
        max_height: old.max_height,
        ..style.clone()
    }
}

pub(super) fn plan(
    d: &Doc,
    selected: &[ItemId],
    style: &Title,
    whole: bool,
    locked: impl Fn(LaneId) -> bool,
) -> Result<(Vec<Command>, usize), &'static str> {
    let mut ids = Vec::new();
    let mut lanes = std::collections::HashSet::new();
    for &id in selected {
        let Some(item) = v::item(d, id) else {
            return Err("请重新选择字幕");
        };
        if v::title(item).is_none() {
            continue;
        }
        if locked(item.lane) {
            return Err("选中的文字轨道已锁定，请先解锁");
        }
        lanes.insert(item.lane);
        ids.push(id);
    }
    if ids.is_empty() {
        return Err("请先在时间线上选中文字或字幕");
    }
    let mut commands = Vec::new();
    let mut lane_style = None;
    if whole {
        if lanes.len() != 1 {
            return Err("整轨套用时，请只选择一条轨道上的字幕");
        }
        let Some(lane) = lanes.iter().next().copied() else {
            return Err("整轨套用时，请只选择一条轨道上的字幕");
        };
        ids = v::on_lane(d, lane)
            .filter_map(|(id, c)| v::title(c).map(|_| id))
            .collect();
        // Change the default only on a caption lane. Regular titles stay independent.
        if let Some(old) = v::lane(d, lane).and_then(|l| l.captions.as_ref()) {
            let next = model::CaptionLook::of(&restyle(&old.title, style), old.offset_y);
            if *old != next {
                commands.push(Command::SetCaptionLook {
                    lane,
                    look: Some(next.clone()),
                });
                lane_style = Some(next);
            }
        }
    }
    let mut changed = 0;
    for id in ids {
        let old = v::item(d, id).and_then(v::title).ok_or("找不到字幕")?;
        let next = restyle(old, style);
        if *old != next {
            changed += 1
        }
        // SetCaptionLook has already restyled this lane. Restore per-clip
        // text boxes and word animation only where they differ.
        let needs_patch = match &lane_style {
            Some(look) => {
                look.title_for(old.content.clone(), old.runs.clone(), old.words.clone()) != next
            }
            None => *old != next,
        };
        if needs_patch {
            commands.push(Command::UpdateClip {
                item: id,
                patch: ItemPatch {
                    title: Some(next),
                    ..Default::default()
                },
            });
        }
    }
    if commands.is_empty() {
        return Err("所选字幕已经是这个样式");
    }
    Ok((commands, changed))
}

impl Studio {
    pub(crate) fn apply_saved_style(
        &mut self,
        style: Title,
        whole: bool,
    ) -> Result<(), &'static str> {
        let (mut commands, n) = plan(self.committed(), &self.selected_ids(), &style, whole, |l| {
            self.lane_locked(l)
        })?;
        let family = style.font_family.trim().trim_matches('"');
        if !self.doc().fonts.iter().any(|f| f.family == family)
            && let Some((name, path)) = self.installed_fonts.iter().find(|(name, _)| name == family)
        {
            commands.insert(
                0,
                Command::AddFont {
                    family: name.clone(),
                    path: path.clone(),
                },
            );
        }
        if self.session.is_none() {
            return Err("请先打开工程");
        }
        let token = self.toast.token;
        self.apply(Command::Batch { commands });
        if self.toast.token == token {
            if n == 0 {
                self.notify("已更新本轨新字幕的默认样式", false)
            } else {
                self.notify(&format!("已更新 {n} 条文字样式，可按 Ctrl+Z 撤销"), false)
            }
        }
        Ok(())
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use concat_doc::commands::{Cue, made};
    pub(in crate::studio) fn captions() -> Command {
        Command::PlaceCaptions {
            lane: None,
            look: model::CaptionLook::default(),
            cues: ["今天的故事", "第二段字幕"]
                .into_iter()
                .enumerate()
                .map(|(i, s)| Cue {
                    start: v::tick(i as f64 * 2.),
                    len: v::len(1.8),
                    words: s.into(),
                    times: vec![model::TimedWord {
                        start: 0.,
                        end: 0.4,
                        from: 0,
                        to: 1,
                        keyword: true,
                    }],
                    heard: None,
                })
                .collect(),
        }
    }
    fn styled() -> Title {
        Title {
            content: "不应替换".into(),
            color: model::Color::rgb(255, 198, 40),
            font_size: 0.055,
            shadow: true,
            shadow_style: Some(model::ShapeShadow {
                color: model::Color::BLACK,
                angle: 170.,
                distance: 0.3,
                blur: 0.12,
            }),
            glow: Some(model::ShapeShadow {
                color: model::Color::WHITE,
                angle: 0.,
                distance: 0.,
                blur: 0.25,
            }),
            stroke_width: 0.02,
            plate: Some(model::Color::BLACK),
            ..Title::default()
        }
    }
    #[test]
    fn keep_words_geometry_and_emphasis() {
        let mut old = Title {
            content: "保留原文".into(),
            max_width: 0.72,
            max_height: 0.3,
            ..Default::default()
        };
        old.runs.push(model::TextRun {
            start: 0,
            end: 2,
            italic: Some(true),
            ..Default::default()
        });
        old.word_looks = Some(Box::default());
        let new = restyle(&old, &styled());
        assert_eq!(new.content, old.content);
        assert_eq!(new.runs, old.runs);
        assert_eq!(new.word_looks, old.word_looks);
        assert_eq!((new.max_width, new.max_height), (0.72, 0.3));
        assert_eq!(new.plate, styled().plate);
        assert_eq!(new.stroke_width, styled().stroke_width);
    }
    #[test]
    fn preserve_anchor_for_selection_and_lane() {
        use model::TextAlign::*;
        for align in [Left, Center, Right] {
            let mut b = v::bench::Bench::new();
            b.apply(&captions());
            let id = v::items(b.doc())[0].0;
            let mut style = styled();
            style.align = align;
            for whole in [true, false] {
                let (commands, _) = plan(b.doc(), &[id], &style, whole, |_| false).unwrap();
                let (after, _) = made(&b.document, &Command::Batch { commands }).unwrap();
                for (key, old) in v::items(b.doc()) {
                    assert_eq!(
                        v::title(v::item(&after, key).unwrap()).unwrap().align,
                        v::title(old).unwrap().align
                    );
                }
            }
        }
    }
    #[test]
    fn selection_lock_and_multi_lane_scope() {
        let mut b = v::bench::Bench::new();
        b.apply(&captions());
        let first: Vec<_> = v::items(b.doc()).into_iter().map(|(id, _)| id).collect();
        assert_eq!(first.len(), 2);
        let lane = v::item(b.doc(), first[0]).unwrap().lane;
        let other = b
            .apply(&Command::AddTextClip {
                lane: Some(b.main_lane()),
                start: Tick::ZERO,
                len: None,
                above: true,
                offset_y: None,
                title: None,
            })
            .created
            .unwrap()
            .typed::<ItemId>()
            .unwrap();
        let sel = [first[0], other];
        assert!(plan(b.doc(), &sel, &styled(), true, |_| false).is_err());
        assert!(plan(b.doc(), &sel, &styled(), false, |l| l == lane).is_err());
        assert!(plan(b.doc(), &[], &styled(), false, |_| false).is_err());
        let (commands, n) = plan(b.doc(), &sel, &styled(), false, |_| false).unwrap();
        assert_eq!(n, 2);
        let (after, _) = made(&b.document, &Command::Batch { commands }).unwrap();
        assert_eq!(v::item(&after, first[1]), v::item(b.doc(), first[1]));
        assert_eq!(v::lane(&after, lane), v::lane(b.doc(), lane));
        for id in sel {
            let old = v::item(b.doc(), id).unwrap();
            let new = v::item(&after, id).unwrap();
            assert_eq!(
                new.content,
                Content::Title(restyle(v::title(old).unwrap(), &styled()))
            );
        }
    }
    #[test]
    fn lane_style_undo_redo_and_reopen() {
        use concat_host::{projects, session::Session};
        let temp = std::env::temp_dir();
        let name = format!(
            "concat-caption-style-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let info = projects::create(
            temp.to_str().unwrap(),
            &name,
            360,
            640,
            30,
            1,
            [0, 0, 0, 255],
        )
        .unwrap();
        let mut s = Session::open_info(&info).unwrap();
        s.apply(&captions()).unwrap();
        let before = s.document();
        let (id, item) = v::items(&before)[0];
        let lane = item.lane;
        let (commands, n) = plan(&before, &[id], &styled(), true, |_| false).unwrap();
        assert_eq!(n, 2);
        s.apply(&Command::Batch { commands }).unwrap();
        let after = s.document();
        assert_eq!(
            v::lane(&after, lane)
                .unwrap()
                .captions
                .as_ref()
                .unwrap()
                .title
                .color,
            styled().color
        );
        for (id, old) in v::on_lane(&before, lane) {
            let mut expected = old.clone();
            expected.content = Content::Title(restyle(v::title(old).unwrap(), &styled()));
            assert_eq!(v::item(&after, id), Some(&expected));
        }
        s.undo().unwrap();
        assert!(v::on_lane(&s.document(), lane).eq(v::on_lane(&before, lane)));
        assert_eq!(v::lane(&s.document(), lane), v::lane(&before, lane));
        s.redo().unwrap();
        s.save(None).unwrap();
        drop(s);
        let reopened = Session::open_info(&projects::open(&info.path).unwrap()).unwrap();
        let doc = reopened.document();
        assert_eq!(v::items(&doc).len(), 2);
        assert!(
            v::items(&doc)
                .iter()
                .all(|(_, c)| v::title(c).unwrap().color == styled().color)
        );
        for (_, clip) in v::items(&doc) {
            let t = v::title(clip).unwrap();
            assert_eq!(t.shadow_style, styled().shadow_style);
            assert_eq!(t.glow, styled().glow);
        }
        drop(reopened);
        let dir = std::path::Path::new(&info.path);
        assert_eq!(dir.parent(), Some(temp.as_path()));
        assert_eq!(dir.file_name().unwrap(), name.as_str());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
