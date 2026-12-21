// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! Analysis readings for Copilot and the inspector: colour scopes off the
//! current composited frame, and loudness of a clip's source window.

use super::*;

impl Studio {
    /// Reads the colour scopes of the frame at `time` (the playhead when
    /// absent), sampled at 320×180 so the reading is quick enough for the
    /// UI thread.
    pub(crate) fn read_scopes(
        &mut self,
        time: Option<f64>,
    ) -> Result<concat_host::scopes::Report, String> {
        let Some((clips, _settings)) = self.preview_clips() else {
            return Err("当前没有打开的工程".to_owned());
        };
        let time = time.unwrap_or_else(|| f64::from(self.playhead)).max(0.0);
        let width = 320;
        let height = 180;
        let frame = doc_view::sequence(self.doc()).map(|sequence| sequence.frame.clone());
        let (color_space, canvas) = frame.map_or(
            (concat_export::ColorSpace::Sdr, [0, 0, 0, 255]),
            |f| {
                (
                    concat_export::ColorSpace::of(&f.color),
                    [f.canvas.r, f.canvas.g, f.canvas.b, f.canvas.a],
                )
            },
        );
        let spec = concat_host::preview::FrameSpec {
            time,
            width,
            height,
            moving: false,
            proxy: false,
            color_space,
            canvas,
            nearest: false,
        };
        let pixels = self
            .host
            .monitor
            .frame(clips, &_settings, spec)?;
        concat_host::scopes::analyze_rgba(width, height, &pixels)
    }

    /// The source file and source-window span (seconds) of `clip`, or the
    /// sole selected clip when absent.
    pub(crate) fn loudness_window(
        &self,
        clip: Option<ItemId>,
    ) -> Result<(String, f64, f64), String> {
        let id = clip
            .or_else(|| doc_view::parse::<ItemId>(&self.sole_selection()?))
            .ok_or_else(|| "请先选中一个带声音的片段".to_owned())?;
        let item = doc_view::item(self.doc(), id).ok_or("没有这个片段")?;
        let Content::Media(cut) = &item.content else {
            return Err("选中的片段不是媒体片段，没有声音可测".to_owned());
        };
        let media = self.doc().media.get(cut.media).ok_or("片段缺少素材信息")?;
        let begin = cut
            .time
            .source_at(item.offset)
            .ok_or("片段没有可读取的源窗口")?;
        let end = cut
            .time
            .source_at(item.offset + item.len)
            .ok_or("片段没有可读取的源窗口")?;
        let ticks = concat_doc::TICKS_PER_SECOND as f64;
        let start = (begin.get() as f64 / ticks).max(0.0);
        let span = ((end.get() - begin.get()) as f64 / ticks).max(0.0);
        Ok((media.path.clone(), start, span))
    }

    /// Measures the loudness of `clip` (or the sole selection) against -14
    /// LUFS using FFmpeg's `loudnorm` meter. Blocking; UI callers run it on
    /// a worker and Copilot calls it from its own tool thread.
    pub(crate) fn read_loudness(
        &self,
        clip: Option<ItemId>,
    ) -> Result<concat_host::qa::Audio, String> {
        let (file, start, span) = self.loudness_window(clip)?;
        concat_host::qa::measure_loudness(
            &file,
            Some(start),
            (span > 0.0).then_some(span),
            -14.0,
        )
    }
}

/// One-line reading for the scopes panel: the luma numbers an editor checks
/// first, plus mean saturation and how much of the frame sits on either
/// clipping limit.
pub(crate) fn scopes_summary(report: &concat_host::scopes::Report) -> String {
    format!(
        "亮度 {min}–{max} · 均值 {mean:.0} · P05 {p05} / P50 {p50} / P95 {p95} · 饱和 {sat:.2} · 高光剪切 {hi:.1}% · 暗部剪切 {lo:.1}%",
        min = report.luma_min,
        max = report.luma_max,
        mean = report.luma_mean,
        p05 = report.luma_p05,
        p50 = report.luma_p50,
        p95 = report.luma_p95,
        sat = report.saturation_mean,
        hi = report.highlights_clipped * 100.0,
        lo = report.shadows_clipped * 100.0,
    )
}

