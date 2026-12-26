// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! Smart finishing tools: audio ducking, automatic vertical reframing and
//! caption proofing. Each one compiles down to ordinary document commands, so
//! it is undoable, saved with the project, and available to Copilot too.

use super::*;

use std::num::NonZeroU32;
use std::path::PathBuf;

use concat_doc::commands::{CaptionEdit, KeyProperty};
use concat_doc::model::{Ease, Subject};
use concat_vision::MaskStore;

/// The reframing presets offered to people and to Copilot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReframeAspect {
    /// 1080 × 1920, short video.
    Vertical,
    /// 1080 × 1080, square feed.
    Square,
}

impl ReframeAspect {
    fn size(self) -> (u32, u32) {
        match self {
            ReframeAspect::Vertical => (1080, 1920),
            ReframeAspect::Square => (1080, 1080),
        }
    }

    fn label(self) -> &'static str {
        match self {
            ReframeAspect::Vertical => "9:16 竖屏",
            ReframeAspect::Square => "1:1 方形",
        }
    }
}

/// Merge overlapping or nearly touching timeline ranges.
fn merge_spans(mut spans: Vec<(i64, i64)>, join_gap: i64) -> Vec<(i64, i64)> {
    spans.retain(|(a, b)| *b > *a);
    spans.sort_unstable();
    let mut out: Vec<(i64, i64)> = Vec::new();
    for (a, b) in spans {
        if let Some(last) = out.last_mut() {
            if a <= last.1.saturating_add(join_gap) {
                last.1 = last.1.max(b);
                continue;
            }
        }
        out.push((a, b));
    }
    out
}

/// Is this clip something that carries sound worth ducking (music, a voice
/// track, or a video's own sound)?
fn audible(item: &Item) -> bool {
    if item.sound.muted {
        return false;
    }
    matches!(&item.content, Content::Media(_))
}

impl Studio {
    // ── audio ducking ──

