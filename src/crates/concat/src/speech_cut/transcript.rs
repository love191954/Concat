// SPDX-License-Identifier: AGPL-3.0-or-later
//! A reversible transcript draft for a single timeline clip.
use super::{Doc, Result, timecode};
use crate::{
    doc_view as v, host,
    studio::Studio,
    ui::{SpeechCut, SpeechWord},
};
use concat_doc::{
    commands::{Command, Cue, CutSpan, made},
    model::{Content, ItemId, TimeMap},
};
use concat_speech::transcribe::{Segment, TranscribeRequest};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::{cell::RefCell, rc::Rc};

#[derive(Clone)]
struct Line {
    start: f64,
    end: f64,
    text: String,
    deleted: bool,
    manual: Option<bool>,
    group: usize,
    kind: Kind,
}
use concat_doc::model::{TextAnimKind, TextAnimator, TextUnit, TimedWord};
type Stamp = (String, f64, f64);

fn align(row: &Line, stamps: &[Stamp], speed: f64, mark: bool) -> Vec<TimedWord> {
    let mut text = String::new();
    let mut out = Vec::new();
    let mut last = row.start;
    let mut from = 0;
    for (token, a, b) in stamps {
        if token.is_empty() || *b <= row.start || *a >= row.end {
            continue;
        }
        if !a.is_finite() || !b.is_finite() || *a < last - 0.001 || *b > row.end + 0.001 || *b <= *a
        {
            return vec![];
        }
        text.push_str(token);
        let to = from + token.chars().count() as u32;
        out.push(TimedWord {
            from,
            to,
            start: (a.max(last) - row.start) / speed,
            end: (b.min(row.end) - row.start) / speed,
            keyword: false,
        });
        last = *b;
        from = to;
    }
    if text != row.text {
        return vec![];
    }
    if mark {
        let picks = crate::panes::caption_tools::keywords(&text, &[], 2);
        for w in &mut out {
            w.keyword = picks.iter().any(|k| w.from < k.to && w.to > k.from);
        }
    }
    out
}

fn word_stamps(segments: &[Segment]) -> Vec<Vec<Stamp>> {
    segments
        .iter()
        .map(|s| {
            s.words
                .iter()
                .map(|w| (caption(&w.text), w.start, w.end))
                .collect()
        })
        .collect()
}

struct Draft {
    stamps: Vec<Vec<Stamp>>,
    animation: i32,
    base: Doc,
    id: ItemId,
    rows: Vec<Line>,
    preview: Option<Doc>,
    fillers: bool,
    pauses: bool,
}
thread_local! { static DRAFT:RefCell<Option<Draft>>=const {RefCell::new(None)}; }

