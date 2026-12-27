// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! The spoken rough-cut panel: analyses the heard captions of a clip,
//! shows its words and suggested cuts, and applies the confirmed ones as
//! one document command. Nothing here decides what a cut means; the host
//! module finds the words and suggestions, the document command edits.
use crate::{
    doc_view, host,
    ui::{App, Rough, SpeechCut, SpeechSlice, SpeechSuggestion, SpeechWord},
};
use concat_doc::{
    Document, Tick, TickDur,
    commands::{Command, Cue, CutSpan},
    model::{ItemId, MediaKind, Model},
};
use concat_host::roughcut::{Kind, Options, Report};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::{cell::RefCell, collections::BTreeSet, num::NonZeroU32, rc::Rc};

mod transcript;

type Doc = Document<Model>;
type Result<T> = std::result::Result<T, String>;

#[derive(Default)]
struct State {
    /// Project epoch the report belongs to.
    epoch: u64,
    /// Latest analysis request; older results are dropped.
    generation: u64,
    /// Analysis result for `base`.
    report: Option<Report>,
    /// The document the report was made from.
    base: Option<Doc>,
    /// Suggestion ids selected in the panel.
    selected: BTreeSet<String>,
    /// The document right after the last confirmed cut, for one-step undo.
    applied: Option<Doc>,
    /// Highlight slices proposed from the current report.
    slices: Vec<concat_host::highlights::Slice>,
    /// Loudness heat per analysed sentence (0..1).
    audio_heat: Vec<f64>,
    /// Scene-cut heat per analysed sentence (0..1).
    cut_heat: Vec<f64>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

fn timecode(seconds: f64) -> String {
    let tenths = (seconds.max(0.0) * 10.0).round() as i64;
    format!("{:02}:{:04.1}", tenths / 600, (tenths % 600) as f64 / 10.0)
}

/// Timeline seconds saved by the selected suggestions, over their merged
/// source spans.
fn selected_savings(report: &Report, selected: &BTreeSet<String>) -> f64 {
    let ids: Vec<String> = selected.iter().cloned().collect();
    let mut spans: Vec<(f64, f64)> = report
        .spans_for(Some(&ids))
        .into_iter()
        .filter(|(a, b)| b > a)
        .collect();
    spans.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
    let mut merged: Vec<(f64, f64)> = Vec::new();
    for (a, b) in spans {
        if let Some(last) = merged.last_mut()
            && a <= last.1 + 1e-6
        {
            if b > last.1 {
                last.1 = b;
            }
            continue;
        }
        merged.push((a, b));
    }
    let source: f64 = merged.iter().map(|(a, b)| b - a).sum();
    if report.speed > 0.0 && source > 0.0 {
        let saved = source / report.speed;
        if saved > 0.0 { saved } else { 0.0 }
    } else {
        0.0
    }
}

fn note_text(report: &Report) -> String {
    let mut notes = Vec::new();
    if report.words.is_empty() {
        notes.push("这个片段还没有已听到的字幕：请先用字幕转写并放到时间线，再回来分析。");
    } else {
        if report.has_sound && !report.waveform {
            notes.push("波形未能读取，停顿按词间隙并保留呼吸余量估算。");
        }
        if report.suggestions.is_empty() {
            notes.push("没有找到可删的冗词或足够长的停顿。");
        }
    }
    notes.join("\n")
}

fn publish_report(ui: &SpeechCut, state: &State) {
    let Some(report) = &state.report else {
        ui.set_words(Default::default());
        ui.set_suggestions(Default::default());
        ui.set_slices(Default::default());
        ui.set_selected(0);
        ui.set_ready(false);
        ui.set_summary("".into());
        ui.set_note("".into());
        return;
    };
    let words: Vec<SpeechWord> = report
        .words
        .iter()
        .map(|word| {
            let mut label = format!("{}  {}", timecode(word.start), word.text);
            if word.filler {
                label.push_str("  · 冗词");
            }
            if word.keyword {
                label.push_str("  ★ 重点");
            }
            SpeechWord {
                label: label.into(),
                start: word.start as f32,
                deleted: false,
            }
        })
        .collect();
    let suggestions: Vec<SpeechSuggestion> = report
        .suggestions
        .iter()
        .map(|suggestion| {
            let checked = state.selected.contains(&suggestion.id);
            let kind = match suggestion.kind {
                Kind::Filler => "冗词",
                Kind::Pause => "停顿",
            };
            let mark = if checked { "✓" } else { "○" };
            let label = format!(
                "{mark} {kind}  {}  ·  {}–{}  ·  省 {:.2}s",
                suggestion.text,
                timecode(suggestion.start),
                timecode(suggestion.end),
                suggestion.duration
            );
            SpeechSuggestion {
                id: suggestion.id.clone().into(),
                label: label.into(),
            }
        })
        .collect();
    ui.set_words(ModelRc::from(Rc::new(VecModel::from(words))));
    ui.set_suggestions(ModelRc::from(Rc::new(VecModel::from(suggestions))));
    let slices: Vec<SpeechSlice> = state
        .slices
        .iter()
        .map(|slice| SpeechSlice {
            id: format!("slice-{}", slice.index).into(),
            label: format!(
                "#{}  {}–{} · {:.1}s · {}",
                slice.index,
                timecode(slice.from),
                timecode(slice.to),
                slice.duration(),
                slice.title
            )
            .into(),
            start: slice.from as f32,
            text: slice.transcript().into(),
        })
        .collect();
    ui.set_slices(ModelRc::from(Rc::new(VecModel::from(slices))));
    ui.set_selected(state.selected.len() as i32);
    let saved = selected_savings(report, &state.selected);
    let wave = if report.waveform {
        "波形已校验静音段"
    } else {
        "按词间隙估算（保留呼吸余量）"
    };
    ui.set_summary(
        format!(
            "片段 {:.1}–{:.1}s · {:.2}× · 词 {} · 建议 {} · 已选 {} · 预计省 {:.2}s · {wave}",
            report.clip_start,
            report.clip_end,
            report.speed,
            report.words.len(),
            report.suggestions.len(),
            state.selected.len(),
            saved
        )
        .into(),
    );
    ui.set_note(note_text(report).into());
    ui.set_ready(!state.selected.is_empty() && !report.words.is_empty());
}

/// Forgets a report made in a project that is no longer open.
pub(super) fn reset(app: &App) {
    STATE.with_borrow_mut(|state| {
        let epoch = host::project_epoch();
        if state.epoch == epoch {
            return;
        }
        transcript::forget();
        app.global::<SpeechCut>().set_open(false);
        *state = State {
            epoch,
            ..Default::default()
        };
        let ui = app.global::<SpeechCut>();
        ui.set_busy(false);
        ui.set_ready(false);
        ui.set_applied(false);
        ui.set_selected(0);
        ui.set_status("".into());
        ui.set_summary("".into());
        ui.set_note("".into());
        ui.set_words(Default::default());
        ui.set_suggestions(Default::default());
        ui.set_slices(Default::default());
    });
}

/// Loudness and scene-cut heat aligned with the report's sentence order.
/// Missing waveform or scene information simply leaves that signal at zero.
fn analyse_activity(document: &Model, project: &str, report: &Report) -> (Vec<f64>, Vec<f64>) {
    let sentences = concat_host::highlights::sentences_from_report(report);
    let raw_audio: Vec<f64> = doc_view::item(document, report.clip)
        .and_then(|item| doc_view::media_of(document, item))
        .and_then(|media| concat_host::media::peaks(&media.path, None, Some(project)).ok())
        .map(|peaks| {
            sentences
                .iter()
                .map(|sentence| {
                    let (low, high) =
                        peaks.extremes(sentence.start as f32, sentence.end as f32);
                    f64::from(high.abs().max(low.abs()))
                })
                .collect()
        })
        .unwrap_or_default();
    let audio = concat_host::highlights::audio_heat(&raw_audio);
    let cuts: Vec<(f64, f64)> =
        concat_host::scene::analyze(document, Some(report.clip), Default::default())
            .map(|scene| {
                scene
                    .cuts
                    .into_iter()
                    .map(|cut| (cut.source, f64::from(cut.score)))
                    .collect()
            })
            .unwrap_or_default();
    let picture = concat_host::highlights::cut_heat(&sentences, &cuts);
    (audio, picture)
}

fn start_analysis(studio: &mut crate::studio::Studio, app: &App) -> Result<()> {
    studio.flush_commit();
    let session = studio.session.as_ref().ok_or("请先打开工程")?;
    let doc = session.document();
    let project = session.path().to_owned();
    let generation = STATE.with_borrow_mut(|state| {
        state.generation = state.generation.wrapping_add(1);
        state.report = None;
        state.base = Some(doc.clone());
        state.selected.clear();
        state.slices.clear();
        state.audio_heat.clear();
        state.cut_heat.clear();
        state.applied = None;
        state.generation
    });
    {
        let ui = app.global::<SpeechCut>();
        ui.set_busy(true);
        ui.set_ready(false);
        ui.set_applied(false);
        ui.set_selected(0);
        ui.set_summary("".into());
        ui.set_note("".into());
        ui.set_words(Default::default());
        ui.set_suggestions(Default::default());
        ui.set_slices(Default::default());
        ui.set_status("正在分析字幕、波形与画面切换…".into());
    }
    host::spawn_in_project(
        move || -> Result<(Report, Vec<f64>, Vec<f64>)> {
            let report = concat_host::roughcut::analyze(
                &doc,
                Some(project.as_str()),
                None,
                Options::default(),
            )?;
            let (audio_heat, cut_heat) = analyse_activity(&doc, &project, &report);
            Ok((report, audio_heat, cut_heat))
        },
        move |studio, app, _models, result| {
            let latest = STATE.with_borrow(|state| state.generation == generation);
            if !latest {
                return;
            }
            let ui = app.global::<SpeechCut>();
            let current = studio.session.as_ref().map(|session| session.document());
            let same_doc = current.as_ref().is_some_and(|doc| {
                STATE.with_borrow(|state| {
                    state
                        .base
                        .as_ref()
                        .is_some_and(|base| Doc::ptr_eq(base, doc))
                })
            });
            if !same_doc {
                STATE.with_borrow_mut(|state| {
                    state.report = None;
                    state.base = None;
                    state.selected.clear();
                    state.slices.clear();
                    state.audio_heat.clear();
                    state.cut_heat.clear();
                });
                ui.set_busy(false);
                ui.set_ready(false);
                ui.set_selected(0);
                ui.set_words(Default::default());
                ui.set_suggestions(Default::default());
                ui.set_slices(Default::default());
                ui.set_summary("".into());
                ui.set_note("".into());
                ui.set_status("工程已变化，请重新分析".into());
                return;
            }
            match result {
                Ok((report, audio_heat, cut_heat)) => {
                    let empty_words = report.words.is_empty();
                    let suggestions = report.suggestions.len();
                    let selected: BTreeSet<String> = report
                        .suggestions
                        .iter()
                        .map(|suggestion| suggestion.id.clone())
                        .collect();
                    let chosen = selected.len();
                    STATE.with_borrow_mut(|state| {
                        state.report = Some(report);
                        state.selected = selected;
                        state.slices.clear();
                        state.audio_heat = audio_heat;
                        state.cut_heat = cut_heat;
                    });
                    STATE.with_borrow(|state| publish_report(&ui, state));
                    ui.set_busy(false);
                    if empty_words {
                        ui.set_status("未找到已听到的字幕，请先转写并放置字幕".into());
                    } else if suggestions == 0 {
                        ui.set_status("分析完成：没有可自动剪除的冗词或长停顿".into());
                    } else {
                        ui.set_status(
                            format!(
                                "分析完成：{suggestions} 条建议（默认全选 {chosen} 条），可点词语定位或调整勾选后确认粗剪。"
                            )
                            .into(),
                        );
                    }
                }
                Err(error) => {
                    STATE.with_borrow_mut(|state| {
                        state.report = None;
                        state.base = None;
                        state.selected.clear();
                        state.slices.clear();
                    });
                    ui.set_busy(false);
                    ui.set_ready(false);
                    ui.set_selected(0);
                    ui.set_slices(Default::default());
                    ui.set_status(format!("分析失败：{error}").into());
                }
            }
        },
    );
    Ok(())
}

/// Scene split: detects shot changes with ffmpeg on the first/selected
/// clip, then applies all splits as one undoable batch.
fn start_scene_split(studio: &mut crate::studio::Studio, app: &App) -> Result<()> {
    if studio.playing || studio.export.open {
        return Err("请先停止播放并关闭导出窗口".into());
    }
    studio.flush_commit();
    let session = studio.session.as_ref().ok_or("请先打开工程")?;
    let doc = session.document();
    {
        let ui = app.global::<SpeechCut>();
        ui.set_busy(true);
        ui.set_status("正在检测镜头切换点…".into());
    }
    host::spawn_in_project(
        move || concat_host::scene::analyze(&doc, None, concat_host::scene::Options::default()),
        move |studio, app, _models, result| {
            let ui = app.global::<SpeechCut>();
            match result {
                Ok(report) => {
                    if report.cuts.is_empty() {
                        ui.set_busy(false);
                        ui.set_status(
                            report
                                .note
                                .unwrap_or_else(|| "没有检测到明显的镜头切换".to_owned())
                                .into(),
                        );
                        return;
                    }
                    match crate::copilot::apply_scene_splits(studio, &report) {
                        Ok(count) => {
                            ui.set_busy(false);
                            ui.set_status(
                                format!("已按镜头切分 {count} 处，可点撤销或 Ctrl+Z 一次还原。")
                                    .into(),
                            );
                        }
                        Err(error) => {
                            ui.set_busy(false);
                            ui.set_status(format!("按镜头切分失败：{error}").into());
                        }
                    }
                }
                Err(error) => {
                    ui.set_busy(false);
                    ui.set_status(format!("镜头检测失败：{error}").into());
                }
            }
        },
    );
    Ok(())
}

/// AutoCut: reads the clip's waveform (no transcript needed), finds the
/// stretches quieter than a loudness threshold and cuts them all out as one
/// `roughcut` step, undoable with 「撤销整批」 or Ctrl+Z.
fn start_autocut(studio: &mut crate::studio::Studio, app: &App) -> Result<()> {
    if studio.playing || studio.export.open {
        return Err("请先停止播放并关闭导出窗口".into());
    }
    studio.flush_commit();
    let session = studio.session.as_ref().ok_or("请先打开工程")?;
    let doc = session.document();
    let project = session.path().to_owned();
    {
        let ui = app.global::<SpeechCut>();
        ui.set_busy(true);
        ui.set_status("正在按响度分析静音段（无需字幕）…".into());
    }
    host::spawn_in_project(
        move || {
            concat_host::autocut::analyze(
                &doc,
                Some(project.as_str()),
                None,
                concat_host::autocut::Options::default(),
            )
        },
        move |studio, app, _models, result| {
            let ui = app.global::<SpeechCut>();
            ui.set_busy(false);
            let report = match result {
                Ok(report) => report,
                Err(error) => {
                    ui.set_status(format!("响度分析失败：{error}").into());
                    return;
                }
            };
            if report.suggestions.is_empty() {
                let note = report
                    .note
                    .unwrap_or_else(|| "没有找到可剪除的静音段".to_owned());
                ui.set_status(format!("响度分析完成：{note}").into());
                return;
            }
            let count = report.suggestions.len();
            let savings = report.savings;
            let spans: Vec<CutSpan> = match report
                .suggestions
                .iter()
                .map(|suggestion| -> Result<CutSpan> {
                    let from = Tick::from_display_seconds(suggestion.cut_start)
                        .ok_or_else(|| "切段时间超出范围".to_owned())?;
                    let to = Tick::from_display_seconds(suggestion.cut_end)
                        .ok_or_else(|| "切段时间超出范围".to_owned())?;
                    Ok(CutSpan { from, to })
                })
                .collect::<Result<Vec<_>>>()
            {
                Ok(spans) => spans,
                Err(error) => {
                    ui.set_status(error.into());
                    return;
                }
            };
            let before = match studio.session.as_ref().map(|session| session.document()) {
                Some(document) => document,
                None => {
                    ui.set_status("请先打开工程".into());
                    return;
                }
            };
            studio.close_source();
            let _ = studio.apply(Command::RoughCut {
                item: report.clip,
                spans,
            });
            let after = match studio.session.as_ref().map(|session| session.document()) {
                Some(document) => document,
                None => {
                    ui.set_status("请先打开工程".into());
                    return;
                }
            };
            if Doc::ptr_eq(&before, &after) {
                ui.set_status(
                    "未能自动剪除静音：请查看提示（片段需为恒定速度，且静音不能贴着片段首尾）"
                        .into(),
                );
                return;
            }
            STATE.with_borrow_mut(|state| {
                state.applied = Some(after);
                state.report = None;
                state.base = None;
                state.selected.clear();
            });
            ui.set_applied(true);
            ui.set_ready(false);
            ui.set_selected(0);
            ui.set_words(Default::default());
            ui.set_suggestions(Default::default());
            ui.set_summary("".into());
            ui.set_note("".into());
            ui.set_status(
                format!(
                    "已自动剪除 {count} 段静音，预计缩短 {savings:.2} 秒；音画字幕同步，可点「撤销整批」或 Ctrl+Z 一次还原。"
                )
                .into(),
            );
        },
    );
    Ok(())
}

/// Score the current report's sentences for highlight slices and publish
/// them for preview. Nothing in the document changes until the user asks
/// to build the timelines.
fn propose_slices(
    studio: &mut crate::studio::Studio,
    ui: &SpeechCut,
    target: f64,
    count: usize,
) -> Result<()> {
    studio.flush_commit();
    let doc = studio.session.as_ref().ok_or("请先打开工程")?.document();
    let result = STATE.with_borrow_mut(|state| -> Result<usize> {
        let Some(base) = state.base.as_ref() else {
            return Err("请先分析口播片段".into());
        };
        if !Doc::ptr_eq(base, &doc) {
            return Err("工程已变化，请重新分析".into());
        }
        let Some(report) = state.report.as_ref() else {
            return Err("请先分析口播片段".into());
        };
        if report.words.is_empty() {
            return Err("未找到已听到的字幕，请先转写并放置字幕".into());
        }
        let mut sentences = concat_host::highlights::sentences_from_report(report);
        let audio = state.audio_heat.clone();
        let cuts = state.cut_heat.clone();
        concat_host::highlights::apply_heat(&mut sentences, &audio, &cuts);
        let picked = concat_host::highlights::slices(
            &sentences,
            concat_host::highlights::Options { target, count },
        )?;
        let n = picked.len();
        state.slices = picked;
        Ok(n)
    });
    match result {
        Ok(n) => {
            STATE.with_borrow(|state| publish_report(ui, state));
            ui.set_status(
                format!(
                    "已选出 {n} 条约 {:.0} 秒的高光切片（已结合音量热度、镜头切换与笑声/掌声/惊叹词），点击条目可定位预览，确认后生成时间线。",
                    target.clamp(8.0, 180.0)
                )
                .into(),
            );
        }
        Err(error) => {
            STATE.with_borrow_mut(|state| state.slices.clear());
            STATE.with_borrow(|state| publish_report(ui, state));
            ui.set_status(format!("切片失败：{error}").into());
        }
    }
    Ok(())
}

/// Build one new timeline per proposed highlight: the source range on the
/// main lane, its sentences as captions on a caption lane, and a named tab.
fn build_slice_timelines(
    studio: &mut crate::studio::Studio,
    ui: &SpeechCut,
    vertical: bool,
) -> Result<usize> {
    if studio.playing || studio.export.open {
        return Err("请先停止播放并关闭导出窗口".into());
    }
    studio.flush_commit();
    let doc = studio.session.as_ref().ok_or("请先打开工程")?.document();
    let (media, slices) = STATE.with_borrow(
        |state| -> Result<(
            concat_doc::model::MediaId,
            Vec<concat_host::highlights::Slice>,
        )> {
            let Some(base) = state.base.as_ref() else {
                return Err("请先分析口播片段".into());
            };
            if !Doc::ptr_eq(base, &doc) {
                return Err("工程已变化，请重新分析".into());
            }
            let report = state.report.as_ref().ok_or("请先分析口播片段")?;
            if state.slices.is_empty() {
                return Err("请先选择切片时长或数量，生成切片建议".into());
            }
            let item = doc_view::item(&doc, report.clip).ok_or("原片段已不在时间线")?;
            let media = doc_view::media_id(item).ok_or("原片段没有可切片的媒体")?;
            Ok((media, state.slices.clone()))
        },
    )?;
    if doc_view::media(&doc, media).is_none_or(|m| m.kind != MediaKind::Video) {
        return Err("高光切片当前只支持视频片段".into());
    }
    let base_frame = doc_view::sequence(&doc).map(|sequence| sequence.frame.clone());
    let vertical_scale = if vertical {
        doc_view::media(&doc, media)
            .and_then(|media| media.size)
            .and_then(|size| {
                let cw = f64::from(size.width.get());
                let ch = f64::from(size.height.get());
                if cw <= 0.0 || ch <= 0.0 {
                    return None;
                }
                let (tw, th) = (1080.0_f64, 1920.0_f64);
                let fit = (tw / cw).min(th / ch);
                Some((tw / (cw * fit)).max(th / (ch * fit)).clamp(0.05, 8.0))
            })
    } else {
        None
    };
    studio.close_source();
    let mut made = 0usize;
    for slice in &slices {
        let Some(source_from) = TickDur::from_display_seconds(slice.from) else {
            continue;
        };
        let Some(source_to) = TickDur::from_display_seconds(slice.to) else {
            continue;
        };
        if source_to <= source_from {
            continue;
        }
        let _ = studio.apply(Command::AddTimeline);
        let Some(new_doc) = studio.session.as_ref().map(|session| session.document()) else {
            return Err("请先打开工程".into());
        };
        let Some(sequence) = doc_view::showing(&new_doc) else {
            return Err("无法新建切片时间线".into());
        };
        let before_count = doc_view::items(&new_doc).len();
        let before_ids: Vec<ItemId> = doc_view::items(&new_doc)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        let mut commands = vec![Command::AddClipRange {
            media,
            lane: None,
            start: Tick::ZERO,
            source_from,
            source_to: Some(source_to),
            sound_only: false,
            ripple: false,
        }];
        let cues: Vec<Cue> = slice
            .sentences
            .iter()
            .filter_map(|sentence| {
                let start = (sentence.start - slice.from).max(0.0);
                let length = sentence.end - sentence.start;
                if length <= 0.0 || sentence.text.trim().is_empty() {
                    return None;
                }
                Some(Cue {
                    start: Tick::from_display_seconds(start)?,
                    len: doc_view::len(length),
                    words: sentence.text.clone(),
                    times: vec![],
                    heard: None,
                })
            })
            .collect();
        if !cues.is_empty() {
            commands.push(Command::PlaceCaptions {
                lane: None,
                look: concat_host::captions::caption_look(
                    (
                        concat_host::captions::CAPTION_OFFSETS[0],
                        concat_host::captions::CAPTION_SIZES[1],
                    ),
                    None,
                ),
                cues,
            });
        }
        let title: String = slice.title.chars().take(12).collect();
        commands.push(Command::RenameTimeline {
            sequence,
            name: format!("切片{}·{}", slice.index, title),
        });
        let _ = studio.apply(Command::Batch { commands });
        let after = studio.session.as_ref().map(|session| session.document());
        let new_clip = after.as_ref().and_then(|after| {
            doc_view::items(after)
                .into_iter()
                .find(|(id, item)| {
                    !before_ids.contains(id)
                        && matches!(
                            doc_view::kind(after, item),
                            doc_view::Kind::Video | doc_view::Kind::Image
                        )
                })
                .map(|(id, _)| id)
        });
        if let Some(new_clip) = new_clip
            && let Some(after) = after.as_ref()
            && let Some(sequence) = doc_view::showing(after)
            && let Some(frame) = base_frame.clone()
        {
            let mut commands = Vec::new();
            if vertical && vertical_scale.is_some() {
                let mut vertical_frame = frame;
                vertical_frame.width = NonZeroU32::new(1080).unwrap_or(vertical_frame.width);
                vertical_frame.height = NonZeroU32::new(1920).unwrap_or(vertical_frame.height);
                commands.push(Command::SetTimelineVideo {
                    sequence,
                    frame: vertical_frame,
                });
                commands.push(Command::SetClipTransform {
                    item: new_clip,
                    offset_x: Some(0.0),
                    offset_y: Some(0.0),
                    rotation: Some(0.0),
                    scale: vertical_scale,
                    stretch_x: Some(1.0),
                    stretch_y: Some(1.0),
                });
            }
            if !commands.is_empty() {
                let _ = studio.apply(Command::Batch { commands });
            }
        }
        if after
            .as_ref()
            .is_some_and(|after| doc_view::items(after).len() > before_count)
        {
            made += 1;
        }
    }
    if made == 0 {
        return Err("未能生成任何切片时间线，请查看提示或重新分析后重试".into());
    }
    STATE.with_borrow_mut(|state| {
        state.applied = None;
        state.report = None;
        state.base = None;
        state.selected.clear();
        state.slices.clear();
        state.audio_heat.clear();
        state.cut_heat.clear();
    });
    ui.set_applied(false);
    Ok(made)
}

pub(super) fn bind(app: &App) {
    let ui = app.global::<SpeechCut>();
    ui.on_set_single(move |single| {
        host::Shell::with(|shell, app| {
            let mut studio = shell.studio.borrow_mut();
            studio.flush_commit();
            studio.single_caption = if single {
                studio.sole_selection()
            } else {
                None
            };
            studio.publish(&app, &shell.models);
        });
    });
    ui.on_sentence(move |index, subs| {
        host::Shell::with(|shell, app| {
            let mut studio = shell.studio.borrow_mut();
            let ui = app.global::<SpeechCut>();
            if let Err(error) = transcript::change(&mut studio, &ui, index, subs) {
                ui.set_status(error.into());
            }
            studio.publish(&app, &shell.models);
        });
    });
    ui.on_seek(move |seconds| {
        host::Shell::with(|shell, app| {
            let mut studio = shell.studio.borrow_mut();
            studio.seek(seconds);
            studio.publish(&app, &shell.models);
        });
    });
    ui.on_toggle(move |id| {
        let changed = STATE.with_borrow_mut(|state| {
            let Some(report) = &state.report else {
                return false;
            };
            if !report
                .suggestions
                .iter()
                .any(|suggestion| suggestion.id.as_str() == id.as_str())
            {
                return false;
            }
            if !state.selected.remove(id.as_str()) {
                state.selected.insert(id.to_string());
            }
            true
        });
        if changed {
            host::Shell::with(|_, app| {
                let ui = app.global::<SpeechCut>();
                STATE.with_borrow(|state| publish_report(&ui, state));
            });
        }
    });
    ui.on_run(move |action| {
        host::Shell::with(|shell, app| {
            let mut studio = shell.studio.borrow_mut();
            let ui = app.global::<SpeechCut>();
            let action = action.as_str();
            if matches!(action,"transcribe"|"close"|"analyze") {
                transcript::discard(&mut studio);
                ui.set_script(action!="analyze");
                ui.set_open(action!="close");
                if action != "close" {
                    studio.expand_dock_pane(crate::ui::PaneKind::Inspector);
                    app.global::<Rough>().set_open(false);
                }
                STATE.with_borrow_mut(|st| {
                    st.generation=st.generation.wrapping_add(1);
                    st.report=None; st.base=None; st.selected.clear();
                    st.slices.clear();
                });
                ui.set_words(Default::default());
                ui.set_suggestions(Default::default());
                ui.set_slices(Default::default());
                ui.set_summary("".into());
                ui.set_busy(false);
                if action=="transcribe" && let Err(error)=transcript::start(&mut studio,&ui){ui.set_status(error.into());}
                studio.publish(&app,&shell.models);
            }
            if let Some(spec) = action.strip_prefix("slices:") {
                if !ui.get_open() || ui.get_busy() {
                    return;
                }
                let mut bits = spec.split(':');
                let target = bits.next().and_then(|v| v.parse::<f64>().ok()).unwrap_or(30.0);
                let count = bits.next().and_then(|v| v.parse::<usize>().ok()).unwrap_or(3);
                if let Err(error) = propose_slices(&mut studio, &ui, target, count) {
                    ui.set_status(format!("切片失败：{error}").into());
                }
                return;
            }
            if action == "slice-apply" || action == "slice-apply:vertical" {
                if !ui.get_open() || ui.get_busy() {
                    return;
                }
                ui.set_busy(true);
                let vertical = action == "slice-apply:vertical";
                match build_slice_timelines(&mut studio, &ui, vertical) {
                    Ok(made) => {
                        ui.set_busy(false);
                        ui.set_summary("".into());
                        ui.set_note("".into());
                        ui.set_words(Default::default());
                        ui.set_suggestions(Default::default());
                        ui.set_slices(Default::default());
                        ui.set_ready(false);
                        ui.set_selected(0);
                        ui.set_status(
                            if vertical {
                                format!(
                                    "已创建 {made} 条 9:16 竖屏高光切片时间线（1080×1920，画面自动居中填充，原声与字幕已带好）；可在顶部时间线标签切换编辑或导出。"
                                )
                            } else {
                                format!(
                                    "已创建 {made} 条高光切片时间线，每条带原画与字幕；可在顶部时间线标签切换编辑或导出。"
                                )
                            }
                            .into(),
                        );
                    }
                    Err(error) => {
                        ui.set_busy(false);
                        ui.set_status(format!("生成切片失败：{error}").into());
                    }
                }
                studio.publish(&app, &shell.models);
                return;
            }
            match action {
                "analyze" => {
                    if !ui.get_open() {
                        return;
                    }
                    app.global::<Rough>().set_open(false);
                    if ui.get_busy() {
                        return;
                    }
                    if let Err(error) = start_analysis(&mut studio, &app) {
                        ui.set_busy(false);
                        ui.set_ready(false);
                        ui.set_status(error.into());
                    }
                }
                "autocut" => {
                    if ui.get_busy() {
                        return;
                    }
                    if let Err(error) = start_autocut(&mut studio, &app) {
                        ui.set_busy(false);
                        ui.set_status(error.into());
                    }
                }
                "scene-split" => {
                    if ui.get_busy() {
                        return;
                    }
                    if let Err(error) = start_scene_split(&mut studio, &app) {
                        ui.set_busy(false);
                        ui.set_status(error.into());
                    }
                }
                "select-all" | "select-none" => {
                    STATE.with_borrow_mut(|state| {
                        if let Some(report) = &state.report {
                            if action == "select-all" {
                                state.selected = report
                                    .suggestions
                                    .iter()
                                    .map(|suggestion| suggestion.id.clone())
                                    .collect();
                            } else {
                                state.selected.clear();
                            }
                        }
                    });
                    STATE.with_borrow(|state| publish_report(&ui, state));
                }
                "undo" => {
                    let result = STATE.with_borrow_mut(|state| -> Result<()> {
                        let Some(applied) = state.applied.clone() else {
                            return Err("没有可撤销的口播粗剪".into());
                        };
                        let doc = studio
                            .session
                            .as_ref()
                            .ok_or("请先打开工程")?
                            .document();
                        if !Doc::ptr_eq(&applied, &doc) {
                            return Err(
                                "工程已变化，无法整批撤销（可按 Ctrl+Z 逐步撤销）".into()
                            );
                        }
                        studio.close_source();
                        studio.undo();
                        let after = studio
                            .session
                            .as_ref()
                            .ok_or("请先打开工程")?
                            .document();
                        if Doc::ptr_eq(&doc, &after) {
                            return Err("无法撤销上一批口播粗剪".into());
                        }
                        state.applied = None;
                        Ok(())
                    });
                    match result {
                        Ok(()) => {
                            ui.set_applied(false);
                            ui.set_status("已撤销整批口播粗剪，音画与字幕已恢复".into());
                        }
                        Err(error) => ui.set_status(error.into()),
                    }
                    studio.publish(&app, &shell.models);
                }
                "apply" => {
                    let result = STATE.with_borrow_mut(|state| -> Result<(usize, f64)> {
                        if studio.playing || studio.export.open {
                            return Err("请先停止播放并关闭导出窗口".into());
                        }
                        studio.flush_commit();
                        let doc = studio
                            .session
                            .as_ref()
                            .ok_or("请先打开工程")?
                            .document();
                        let Some(base) = state.base.as_ref() else {
                            return Err("请先分析口播片段".into());
                        };
                        if !Doc::ptr_eq(base, &doc) {
                            return Err("工程已变化，请重新分析".into());
                        }
                        let Some(report) = state.report.as_ref() else {
                            return Err("请先分析口播片段".into());
                        };
                        if state.selected.is_empty() {
                            return Err("请至少勾选一条建议".into());
                        }
                        let ids: Vec<String> = state.selected.iter().cloned().collect();
                        let source = report.spans_for(Some(&ids));
                        if source.is_empty() {
                            return Err("所选建议不在当前分析结果中".into());
                        }
                        let spans: Vec<CutSpan> = source
                            .into_iter()
                            .map(|(from, to)| -> Result<CutSpan> {
                                let from = Tick::from_display_seconds(from)
                                    .ok_or_else(|| "切段时间超出范围".to_owned())?;
                                let to = Tick::from_display_seconds(to)
                                    .ok_or_else(|| "切段时间超出范围".to_owned())?;
                                Ok(CutSpan { from, to })
                            })
                            .collect::<Result<Vec<_>>>()?;
                        let clip: ItemId = report.clip;
                        let saved = selected_savings(report, &state.selected);
                        let count = state.selected.len();
                        studio.close_source();
                        // `Studio::apply` answers with a newly made item id; a
                        // cut edits the clip in place and makes none, so the
                        // document itself is what says the cut went in.
                        let _ = studio.apply(Command::RoughCut { item: clip, spans });
                        let after = studio
                            .session
                            .as_ref()
                            .ok_or("请先打开工程")?
                            .document();
                        if Doc::ptr_eq(&doc, &after) {
                            return Err(
                                "未能应用粗剪：请查看提示（切段可能太靠近片段首尾或片段不是恒定速度）"
                                    .into(),
                            );
                        }
                        state.applied = Some(after);
                        state.report = None;
                        state.base = None;
                        state.selected.clear();
                        state.slices.clear();
                        Ok((count, saved))
                    });
                    match result {
                        Ok((count, saved)) => {
                            ui.set_applied(true);
                            ui.set_ready(false);
                            ui.set_selected(0);
                            ui.set_words(Default::default());
                            ui.set_suggestions(Default::default());
                            ui.set_slices(Default::default());
                            ui.set_summary("".into());
                            ui.set_note("".into());
                            ui.set_status(
                                format!(
                                    "已剪除 {count} 处，约缩短 {saved:.2} 秒；画面、分离音频与 heard 字幕同步，可点「撤销整批」一次恢复。"
                                )
                                .into(),
                            );
                        }
                        Err(error) => ui.set_status(error.into()),
                    }
                    studio.publish(&app, &shell.models);
                }
                _ => {}
            }
        });
    });
}