    /// Lower the selected background music whenever other dialogue or sound
    /// is present. The envelope is written as ordinary volume keys on each
    /// target clip, in one undoable step.
    pub(crate) fn duck_audio(&mut self, focus: Option<ItemId>) {
        let doc = self.doc().clone();
        let sequence = doc_view::showing(&doc);
        let mut targets: Vec<ItemId> = self
            .selected_ids()
            .into_iter()
            .filter(|id| {
                doc_view::item(&doc, *id).is_some_and(|item| {
                    !self.lane_locked(item.lane)
                        && matches!(doc_view::kind(&doc, item), Kind::Audio | Kind::Video)
                })
            })
            .collect();
        if let Some(id) = focus {
            let in_selection = targets.contains(&id);
            if !in_selection {
                let ok = doc_view::item(&doc, id).is_some_and(|item| {
                    !self.lane_locked(item.lane)
                        && matches!(doc_view::kind(&doc, item), Kind::Audio | Kind::Video)
                });
                if ok {
                    targets = vec![id];
                }
            }
        }
        if targets.is_empty() {
            self.notify(
                "请先选中背景音乐（或需要避让人声的音频）再使用音频闪避",
                true,
            );
            return;
        }
        let Some(sequence) = sequence else {
            return;
        };
        let items = doc_view::items_of(&doc, sequence);
        // Anything that speaks, sings or makes sound besides the targets
        // tells the background music to step back. Captions also mark where
        // speech is happening when the voice track is not on the timeline.
        let mut triggers: Vec<(i64, i64)> = Vec::new();
        for (id, item) in &items {
            if targets.contains(id) {
                continue;
            }
            let trigger = audible(item)
                || doc_view::lane(&doc, item.lane).is_some_and(|lane| lane.captions.is_some());
            if trigger {
                triggers.push((item.start.get(), (item.start + item.len).get()));
            }
        }
        let gap = (0.08 * concat_doc::TICKS_PER_SECOND as f64) as i64;
        let speech = merge_spans(triggers, gap);
        if speech.is_empty() {
            self.notify("时间线上没有其他人声或声音片段可以作为闪避触发", true);
            return;
        }
        let amount = 0.65_f64;
        let attack = (0.25 * concat_doc::TICKS_PER_SECOND as f64) as i64;
        let release = (0.45 * concat_doc::TICKS_PER_SECOND as f64) as i64;
        let mut commands: Vec<Command> = Vec::new();
        let mut ducked = 0usize;
        for id in &targets {
            let Some(item) = doc_view::item(&doc, *id) else {
                continue;
            };
            let t0 = item.start.get();
            let t1 = (item.start + item.len).get();
            let base = if item.sound.volume.value > 0.0 {
                item.sound.volume.value
            } else {
                1.0
            };
            let quiet = base * (1.0 - amount);
            // Content tick for a timeline tick: clips play linearly at the
            // boundary of the envelope, which is all ducking needs.
            let content = |t: i64| item.offset.get() + (t - t0);
            let mut points: std::collections::BTreeMap<i64, f64> =
                std::collections::BTreeMap::new();
            points.insert(content(t0), base);
            points.insert(content(t1), base);
            let mut touched = false;
            for &(a, b) in &speech {
                if b <= t0 || a >= t1 {
                    continue;
                }
                touched = true;
                let pre = (a - attack).max(t0);
                let ds = a.max(t0);
                let de = b.min(t1);
                let post = (b + release).min(t1);
                points.insert(content(pre), base);
                points.insert(content(ds), quiet);
                points.insert(content(de), quiet);
                points.insert(content(post), base);
            }
            if !touched {
                continue;
            }
            ducked += 1;
            commands.push(Command::UpdateClip {
                item: *id,
                patch: ItemPatch {
                    volume: Some(base),
                    ..Default::default()
                },
            });
            commands.push(Command::ClearClipKeys {
                item: *id,
                property: KeyProperty::Volume,
            });
            for (at, value) in points {
                commands.push(Command::SetClipKey {
                    item: *id,
                    property: KeyProperty::Volume,
                    at: Tick::new(at),
                    value,
                    ease: Ease::LINEAR,
                });
            }
        }
        if commands.is_empty() {
            self.notify("选中的音频与其他人声没有重叠，无需闪避", true);
            return;
        }
        self.apply(Command::Batch { commands });
        self.notify(
            &format!(
                "已为 {ducked} 个背景音频生成闪避包络（{} 段触发声），可在音量关键帧中微调或撤销",
                speech.len()
            ),
            false,
        );
    }

    // ── caption proofing ──

    /// Built-in, unambiguous ASR / homophone slips. Deliberately conservative:
    /// anything that could be a real phrase is left to the personal dictionary
    /// or to Copilot.
    fn builtin_caption_rules() -> Vec<(String, String)> {
        const RULES: &[(&str, &str)] = &[
            ("的的时候", "的时候"),
            ("然后后", "然后"),
            ("就是是", "就是"),
            ("我我们", "我们"),
            ("这个个", "这个"),
            ("因该", "应该"),
            ("以经", "已经"),
            ("在见", "再见"),
            ("做业", "作业"),
            ("知到", "知道"),
            ("即然", "既然"),
            ("按装", "安装"),
            ("渡假", "度假"),
            ("那末", "那么"),
            ("辩别", "辨别"),
            ("分辩", "分辨"),
        ];
        RULES
            .iter()
            .map(|(a, b)| ((*a).to_string(), (*b).to_string()))
            .collect()
    }