mod cleanup;
use cleanup::{Kind, lines};
fn caption(s: &str) -> String {
    s.chars()
        .filter(|c| {
            !c.is_ascii_punctuation() && !"，。？！、：；…“”‘’（）—～【】「」『』·﹏￥".contains(*c)
        })
        .collect::<String>()
        .trim()
        .to_string()
}
impl Line {
    fn cut(&self, first: bool, next: f64) -> (f64, f64) {
        if self.kind == Kind::Speech {
            (if first { 0. } else { self.start }, next)
        } else {
            (self.start, self.end)
        }
    }
}
impl Draft {
    // Rows shown to the editor and rows used by the cutter must agree.
    // Collapse inactive suggestions back into their original sentence.
    fn visible(&self) -> Vec<(Line, std::ops::Range<usize>)> {
        let mut out: Vec<(Line, std::ops::Range<usize>)> = vec![];
        for (i, part) in self.rows.iter().enumerate() {
            if part.manual == Some(true)
                && part.group != usize::MAX
                && let Some((prev, range)) = out.last_mut()
                && prev.group == part.group
                && prev.manual == Some(true)
                && range.end == i
            {
                if part.kind != Kind::Pause {
                    prev.text.push_str(&part.text);
                }
                prev.end = part.end;
                range.end = i + 1;
                continue;
            }
            let separate = part.deleted
                || (part.kind == Kind::Pause && self.pauses)
                || (part.kind == Kind::Filler && self.fillers);
            if !separate && part.kind == Kind::Pause {
                continue;
            }
            if !separate
                && let Some((prev, range)) = out.last_mut()
                && prev.group == part.group
                && !prev.deleted
                && prev.kind == Kind::Speech
            {
                prev.text.push_str(&part.text);
                prev.end = part.end;
                range.end = i + 1;
                continue;
            }
            let mut r = part.clone();
            if !separate
                || (part.manual == Some(true) && !self.fillers && part.kind == Kind::Filler)
            {
                r.kind = Kind::Speech;
            }
            out.push((r, i..i + 1));
        }
        out
    }
    fn toggle(&mut self, index: i32) -> Result<()> {
        match index {
            -2 => self.fillers = !self.fillers,
            -3 => self.pauses = !self.pauses,
            n if n >= 0 => {
                let (r, range) = self
                    .visible()
                    .into_iter()
                    .nth(n as usize)
                    .ok_or("找不到该句")?;
                for part in &mut self.rows[range] {
                    part.manual = if r.deleted && part.manual == Some(true) {
                        None
                    } else {
                        Some(!r.deleted)
                    };
                }
            }
            _ => return Err("未知操作".into()),
        }
        for r in &mut self.rows {
            r.deleted = r.manual.unwrap_or(match r.kind {
                Kind::Speech => false,
                Kind::Filler => self.fillers,
                Kind::Pause => self.pauses,
            });
        }
        Ok(())
    }
    fn command(&self, subs: bool) -> Result<Option<Command>> {
        let clip = v::item(&self.base, self.id).ok_or("片段不存在")?;
        let speed = v::speed(clip);
        let offset = v::in_point_s(clip);
        let window = v::len_s(clip) * speed;
        if self.rows.iter().all(|r| r.deleted || r.kind == Kind::Pause) {
            return Err("请至少保留一句".into());
        }
        let mut spans = vec![];
        let mut cues = vec![];
        let rows = self.visible();
        for (i, (r, _)) in rows.iter().enumerate() {
            if r.deleted {
                // Remove adjoining silence up to the next sentence, without cutting its onset.
                let (a, b) = r.cut(i == 0, rows.get(i + 1).map_or(window, |n| n.0.start));
                spans.push(CutSpan {
                    from: v::tick(offset + a),
                    to: v::tick(offset + b),
                });
            } else if subs && r.kind != Kind::Pause {
                let words = caption(&r.text);
                if !words.is_empty() {
                    cues.push(Cue {
                        start: v::tick(v::start_s(clip) + r.start / speed),
                        len: v::len((r.end - r.start) / speed),
                        times: align(
                            r,
                            self.stamps.get(r.group).map_or(&[], Vec::as_slice),
                            speed,
                            self.animation == -5,
                        ),
                        words,
                        heard: Some(self.id),
                    });
                }
            }
        }
        let mut commands = Vec::new();
        if subs {
            if v::items(&self.base)
                .iter()
                .any(|(_, c)| c.heard.is_some_and(|h| h.clip == self.id))
            {
                return Err("已有跟随字幕，请选择仅应用剪辑，原字幕会跟随保留".into());
            }
            if cues.is_empty() {
                return Err("没有可用字幕".into());
            }
            let mut look = concat_host::captions::caption_look(
                (
                    concat_host::captions::CAPTION_OFFSETS[0],
                    concat_host::captions::CAPTION_SIZES[1],
                ),
                None,
            );
            if matches!(self.animation, -6..=-4) {
                let emphasis = self.animation == -5;
                look.title.animator = Some(TextAnimator {
                    kind: if self.animation == -6 {
                        TextAnimKind::Rise
                    } else if emphasis {
                        TextAnimKind::Emphasis
                    } else {
                        TextAnimKind::Bounce
                    },
                    unit: if self.animation == -6 {
                        TextUnit::SpeechCharacter
                    } else if emphasis {
                        TextUnit::Keywords
                    } else {
                        TextUnit::Speech
                    },
                    duration: if emphasis { 0.32 } else { 0.22 },
                    stagger: 0.08,
                    strength: 0.8,
                    ..Default::default()
                });
            }
            commands.push(Command::PlaceCaptions {
                lane: None,
                look,
                cues,
            });
        }
        if !spans.is_empty() {
            commands.push(Command::RoughCut {
                item: self.id,
                spans,
            })
        }
        Ok((!commands.is_empty()).then_some(Command::Batch { commands }))
    }
    fn clear(&mut self, s: &mut Studio) {
        if let Some(last) = self.preview.take()
            && s.speech_preview
                .as_ref()
                .is_some_and(|e| Doc::ptr_eq(e, &last))
        {
            s.speech_preview = None;
        }
    }
    fn refresh(&mut self, s: &mut Studio, ui: &SpeechCut, apply: bool, subs: bool) -> Result<()> {
        if !Doc::ptr_eq(
            &self.base,
            &s.session.as_ref().ok_or("请先打开工程")?.document(),
        ) {
            self.clear(s);
            return Err("工程已变化，请重新转录".into());
        }
        let cmd = self.command(subs)?;
        let next = if let Some(c) = &cmd {
            Some(
                made(&self.base, c)
                    .map_err(|e| format!("无法剪辑：{e:?}"))?
                    .0,
            )
        } else {
            None
        };
        if let Some(d) = &next
            && v::lanes(&self.base).into_iter().any(|lane| {
                s.lane_locked(lane)
                    && (v::lane(d, lane) != v::lane(&self.base, lane)
                        || !v::on_lane(d, lane).eq(v::on_lane(&self.base, lane)))
            })
        {
            return Err("剪辑会移动锁定轨道的内容，请先解锁".into());
        }
        self.clear(s);
        if s.echo.is_some() {
            return Err("请先结束拖动操作".into());
        }
        s.pause();
        if apply {
            let cmd = cmd.ok_or("还没有删除句子，可选择同时生成字幕")?;
            s.apply(cmd);
            if Doc::ptr_eq(
                &self.base,
                &s.session.as_ref().ok_or("请先打开工程")?.document(),
            ) {
                return Err("未能提交剪辑，请检查轨道状态".into());
            }
            ui.set_words(Default::default());
            ui.set_summary("".into());
            ui.set_status("已应用，可按 Ctrl+Z 整批撤销".into());
            return Ok(());
        }
        self.preview = next.clone();
        s.speech_preview = next;
        // The transcript belongs to a clip of the document it was made from;
        // a clip that is no longer there is a state to report, not to panic
        // on (audit 2026-12-23, batch 3).
        let clip = v::item(&self.base, self.id).ok_or("找不到这段素材，请重新识别")?;
        let speed = v::speed(clip);
        let mut gone = 0.;
        let mut count = 0;
        let mut words = vec![];
        let rows = self.visible();
        for (i, (r, _)) in rows.iter().enumerate() {
            let (a, b) = r.cut(
                i == 0,
                rows.get(i + 1)
                    .map_or(v::len_s(clip) * speed, |n| n.0.start),
            );
            let t = v::start_s(clip) + ((if r.deleted { a } else { r.start }) - gone) / speed;
            let tag = if r.kind == Kind::Filler {
                "口水词 · "
            } else {
                ""
            };
            words.push(SpeechWord {
                label: format!("{}  {tag}{}", timecode(t), r.text).into(),
                start: t as f32,
                deleted: r.deleted,
            });
            if r.deleted {
                gone += b - a;
                count += 1;
            }
        }
        ui.set_fillers(self.fillers);
        ui.set_pauses(self.pauses);
        ui.set_words(ModelRc::from(Rc::new(VecModel::from(words))));
        ui.set_summary(
            format!(
                "共 {} 项 · 已删 {count} 项 · 缩短 {:.2} 秒",
                rows.len(),
                gone / speed
            )
            .into(),
        );
        ui.set_status("点击句子定位 · 删除后预览时间线 · 关闭放弃".into());
        s.request_preview();
        Ok(())
    }
}
pub(super) fn discard(s: &mut Studio) {
    DRAFT.with_borrow_mut(|slot| {
        if let Some(mut d) = slot.take() {
            d.clear(s);
            s.request_preview()
        }
    });
}
pub(super) fn start(s: &mut Studio, ui: &SpeechCut) -> Result<()> {
    if s.export.open {
        return Err("请先关闭导出窗口".into());
    }
    s.pause();
    s.flush_commit();
    s.close_source();
    s.refresh_speech_models();
    let [key] = s.selection.as_slice() else {
        return Err("请在时间线上选中一个带声音的视频".into());
    };
    let id = v::parse::<ItemId>(key).ok_or("请选中视频")?;
    let base = s.session.as_ref().ok_or("请先打开工程")?.document();
    let clip = v::item(&base, id).ok_or("片段不存在")?;
    if s.lane_locked(clip.lane) {
        return Err("请先解锁视频轨".into());
    }
    if v::kind(&base, clip) != v::Kind::Video || !v::has_sound(&base, clip) {
        return Err("请选择带音频的视频片段".into());
    }
    let Content::Media(cut) = &clip.content else {
        return Err("请选择视频文件".into());
    };
    if !matches!(cut.time, TimeMap::Linear { .. }) || v::speed(clip) <= 0. {
        return Err("仅支持正向恒速视频".into());
    }
    let media = v::media_of(&base, clip).ok_or("找不到源文件")?;
    let model = s
        .settings
        .transcribers
        .iter()
        .find(|m| m.installed && m.active)
        .ok_or("请先在设置中安装并选择转录模型")?;
    let window = v::len_s(clip) * v::speed(clip);
    let req = TranscribeRequest {
        path: media.path.clone(),
        audio_stream: cut.stream,
        source_start: v::in_point_s(clip),
        window,
        model_id: model.id.clone(),
        mandarin_context: String::new(),
        language: (model.id == concat_speech::chinese::ASR).then(|| "zh".into()),
    };
    let dirs = s.host.dirs.clone();
    let engine = s.host.transcriber.clone();
    ui.set_busy(true);
    ui.set_status(format!("正在转录选中视频 · {:.1} 秒 · {}", window, model.name).into());
    let generation = super::STATE.with_borrow(|st| st.generation);
    host::spawn_in_project(
        move || engine.transcribe(&dirs, &req, |_| {}),
        move |s, app, _, result| {
            if super::STATE.with_borrow(|st| st.generation) != generation {
                return;
            }
            let ui = app.global::<SpeechCut>();
            ui.set_busy(false);
            let result = result
                .map_err(|e| format!("转录失败：{e}"))
                .and_then(|segments| {
                    let stamps = word_stamps(&segments);
                    let rows = lines(segments, window);
                    if rows.is_empty() {
                        return Err("没有识别到人声，请检查音轨或语言".into());
                    }
                    let mut d = Draft {
                        stamps,
                        animation: 0,
                        base,
                        id,
                        rows,
                        preview: None,
                        fillers: false,
                        pauses: false,
                    };
                    d.refresh(s, &ui, false, false)?;
                    DRAFT.with_borrow_mut(|slot| *slot = Some(d));
                    Ok(())
                });
            if let Err(e) = result {
                ui.set_status(e.into())
            }
        },
    );
    Ok(())
}
pub(super) fn change(s: &mut Studio, ui: &SpeechCut, index: i32, subs: bool) -> Result<()> {
    DRAFT.with_borrow_mut(|slot| {
        let d = slot.as_mut().ok_or("请重新转录")?;
        let apply = matches!(index, -1 | -6..=-4);
        d.animation = index;
        let old = (d.fillers, d.pauses, d.rows.clone());
        if !apply {
            d.toggle(index)?;
        }
        let result = d.refresh(s, ui, apply, subs);
        if result.is_err() {
            (d.fillers, d.pauses, d.rows) = old;
        }
        if result.is_ok() && apply {
            *slot = None;
        }
        result
    })
}
pub(super) fn forget() {
    DRAFT.with_borrow_mut(|slot| *slot = None)
}
#[cfg(test)]
mod tests {
    use super::*;
    use concat_doc::model::MediaKind;
    #[test]
    fn dynamic_subtitle_times_follow_speed_and_cleanup() {
        let mut d = fixture();
        let row = &d.rows[1];
        let stamps = vec![("第二".into(), 2.0, 2.6), ("句".into(), 3.0, 3.6)];
        let times = align(row, &stamps, 2.0, false);
        assert_eq!(times.len(), 2);
        assert_eq!(times[1].start, 0.5);
        assert_eq!(times[1].from, 2);
        assert!(align(row, &stamps[..1], 1.0, false).is_empty());
        d.stamps = vec![vec![], stamps];
        d.animation = -4;
        d.toggle(0).unwrap();
        let (out, _) = made(&d.base, &d.command(true).unwrap().unwrap()).unwrap();
        let t = v::items(&out)
            .into_iter()
            .filter_map(|(_, c)| v::title(c))
            .find(|t| t.content == "第二句")
            .unwrap();
        assert_eq!(t.words.len(), 2);
        assert_eq!(t.animator.as_ref().unwrap().unit, TextUnit::Speech);
        d.rows[1].text = "共100元".into();
        d.stamps[1] = vec![("共".into(), 2., 2.2), ("100元".into(), 2.2, 3.6)];
        d.animation = -5;
        let (out, _) = made(&d.base, &d.command(true).unwrap().unwrap()).unwrap();
        let t = v::items(&out)
            .into_iter()
            .filter_map(|(_, c)| v::title(c))
            .find(|t| t.content == "共100元")
            .unwrap();
        assert!(t.words[1].keyword);
        assert_eq!(t.animator.as_ref().unwrap().unit, TextUnit::Keywords);
        d.animation = -6;
        let (out, _) = made(&d.base, &d.command(true).unwrap().unwrap()).unwrap();
        let t = v::items(&out)
            .into_iter()
            .filter_map(|(_, c)| v::title(c))
            .find(|t| t.content == "共100元")
            .unwrap();
        let anim = t.animator.as_ref().unwrap();
        assert_eq!(anim.unit, TextUnit::SpeechCharacter);
        assert_eq!(anim.kind, TextAnimKind::Rise);
    }
    fn fixture() -> Draft {
        let mut b = v::bench::Bench::new();
        let media = b.add_media("talk.mp4", MediaKind::Video, 10.);
        let id = b.add_clip(media, b.main_lane(), 2.);
        Draft {
            stamps: vec![],
            animation: 0,
            base: b.document,
            id,
            preview: None,
            fillers: false,
            pauses: false,
            rows: lines(
                ["第一句", "第二句？", "第三句", "第四句", "第五句"]
                    .into_iter()
                    .enumerate()
                    .map(|(i, text)| Segment {
                        start: i as f64 * 2.,
                        end: i as f64 * 2. + 1.8,
                        text: text.into(),
                        words: vec![],
                    })
                    .collect(),
                10.,
            ),
        }
    }
    #[test]
    fn independent_cleanup_preserves_manual_choices_and_places_captions_low() {
        use concat_speech::words::Word;
        let mut d = fixture();
        let words = [
            ("嗯", 0., 0.2),
            ("我", 0.2, 0.5),
            ("我", 0.5, 0.8),
            ("来了", 1.6, 2.),
        ]
        .into_iter()
        .map(|(text, start, end)| Word {
            text: text.into(),
            start,
            end,
            confidence: 1.,
            keyword: false,
        })
        .collect();
        d.rows = lines(
            vec![Segment {
                start: 0.,
                end: 2.,
                text: "嗯，我我来了！".into(),
                words,
            }],
            10.,
        );
        assert_eq!(d.rows.len(), 5);
        assert_eq!(d.visible()[0].0.text, "嗯我我来了");
        assert_eq!(d.visible().len(), 1);
        assert!(d.command(false).unwrap().is_none());
        d.toggle(-2).unwrap();
        assert_eq!(d.rows.iter().filter(|r| r.deleted).count(), 2);
        d.toggle(-3).unwrap();
        let (doc, _) = made(&d.base, &d.command(true).unwrap().unwrap()).unwrap();
        let captions = v::items(&doc)
            .into_iter()
            .filter(|(_, it)| v::title(it).is_some())
            .collect::<Vec<_>>();
        assert_eq!(captions.len(), 2);
        for (_, it) in captions {
            assert!((it.picture.offset_y.value - 0.35).abs() < 0.0001);
            assert_eq!(v::title(it).unwrap().font_size, 0.05);
        }
        d.toggle(0).unwrap();
        d.toggle(-2).unwrap();
        assert!(d.rows[3].deleted);
        d.toggle(-3).unwrap();
        assert!(d.command(false).unwrap().is_none());
        d.toggle(-2).unwrap();
        assert!(!d.rows[0].deleted);
        assert!(d.rows[1].deleted);
    }
    #[test]
    fn preview_is_reversible_and_never_cuts_everything() {
        let mut d = fixture();
        assert!(d.command(false).unwrap().is_none());
        assert_eq!(d.rows[0].text, "第一句");
        assert_eq!(d.rows[1].text, "第二句");
        for row in &mut d.rows {
            row.deleted = true
        }
        assert!(d.command(true).is_err());
        for row in &mut d.rows {
            row.deleted = false
        }
        assert!(d.command(false).unwrap().is_none());
    }
    #[test]
    fn retained_sentences_keep_individual_cues() {
        for remove in [vec![0], vec![2], vec![4], vec![0, 2, 4], vec![1, 2]] {
            let mut d = fixture();
            for &i in &remove {
                d.rows[i].deleted = true;
            }
            let (out, _) = made(&d.base, &d.command(true).unwrap().unwrap()).unwrap();
            let mut titles = v::items(&out)
                .into_iter()
                .filter_map(|(_, it)| {
                    v::title(it).map(|t| (it.start, t.content.clone(), it.heard.is_some()))
                })
                .collect::<Vec<_>>();
            titles.sort();
            let expected = d
                .rows
                .iter()
                .filter(|r| !r.deleted)
                .enumerate()
                .map(|(i, r)| (v::tick(2. + 2. * i as f64), caption(&r.text), true))
                .collect::<Vec<_>>();
            assert_eq!(titles, expected, "{remove:?}");
            assert_eq!(v::items(&d.base).len(), 1);
        }
    }
    #[test]
    #[ignore = "needs installed Mandarin model and a local speech fixture"]
    fn live_transcript() {
        let path = std::env::var("CONCAT_TALK_FIXTURE").unwrap();
        let dirs = concat_host::AppDirs {
            config: std::env::temp_dir(),
            data: std::env::var("CONCAT_TALK_DATA").unwrap().into(),
        };
        let req = TranscribeRequest {
            path,
            audio_stream: None,
            source_start: 0.,
            window: 10.,
            model_id: concat_speech::chinese::ASR.into(),
            language: Some("zh".into()),
            mandarin_context: String::new(),
        };
        let seg = concat_speech::transcribe::Transcriber::new()
            .transcribe(&dirs, &req, |_| {})
            .unwrap();
        let mut d = fixture();
        d.stamps = word_stamps(&seg);
        d.rows = lines(seg, 10.);
        d.animation = -6;
        if let Ok(path) = std::env::var("CONCAT_TALK_PROJECT") {
            let input = std::fs::read(path).unwrap();
            d.base = concat_doc::file::read(&input).unwrap().document;
            let items = v::items(&d.base);
            assert_eq!(items.len(), 1);
            d.id = items[0].0;
        }
        for r in &d.rows {
            println!("{}-{} {}", r.start, r.end, r.text);
        }
        assert!(d.rows.len() >= 2);
        assert_eq!(d.visible().len(), 4);
        d.toggle(-3).unwrap();
        let (out, _) = made(&d.base, &d.command(true).unwrap().unwrap()).unwrap();
        if let Ok(path) = std::env::var("CONCAT_TALK_OUTPUT") {
            use std::io::Write;
            let project = concat_doc::file::write(&out);
            let reopened = concat_doc::file::read(project.as_bytes()).unwrap().document;
            assert!(v::items(&reopened).into_iter().any(|(_, item)| {
                v::title(item).is_some_and(|t| {
                    !t.words.is_empty()
                        && t.animator
                            .as_ref()
                            .is_some_and(|a| a.unit == TextUnit::SpeechCharacter)
                })
            }));
            std::fs::File::create_new(path)
                .unwrap()
                .write_all(project.as_bytes())
                .unwrap();
        }
        assert_eq!(
            v::items(&out)
                .iter()
                .filter(|(_, it)| v::title(it).is_some())
                .count(),
            d.visible()
                .iter()
                .filter(|(r, _)| !r.deleted && r.kind != Kind::Pause)
                .count()
        );
    }
}
