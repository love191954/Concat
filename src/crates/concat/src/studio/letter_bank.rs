// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use crate::doc_view as v;
use concat_doc::file::{read_text_motion, write_text_motion};

fn plan(
    d: &Doc,
    ids: &[ItemId],
    whole: bool,
    animator: Option<model::TextAnimator>,
    motion: model::Motion,
    locked: impl Fn(LaneId) -> bool,
) -> Result<Vec<Command>, &'static str> {
    let mut targets = Vec::new();
    let mut lane = None;
    for &id in ids {
        let item = v::item(d, id).ok_or("请重新选择字幕")?;
        if v::title(item).is_none() {
            continue;
        }
        if locked(item.lane) {
            return Err("文字轨道已锁定");
        }
        if whole && lane.is_some_and(|l| l != item.lane) {
            return Err("整轨应用时请只选择一条文字轨道");
        }
        lane = Some(item.lane);
        targets.push(id);
    }
    let lane = lane.ok_or("请先选中文字或字幕")?;
    if whole {
        targets = v::on_lane(d, lane)
            .filter_map(|(id, c)| v::title(c).map(|_| id))
            .collect();
    }
    let mut commands = Vec::new();
    for id in targets {
        let item = v::item(d, id).ok_or("找不到字幕")?;
        let title = v::title(item).ok_or("找不到文字")?;
        let mut next = motion.clone();
        for edge in [&mut next.enter, &mut next.exit].into_iter().flatten() {
            if v::len_secs(edge.len) > v::len_secs(item.len) {
                edge.len = item.len;
            }
        }
        if title.animator == animator && item.picture.motion == next {
            continue;
        }
        let mut replacement = title.clone();
        replacement.animator = animator.clone();
        commands.push(Command::UpdateClip {
            item: id,
            patch: ItemPatch {
                title: Some(replacement),
                motion: Some(next),
                ..Default::default()
            },
        });
    }
    if commands.is_empty() {
        return Err("所选文字已使用此组合");
    }
    Ok(commands)
}

impl Studio {
    pub(crate) fn letter_action(
        &mut self,
        action: &str,
        index: i32,
        name: &str,
    ) -> Result<(), &'static str> {
        let i = index as usize;
        if action == "selection" || action == "lane" {
            let (_, a, m) = self.prefs.letter_bank.get(i).ok_or("请选择组合")?;
            let (anim, motion) = read_text_motion(a, m).ok_or("无法读取此动画组合")?;
            let commands = plan(
                self.committed(),
                &self.selected_ids(),
                action == "lane",
                anim,
                motion,
                |l| self.lane_locked(l),
            )?;
            let count = commands.len();
            let token = self.toast.token;
            self.apply(Command::Batch { commands });
            if self.toast.token == token {
                self.notify(
                    &format!("已更新 {count} 条文字动画，可按 Ctrl+Z 撤销"),
                    false,
                );
            }
            return Ok(());
        }
        let old = (
            self.prefs.letter_stars.clone(),
            self.prefs.letter_bank.clone(),
        );
        match action {
            "star" if i < 13 => {
                let stars = &mut self.prefs.letter_stars;
                if stars.contains(&index) {
                    stars.retain(|x| *x != index)
                } else {
                    stars.push(index)
                }
            }
            "save" | "update" => {
                let name = name.trim();
                if action == "update" && self.prefs.letter_bank.get(i).is_none_or(|p| p.0 != name) {
                    return Err("请重新选择组合");
                }
                if name.is_empty() || name.chars().count() > 32 {
                    return Err("请输入 1 至 32 个字的组合名称");
                }
                if action == "save" && self.prefs.letter_bank.iter().any(|p| p.0 == name) {
                    return Err("组合已存在，请更换名称");
                }
                let ids = self.selected_ids();
                let [id] = ids.as_slice() else {
                    return Err("保存时请只选择一条字幕或文字");
                };
                let item = v::item(self.committed(), *id).ok_or("找不到片段")?;
                let title = v::title(item).ok_or("请选择文字或字幕")?;
                if title.animator.is_none() && item.picture.motion == model::Motion::default() {
                    return Err("请先设置动画");
                }
                let (a, m) = write_text_motion(&title.animator, &item.picture.motion);
                if action == "update" {
                    self.prefs.letter_bank[i] = (name.into(), a, m)
                } else {
                    self.prefs.letter_bank.insert(0, (name.into(), a, m));
                }
            }
            "delete" if self.prefs.letter_bank.get(i).is_some_and(|p| p.0 == name) => {
                self.prefs.letter_bank.remove(i);
            }
            _ => return Err("请重新选择组合"),
        }
        if !self.prefs.save_checked(&self.host.dirs) {
            (self.prefs.letter_stars, self.prefs.letter_bank) = old;
            return Err("动画设置保存失败，请检查配置目录");
        }
        if action == "save" || action == "update" {
            self.notify("已保存到我的动画组合", false);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn saved_motion_roundtrip_and_scope() {
        let mut b = v::bench::Bench::new();
        b.apply(&super::super::caption_style::tests::captions());
        let id = v::items(b.doc())[0].0;
        let anim = Some(model::TextAnimator {
            curve: 4,
            ..Default::default()
        });
        let motion = model::Motion {
            exit: Some(model::Move {
                name: "fade".into(),
                len: v::len(5.),
            }),
            ..Default::default()
        };
        let (a, m) = write_text_motion(&anim, &motion);
        assert_eq!(
            read_text_motion(&a, &m),
            Some((anim.clone(), motion.clone()))
        );
        assert!(read_text_motion("?", &m).is_none());
        let make = |whole, locked| {
            plan(b.doc(), &[id], whole, anim.clone(), motion.clone(), |_| {
                locked
            })
        };
        assert!(make(true, true).is_err());
        assert_eq!(make(false, false).unwrap().len(), 1);
        let commands = make(true, false).unwrap();
        assert_eq!(commands.len(), 2);
        let (out, _) =
            concat_doc::commands::made(&b.document, &Command::Batch { commands }).unwrap();
        for (id, item) in v::items(&out) {
            let old = v::title(v::item(b.doc(), id).unwrap()).unwrap();
            let mut expected = old.clone();
            expected.animator = anim.clone();
            assert_eq!(v::title(item), Some(&expected));
            assert_eq!(item.picture.motion.exit.as_ref().unwrap().len, item.len);
        }
    }
}