/// SVG path commands (100 × 100 viewbox) for the three scopes panels: a
/// filled luma histogram, a luma waveform of vertical bands, and a
/// vectorscope of small squares for the occupied chroma cells.
pub(crate) fn scope_paths(report: &concat_host::scopes::Report) -> (String, String, String) {
    let mut histogram = String::from("M 0 100");
    let bins = report.histogram.len().max(1);
    for (index, value) in report.histogram.iter().enumerate() {
        let x = (index as f64 + 0.5) * 100.0 / bins as f64;
        let y = 100.0 - value.clamp(0.0, 1.0) * 98.0;
        histogram.push_str(&format!(" L {x:.2} {y:.2}"));
    }
    histogram.push_str(" L 100 100 Z");

    let mut waveform = String::new();
    let columns = report.waveform.len().max(1);
    for (index, band) in report.waveform.iter().enumerate() {
        let x = (index as f64 + 0.5) * 100.0 / columns as f64;
        let top = 100.0 - f64::from(band.max) / 255.0 * 100.0;
        let bottom = 100.0 - f64::from(band.min) / 255.0 * 100.0;
        waveform.push_str(&format!(" M {x:.2} {top:.2} L {x:.2} {bottom:.2}"));
    }

    let mut vectorscope = String::new();
    let side = 32usize;
    let cell = 100.0 / side as f64;
    for (index, value) in report.vectorscope.iter().enumerate() {
        if *value <= 0.02 {
            continue;
        }
        let x = (index % side) as f64 * cell;
        let y = (index / side) as f64 * cell;
        let size = 1.2;
        vectorscope.push_str(&format!(
            " M {x:.2} {y:.2} h {size:.2} v {size:.2} h -{size:.2} Z"
        ));
    }
    (histogram, waveform, vectorscope)
}

/// One-line reading for the loudness panel under a sound clip.
pub(crate) fn loudness_summary(audio: &concat_host::qa::Audio) -> String {
    format!(
        "综合响度 {:.1} LUFS · 真峰值 {:.1} dBTP · 响度范围 {:.1} LU · {}（目标 {:.0} LUFS）",
        audio.integrated_lufs,
        audio.true_peak_db,
        audio.loudness_range,
        if audio.clipping { "已削波" } else { "未削波" },
        audio.target_lufs,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report() -> concat_host::scopes::Report {
        // 2×1 frame: mid grey and a bright orange pixel.
        let pixels = [128, 128, 128, 255, 250, 180, 40, 255];
        concat_host::scopes::analyze_rgba(2, 1, &pixels).unwrap()
    }

    #[test]
    fn scope_paths_are_svg_paths_for_all_three_panels() {
        let (histogram, waveform, vectorscope) = scope_paths(&report());
        assert!(histogram.starts_with("M 0 100"));
        assert!(histogram.ends_with("Z"));
        assert!(waveform.starts_with(" M "));
        assert!(waveform.contains(" L "));
        assert!(vectorscope.contains(" Z"));
    }

    #[test]
    fn scope_summary_names_the_luma_numbers() {
        let text = scopes_summary(&report());
        assert!(text.contains("亮度"));
        assert!(text.contains("P50"));
        assert!(text.contains("高光剪切"));
    }

    #[test]
    fn loudness_summary_reports_lufs_peak_and_clipping() {
        let audio = concat_host::qa::Audio {
            integrated_lufs: -14.2,
            true_peak_db: -1.1,
            loudness_range: 6.4,
            target_lufs: -14.0,
            clipping: false,
        };
        let text = loudness_summary(&audio);
        assert!(text.contains("-14.2 LUFS"));
        assert!(text.contains("-1.1 dBTP"));
        assert!(text.contains("未削波"));
    }
}