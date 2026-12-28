// SPDX-License-Identifier: AGPL-3.0-or-later
//! Clip-bound transitions: never guess a different cut from the playhead.
use super::*;
use crate::doc_view as v;
use concat_doc::model::CutIn;

const CUTS: &[&str] = &[
    "concat.dissolve",
    "concat.blur-dissolve",
    "concat.zoom-transition",
    "concat.zoom-blur-transition",
    "concat.push",
    "concat.slide",
    "concat.linear-wipe",
    "concat.luma-wipe",
    "concat.clock-wipe",
    "concat.rgb-split-wipe",
    "concat.light-leak-transition",
    "concat.flash-transition",
    "concat.glitch-transition",
    "concat.shape-wipe",
    "concat.whip-pan",
];

fn plan(
    doc: &Doc,
    selected: &[ItemId],
    index: i32,
    seconds: f64,
    locked: impl Fn(LaneId) -> bool,
) -> Result<Vec<Command>, &'static str> {
    if !seconds.is_finite() || !(0.05..=5.).contains(&seconds) {
        return Err("转场时长应在 0.05 至 5 秒之间");
    }
    let package = if index == -1 {
        None
    } else {
        let id = *CUTS.get(index as usize).ok_or("请选择转场")?;
        Catalogue::builtin().get(id).ok_or("当前版本缺少该转场")?;
        Some(id)
    };
    let mut picked = Vec::new();
    for &id in selected {
        let item = v::item(doc, id).ok_or("请重新选择素材")?;
        if !matches!(v::kind(doc, item), Kind::Video | Kind::Image) {
            return Err("转场仅支持视频与图片");
        }
        picked.push((id, item));
    }
    picked.sort_by_key(|(_, c)| c.start);
    let lane = picked.first().ok_or("请选择同轨相邻素材")?.1.lane;
    if locked(lane) {
        return Err("轨道已锁定");
    }
    if picked.iter().any(|(_, c)| c.lane != lane) {
        return Err("所选素材必须在同一轨道");
    }
    let frame = 1. / v::rate(doc).max(1.);
    if picked.len() == 1 && package.is_some() {
        let start = v::start_s(picked[0].1);
        let prev = v::on_lane(doc, lane)
            .find(|(id, c)| {
                *id != picked[0].0
                    && matches!(v::kind(doc, c), Kind::Video | Kind::Image)
                    && (v::end_s(c) - start).abs() < frame / 2.
            })
            .ok_or("所选素材前没有相邻画面")?;
        picked.insert(0, prev);
    }
    let mut commands = Vec::new();
    for i in usize::from(picked.len() > 1)..picked.len() {
        let (id, c) = picked[i];
        let mut limit = v::len_s(c);
        if i > 0 {
            let prev = picked[i - 1].1;
            if (v::end_s(prev) - v::start_s(c)).abs() >= frame / 2. {
                return Err("素材间有空隙或重叠，请选择连续片段");
            }
            limit = limit.min(v::len_s(prev));
        }
        if package.is_some() && limit < frame {
            return Err("素材不足一帧");
        }
        if package.is_none() && c.cut_in.is_none() {
            continue;
        }
        let cut = package.map(|name| CutIn {
            effect: v::new_effect(name),
            len: v::len(seconds.max(frame).min(limit)),
        });
        commands.push(Command::UpdateClip {
            item: id,
            patch: ItemPatch {
                cut_in: Some(cut),
                ..Default::default()
            },
        });
    }
    if commands.is_empty() {
        return Err("这些切点没有绑定转场");
    }
    Ok(commands)
}

impl Studio {
    /// Preview a packaged transition on the selected cut in the monitor,
    /// looping over the cut, without editing the document.
    pub(crate) fn preview_cuts(&mut self, index: i32, seconds: f32) {
        if index < 0 {
            self.notify(&t("composer.pickCutFirst"), true);
            return;
        }
        self.flush_commit();
        let ids = self.selected_ids();
        match plan(self.committed(), &ids, index, f64::from(seconds), |l| {
            self.lane_locked(l)
        }) {
            Ok(commands) => {
                let mut ordered: Vec<(String, &Item)> = ids
                    .iter()
                    .filter_map(|id| {
                        doc_view::item(self.committed(), *id).map(|item| (id.to_string(), item))
                    })
                    .collect();
                ordered.sort_by_key(|(_, clip)| clip.start);
                let Some((target_id, target)) = ordered
                    .get(usize::from(ordered.len() > 1))
                    .or_else(|| ordered.first())
                    .cloned()
                else {
                    self.notify(&t("composer.pickCutFirst"), true);
                    return;
                };
                let start = doc_view::start_s(target);
                let clip_len = doc_view::len_s(target).min(doc_view::len_s(ordered[0].1));
                let span = f64::from(seconds).max(0.05).min(clip_len).min(5.0);
                let from = (start - span / 2.0).max(0.0) as f32;
                let to = (start + span / 2.0) as f32;
                let index = 3000 + index.max(0) as usize;
                if self.start_scratch_trial(target_id, index, commands, from, to) {
                    self.notify(&t("composer.previewing"), false);
                }
            }
            Err(reason) => self.notify(reason, true),
        }
    }

    pub(crate) fn composer_cuts(&mut self, index: i32, seconds: f32) {
        match plan(
            self.committed(),
            &self.selected_ids(),
            index,
            f64::from(seconds),
            |l| self.lane_locked(l),
        ) {
            Ok(commands) => {
                let n = commands.len();
                let token = self.toast.token;
                self.apply(Command::Batch { commands });
                if self.toast.token == token {
                    self.notify(&format!("已更新 {n} 个切点，可按 Ctrl+Z 撤销"), false);
                }
            }
            Err(reason) => self.notify(reason, true),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn adjacent_cuts_validate_all_and_render_on_incoming_clips() {
        let mut b = v::bench::Bench::new();
        let lane = b.main_lane();
        let m = b.add_media("shot.mp4", model::MediaKind::Video, 2.);
        let a = b.add_clip(m, lane, 0.);
        let z = b.add_clip(m, lane, 2.);
        let last = b.add_clip(m, lane, 4.);
        let gap = b.add_clip(m, lane, 9.);
        assert!(plan(b.doc(), &[a], 0, 0.5, |_| false).is_err());
        assert!(plan(b.doc(), &[a, z, gap], 0, 0.5, |_| false).is_err());
        assert!(plan(b.doc(), &[a, z], 0, 0.5, |_| true).is_err());
        assert_eq!(plan(b.doc(), &[z], 0, 0.5, |_| false).unwrap().len(), 1);
        for (index, name) in CUTS.iter().enumerate() {
            let commands = plan(b.doc(), &[last, z, a], index as i32, 4., |_| false).unwrap();
            assert_eq!(commands.len(), 2);
            let (out, _) =
                concat_doc::commands::made(&b.document, &Command::Batch { commands }).unwrap();
            let flat = v::flattened(&out, None);
            assert_eq!(
                flat.iter()
                    .filter(|c| c
                        .transition
                        .as_ref()
                        .is_some_and(|t| t.kind == *name && t.duration == 2.))
                    .count(),
                2
            );
            assert_eq!(
                plan(&out, &[a, z, last], -1, 0.5, |_| false).unwrap().len(),
                2
            );
            assert!(v::item(&out, a).unwrap().cut_in.is_none());
        }
    }
}