    /// The personal dictionary lives in the config folder as `错词=正词`
    /// lines; users can edit it in any text editor and the next run uses it.
    fn personal_caption_rules(&self) -> Vec<(String, String)> {
        let path = PathBuf::from(&self.host.dirs.config).join("caption-dictionary.txt");
        let Ok(text) = std::fs::read_to_string(path) else {
            return Vec::new();
        };
        let mut rules = Vec::new();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let split = line
                .split_once('=')
                .or_else(|| line.split_once("->"))
                .or_else(|| line.split_once('→'));
            if let Some((wrong, right)) = split {
                let (wrong, right) = (wrong.trim(), right.trim());
                if !wrong.is_empty() && !right.is_empty() && wrong != right {
                    rules.push((wrong.to_string(), right.to_string()));
                }
            }
        }
        rules
    }

    /// Proofread captions on the caption lane of the focused caption (else
    /// every caption lane of the current sequence), using the built-in rules
    /// plus the personal dictionary.
    pub(crate) fn polish_captions(&mut self, focus: Option<ItemId>) {
        let doc = self.doc().clone();
        let sequence = doc_view::showing(&doc);
        let lane = focus.and_then(|id| {
            doc_view::item(&doc, id).and_then(|item| {
                doc_view::lane(&doc, item.lane)
                    .is_some_and(|lane| lane.captions.is_some())
                    .then_some(item.lane)
            })
        });
        let Some(sequence) = sequence else {
            return;
        };
        let targets: Vec<_> = doc_view::lanes_of(&doc, sequence)
            .into_iter()
            .filter(|&id| {
                lane.is_none_or(|wanted| wanted == id)
                    && !self.lane_locked(id)
                    && doc_view::lane(&doc, id).is_some_and(|l| l.captions.is_some())
            })
            .collect();
        if targets.is_empty() {
            self.notify("没有可编辑的字幕轨，请检查轨道锁定状态", true);
            return;
        }
        let mut rules = Self::builtin_caption_rules();
        rules.extend(self.personal_caption_rules());
        // Longest first so a longer phrase wins over its own substring.
        rules.sort_by_key(|rule| std::cmp::Reverse(rule.0.chars().count()));
        let mut edits = Vec::new();
        for &target in &targets {
            for (find, with) in &rules {
                edits.push(CaptionEdit::Replace {
                    find: find.clone(),
                    with: with.clone(),
                    match_case: false,
                    whole_word: false,
                    lane: Some(target),
                });
            }
        }
        let mut hits = 0usize;
        for (_, item) in doc_view::items_of(&doc, sequence) {
            if !targets.contains(&item.lane) {
                continue;
            }
            let Content::Title(title) = &item.content else {
                continue;
            };
            let mut text = title.content.clone();
            for (find, with) in &rules {
                let ranges = concat_doc::commands::caption_matches(&text, find, false, false);
                if ranges.is_empty() {
                    continue;
                }
                let mut chars: Vec<_> = text.chars().collect();
                let count = ranges.len();
                for (start, end) in ranges.into_iter().rev() {
                    chars.splice(start..end, with.chars());
                }
                let next: String = chars.into_iter().collect();
                if next != text && !next.trim().is_empty() {
                    hits += count;
                    text = next;
                }
            }
        }
        if hits == 0 {
            self.notify(
                "字幕未发现可纠正的常见错别字（可在 caption-dictionary.txt 添加个人词典）",
                false,
            );
            return;
        }
        if self.save_snapshot(false).is_none() {
            self.notify("无法创建草稿快照，已取消批量修改", true);
            return;
        }
        let revision = self.revision;
        self.apply(Command::EditCaptions { edits });
        if self.revision == revision {
            return;
        }
        self.notify(
            &format!("字幕智能纠错完成，共修正 {hits} 处；可 Ctrl+Z 撤销"),
            false,
        );
    }

    // ── automatic vertical reframing ──

    fn mask_centroid(store: &MaskStore, source_seconds: f64) -> Option<(f64, f64)> {
        let mask = store.mask_at(source_seconds)?;
        if mask.is_blank() {
            return None;
        }
        let (w, h) = (mask.width() as usize, mask.height() as usize);
        if w == 0 || h == 0 {
            return None;
        }
        let bytes = mask.bytes();
        let step = (w / 160).max(1);
        let mut sum = 0.0f64;
        let mut sx = 0.0f64;
        let mut sy = 0.0f64;
        let mut y = 0;
        while y < h {
            let mut x = 0;
            while x < w {
                let v = f64::from(bytes[y * w + x]);
                if v > 32.0 {
                    sum += v;
                    sx += v * (x as f64 + 0.5) / w as f64;
                    sy += v * (y as f64 + 0.5) / h as f64;
                }
                x += step;
            }
            y += step;
        }
        (sum > 0.0).then(|| (sx / sum, sy / sum))
    }

    /// Reframe the selected picture clips to a vertical / square sequence
    /// using cached subject masks for motion tracking, and centre framing
    /// where no mask exists.
    pub(crate) fn auto_reframe(&mut self, aspect: ReframeAspect, focus: Option<ItemId>) {
        let doc = self.doc().clone();
        let Some(sequence) = doc_view::showing(&doc) else {
            return;
        };
        let Some(seq) = doc_view::sequence(&doc) else {
            return;
        };
        let old_frame = seq.frame.clone();
        let (tw, th) = aspect.size();
        let mut targets: Vec<ItemId> = self
            .selected_ids()
            .into_iter()
            .filter(|id| {
                doc_view::item(&doc, *id).is_some_and(|item| {
                    !self.lane_locked(item.lane)
                        && matches!(doc_view::kind(&doc, item), Kind::Video | Kind::Image)
                })
            })
            .collect();
        if let Some(id) = focus {
            if !targets.contains(&id) {
                let ok = doc_view::item(&doc, id).is_some_and(|item| {
                    !self.lane_locked(item.lane)
                        && matches!(doc_view::kind(&doc, item), Kind::Video | Kind::Image)
                });
                if ok {
                    targets = vec![id];
                }
            }
        }
        if targets.is_empty() {
            self.notify("请先选中需要重构画面的视频或图片素材", true);
            return;
        }
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let project = PathBuf::from(session.path());
        let mut frame = old_frame.clone();
        frame.width = NonZeroU32::new(tw).unwrap_or(old_frame.width);
        frame.height = NonZeroU32::new(th).unwrap_or(old_frame.height);
        let mut commands: Vec<Command> = vec![Command::SetTimelineVideo { sequence, frame }];
        let mut reframed = 0usize;
        let mut tracked = 0usize;
        for id in &targets {
            let Some(item) = doc_view::item(&doc, *id) else {
                continue;
            };
            let Some(media) = doc_view::media_of(&doc, item) else {
                continue;
            };
            let Some(size) = media.size else {
                continue;
            };
            let crop = item.picture.crop.unwrap_or(model::Crop {
                left: 0.0,
                top: 0.0,
                right: 0.0,
                bottom: 0.0,
            });
            let cw = f64::from(size.width.get()) * (1.0 - crop.left - crop.right);
            let ch = f64::from(size.height.get()) * (1.0 - crop.top - crop.bottom);
            if cw <= 0.0 || ch <= 0.0 {
                continue;
            }
            let (twf, thf) = (tw as f64, th as f64);
            // Fit in the new frame, then cover it: scale is relative to the
            // engine's fitting scale (1.0 = whole picture inside the frame).
            let fit = (twf / cw).min(thf / ch);
            let scale = (twf / (cw * fit)).max(thf / (ch * fit)).clamp(0.05, 8.0);
            let dw = cw * fit * scale / twf;
            let dh = ch * fit * scale / thf;
            // Masks written by the cutout pipeline. Try the clip's own subject
            // first, then the standard models.
            let mut subjects: Vec<Subject> = Vec::new();
            if let Some(cutout) = &item.picture.cutout {
                subjects.push(cutout.subject.clone());
            }
            for subject in [Subject::Auto, Subject::Person, Subject::Object] {
                if !subjects.contains(&subject) {
                    subjects.push(subject);
                }
            }
            let stores: Vec<MaskStore> = subjects
                .iter()
                .map(|subject| {
                    let dir = concat_vision::mask_dir(&project, &media.path, subject);
                    MaskStore::open(&dir)
                })
                .collect();
            let duration = doc_view::len_s(item);
            let samples = ((duration / 0.7).ceil() as usize + 1).clamp(2, 120);
            let mut xs: Vec<f64> = Vec::with_capacity(samples);
            let mut ys: Vec<f64> = Vec::with_capacity(samples);
            let mut found = false;
            for i in 0..samples {
                let local = duration * i as f64 / (samples - 1) as f64;
                let timeline_sec = doc_view::start_s(item) + local;
                let source_sec = doc_view::source_second(item, timeline_sec);
                let centre = stores
                    .iter()
                    .find_map(|store| Self::mask_centroid(store, source_sec));
                if let Some((mut cx, mut cy)) = centre {
                    // Subject position inside the cropped picture.
                    let cw_norm = 1.0 - crop.left - crop.right;
                    let ch_norm = 1.0 - crop.top - crop.bottom;
                    if cw_norm > 0.0 {
                        cx = (cx - crop.left) / cw_norm;
                    }
                    if ch_norm > 0.0 {
                        cy = (cy - crop.top) / ch_norm;
                    }
                    let ox = -((cx - 0.5) * dw).clamp(-0.49, 0.49);
                    let oy = -((cy - 0.5) * dh).clamp(-0.49, 0.49);
                    xs.push(ox);
                    ys.push(oy);
                    found = true;
                } else {
                    xs.push(0.0);
                    ys.push(0.0);
                }
            }
            if found {
                // 3-tap smoothing, ignoring missing samples at the centre.
                let smooth = |values: &[f64]| -> Vec<f64> {
                    (0..values.len())
                        .map(|i| {
                            let lo = i.saturating_sub(1);
                            let hi = (i + 1).min(values.len() - 1);
                            let chunk = &values[lo..=hi];
                            chunk.iter().sum::<f64>() / chunk.len() as f64
                        })
                        .collect()
                };
                xs = smooth(&xs);
                ys = smooth(&ys);
            }
            commands.push(Command::ClearClipKeys {
                item: *id,
                property: KeyProperty::Scale,
            });
            commands.push(Command::ClearClipKeys {
                item: *id,
                property: KeyProperty::OffsetX,
            });
            commands.push(Command::ClearClipKeys {
                item: *id,
                property: KeyProperty::OffsetY,
            });
            commands.push(Command::SetClipTransform {
                item: *id,
                offset_x: Some(0.0),
                offset_y: Some(0.0),
                rotation: Some(0.0),
                scale: Some(scale),
                stretch_x: Some(1.0),
                stretch_y: Some(1.0),
            });
            let moving = xs.iter().chain(ys.iter()).any(|v| v.abs() > 0.003);
            if found && moving {
                tracked += 1;
                for i in 0..samples {
                    let local_sec = duration * i as f64 / (samples - 1) as f64;
                    let content = item.offset.get()
                        + (local_sec * concat_doc::TICKS_PER_SECOND as f64).round() as i64;
                    commands.push(Command::SetClipKey {
                        item: *id,
                        property: KeyProperty::OffsetX,
                        at: Tick::new(
                            content.clamp(item.offset.get(), item.offset.get() + item.len.get()),
                        ),
                        value: xs[i],
                        ease: Ease::LINEAR,
                    });
                    commands.push(Command::SetClipKey {
                        item: *id,
                        property: KeyProperty::OffsetY,
                        at: Tick::new(
                            content.clamp(item.offset.get(), item.offset.get() + item.len.get()),
                        ),
                        value: ys[i],
                        ease: Ease::LINEAR,
                    });
                }
            }
            reframed += 1;
        }
        if reframed == 0 {
            self.notify("选中的素材缺少画面尺寸，无法自动重构", true);
            return;
        }
        if self.save_snapshot(false).is_none() {
            self.notify("无法创建草稿快照，已取消批量修改", true);
            return;
        }
        let revision = self.revision;
        self.apply(Command::Batch { commands });
        if self.revision == revision {
            return;
        }
        self.notify(
            &format!(
                "已重构为 {}（{tw}×{th}），{} 个片段自动填充画面{}",
                aspect.label(),
                reframed,
                if tracked > 0 {
                    format!("，{tracked} 个带主体跟随关键帧")
                } else {
                    "；未找到缓存的主体遮罩，按画面中心构图".to_string()
                }
            ),
            false,
        );
    }

    // ── track matte ──

    /// Use another selected visual clip as the focused clip's track matte.
    pub(crate) fn set_matte_from_selection(&mut self, target: ItemId, mode: model::MatteMode) {
        let doc = self.doc().clone();
        let Some(target_item) = doc_view::item(&doc, target) else {
            return;
        };
        let Some(target_lane) = doc_view::lane(&doc, target_item.lane) else {
            return;
        };
        let mut candidates: Vec<(ItemId, concat_doc::model::OrderKey)> = self
            .selection
            .iter()
            .filter_map(|id| doc_view::parse::<ItemId>(id))
            .filter(|id| *id != target)
            .filter_map(|id| {
                let item = doc_view::item(&doc, id)?;
                if item.matte.is_some() {
                    return None;
                }
                let lane = doc_view::lane(&doc, item.lane)?;
                if lane.sequence != target_lane.sequence {
                    return None;
                }
                if !matches!(
                    &item.content,
                    Content::Title(_) | Content::Shape(_) | Content::Nest(_)
                ) && !matches!(&item.content, Content::Media(cut) if cut.take != model::Take::Sound)
                {
                    return None;
                }
                Some((id, lane.order.clone()))
            })
            .collect();
        // Prefer the clip nearest above the target, as in a motion-graphics
        // layer stack; otherwise any selected visual clip.
        let target_order = target_lane.order.clone();
        candidates.sort_by(|(_, a), (_, b)| {
            let rank = |order: &concat_doc::model::OrderKey| usize::from(order < &target_order);
            rank(a).cmp(&rank(b)).then_with(|| b.cmp(a))
        });
        let Some((source, _)) = candidates.first().cloned() else {
            self.notify(
                "请按住 Ctrl 同时选中目标片段和作为遮罩的另一段画面素材",
                true,
            );
            return;
        };
        self.apply(Command::SetClipMatte {
            item: target,
            matte: Some(model::Matte { source, mode }),
        });
        self.notify(
            "已设置轨道遮罩：可在右侧“画面”中继续调整，或右键清除",
            false,
        );
    }

    /// Take the track matte off a clip.
    pub(crate) fn clear_matte(&mut self, target: ItemId) {
        self.apply(Command::SetClipMatte {
            item: target,
            matte: None,
        });
        self.notify("已清除轨道遮罩", false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_spans_joins_nearby_ranges() {
        let merged = merge_spans(vec![(0, 10), (15, 20), (50, 60)], 8);
        assert_eq!(merged, vec![(0, 20), (50, 60)]);
    }

    #[test]
    fn builtin_caption_rules_fix_common_slips() {
        let rules = Studio::builtin_caption_rules();
        let fix = |text: &str| -> String {
            let mut out = text.to_owned();
            for (wrong, right) in &rules {
                out = out.replace(wrong.as_str(), right.as_str());
            }
            out
        };
        assert_eq!(fix("的的时候然后后"), "的时候然后");
        assert_eq!(fix("因该以经按装渡假"), "应该已经安装度假");
        assert_eq!(fix("这个个就是是"), "这个就是");
    }
}
