// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! Scope readings for the colour page: a luma histogram, a luma waveform
//! and a vectorscope, measured from one composited RGBA frame. The numbers
//! and compact grids are what the API returns and what the panel draws.

use serde::{Deserialize, Serialize};

/// One column of the luma waveform: the darkest and brightest sample in it.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WaveBand {
    /// Lowest luma in the column, 0..=255.
    pub min: u8,
    /// Highest luma in the column, 0..=255.
    pub max: u8,
}

/// What the scopes read off one frame.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    /// Width of the measured frame.
    pub width: u32,
    /// Height of the measured frame.
    pub height: u32,
    /// Lowest luma in the frame, on a 0..=255 scale.
    pub luma_min: u8,
    /// Highest luma in the frame.
    pub luma_max: u8,
    /// Mean luma in the frame.
    pub luma_mean: f64,
    /// Fifth-percentile luma.
    pub luma_p05: u8,
    /// Median luma.
    pub luma_p50: u8,
    /// Ninety-fifth-percentile luma.
    pub luma_p95: u8,
    /// Mean saturation (0 = grey, 1 = fully saturated).
    pub saturation_mean: f64,
    /// Share of pixels at or above 250 luma, 0..=1.
    pub highlights_clipped: f64,
    /// Share of pixels at or below 5 luma, 0..=1.
    pub shadows_clipped: f64,
    /// 64 bins, each scaled to its own peak (0..=1).
    pub histogram: Vec<f64>,
    /// 64 columns of luma min/max.
    pub waveform: Vec<WaveBand>,
    /// 32 · 32 Cb/Cr occupancy grid, scaled to its peak (0..=1), row-major.
    pub vectorscope: Vec<f64>,
}

/// Compact colour statistics used by auto-grade and match-to-reference.
/// Deliberately separate from [`Report`] so the public scope schema stays
/// unchanged while grading gets the channel means it needs.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ColorStats {
    /// Median luma, 0..=255.
    pub luma_p50: f64,
    /// Fifth-percentile luma, 0..=255.
    pub luma_p05: f64,
    /// Ninety-fifth-percentile luma, 0..=255.
    pub luma_p95: f64,
    /// Mean HSV-style saturation, 0..=1.
    pub saturation_mean: f64,
    /// Mean red channel, 0..=1.
    pub red_mean: f64,
    /// Mean green channel, 0..=1.
    pub green_mean: f64,
    /// Mean blue channel, 0..=1.
    pub blue_mean: f64,
}

/// Measures the compact grading statistics of an RGBA frame.
pub fn analyze_color(width: u32, height: u32, pixels: &[u8]) -> Result<ColorStats, String> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 {
        return Err("The frame has no pixels to measure.".to_owned());
    }
    if pixels.len() < w * h * 4 {
        return Err("The frame's pixel buffer is shorter than its size.".to_owned());
    }
    let mut luma_hist = [0u64; 256];
    let mut r_sum = 0f64;
    let mut g_sum = 0f64;
    let mut b_sum = 0f64;
    let mut sat_sum = 0f64;
    let total = (w * h) as u64;
    for pixel in pixels.chunks_exact(4).take(total as usize) {
        let (r, g, b) = (
            pixel[0] as f64 / 255.0,
            pixel[1] as f64 / 255.0,
            pixel[2] as f64 / 255.0,
        );
        let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        let value = (luma * 255.0).round().clamp(0.0, 255.0) as u8;
        luma_hist[value as usize] += 1;
        r_sum += r;
        g_sum += g;
        b_sum += b;
        let mx = r.max(g).max(b);
        let mn = r.min(g).min(b);
        sat_sum += if mx > 1e-6 { (mx - mn) / mx } else { 0.0 };
    }
    let mut cumulative = [0u64; 256];
    let mut running = 0u64;
    for (i, count) in luma_hist.iter().enumerate() {
        running += count;
        cumulative[i] = running;
    }
    let count = total.max(1) as f64;
    Ok(ColorStats {
        luma_p05: f64::from(percentile(&cumulative, total, 0.05)),
        luma_p50: f64::from(percentile(&cumulative, total, 0.50)),
        luma_p95: f64::from(percentile(&cumulative, total, 0.95)),
        saturation_mean: sat_sum / count,
        red_mean: r_sum / count,
        green_mean: g_sum / count,
        blue_mean: b_sum / count,
    })
}

fn percentile(cumulative: &[u64], total: u64, fraction: f64) -> u8 {
    if total == 0 {
        return 0;
    }
    let target = (total as f64 * fraction).ceil() as u64;
    let mut running = 0u64;
    for (index, count) in cumulative.iter().enumerate() {
        running += *count;
        if running >= target {
            return index as u8;
        }
    }
    255
}

/// Reads the scopes of an RGBA frame (`width * height * 4` bytes).
pub fn analyze_rgba(width: u32, height: u32, pixels: &[u8]) -> Result<Report, String> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 {
        return Err("The frame has no pixels to measure.".to_owned());
    }
    if pixels.len() < w * h * 4 {
        return Err("The frame's pixel buffer is shorter than its size.".to_owned());
    }
    let mut luma_hist = [0u64; 256];
    let mut wave_min = [255u8; 64];
    let mut wave_max = [0u8; 64];
    let mut wave_any = [false; 64];
    let mut vector = vec![0u64; 32 * 32];

    let mut luma_sum = 0f64;
    let mut sat_sum = 0f64;
    let mut high = 0u64;
    let mut low = 0u64;
    let total = (w * h) as u64;

    for y in 0..h {
        for x in 0..w {
            let at = (y * w + x) * 4;
            let (r, g, b) = (
                pixels[at] as f64 / 255.0,
                pixels[at + 1] as f64 / 255.0,
                pixels[at + 2] as f64 / 255.0,
            );
            let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            let value = (luma * 255.0).round().clamp(0.0, 255.0) as u8;
            luma_hist[value as usize] += 1;
            luma_sum += luma * 255.0;
            if value <= 5 {
                low += 1;
            }
            if value >= 250 {
                high += 1;
            }
            let mx = r.max(g).max(b);
            let mn = r.min(g).min(b);
            let sat = if mx > 1e-6 { (mx - mn) / mx } else { 0.0 };
            sat_sum += sat;

            let slot = (x * 64) / w;
            if !wave_any[slot] {
                wave_any[slot] = true;
                wave_min[slot] = value;
                wave_max[slot] = value;
            } else {
                wave_min[slot] = wave_min[slot].min(value);
                wave_max[slot] = wave_max[slot].max(value);
            }

            // Rec. 709 chroma planes, centred so neutral lands mid-grid.
            let cb = (b - luma) / 1.8556;
            let cr = (r - luma) / 1.5748;
            let vx = (((cb + 0.5).clamp(0.0, 1.0)) * 31.0).round() as usize;
            let vy = (((cr + 0.5).clamp(0.0, 1.0)) * 31.0).round() as usize;
            vector[vy * 32 + vx] += 1;
        }
    }
    // Recompute quantiles and the scaled scope grids from the histogram.
    let mut cumulative = [0u64; 256];
    let mut running = 0u64;
    for (i, count) in luma_hist.iter().enumerate() {
        running += *count;
        cumulative[i] = running;
    }
    let peak = histogram_peak(&luma_hist).max(1) as f64;
    let histogram: Vec<f64> = luma_hist
        .chunks(4)
        .map(|bin| bin.iter().sum::<u64>() as f64 / peak)
        .collect();
    let waveform: Vec<WaveBand> = (0..64)
        .map(|i| WaveBand {
            min: if wave_any[i] { wave_min[i] } else { 0 },
            max: if wave_any[i] { wave_max[i] } else { 0 },
        })
        .collect();
    let vector_peak = vector.iter().copied().max().unwrap_or(1).max(1) as f64;
    let vectorscope: Vec<f64> = vector
        .iter()
        .map(|count| (*count as f64 / vector_peak * 1000.0).round() / 1000.0)
        .collect();

    let mut luma_min = 0u8;
    let mut luma_max = 255u8;
    for (i, count) in luma_hist.iter().enumerate() {
        if *count > 0 {
            luma_min = i as u8;
            break;
        }
    }
    for (i, count) in luma_hist.iter().enumerate().rev() {
        if *count > 0 {
            luma_max = i as u8;
            break;
        }
    }

    Ok(Report {
        width,
        height,
        luma_min,
        luma_max,
        luma_mean: luma_sum / total as f64,
        luma_p05: percentile(&cumulative, total, 0.05),
        luma_p50: percentile(&cumulative, total, 0.50),
        luma_p95: percentile(&cumulative, total, 0.95),
        saturation_mean: sat_sum / total as f64,
        highlights_clipped: high as f64 / total as f64,
        shadows_clipped: low as f64 / total as f64,
        histogram,
        waveform,
        vectorscope,
    })
}

fn histogram_peak(hist: &[u64; 256]) -> u64 {
    hist.chunks(4)
        .map(|bin| bin.iter().sum::<u64>())
        .max()
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn black_and_white_land_at_the_ends() {
        let pixels = [0, 0, 0, 255, 255, 255, 255, 255];
        let report = analyze_rgba(2, 1, &pixels).unwrap();
        assert_eq!(report.luma_min, 0);
        assert_eq!(report.luma_max, 255);
        assert!((report.luma_mean - 127.5).abs() < 0.01);
        assert!((report.shadows_clipped - 0.5).abs() < 0.001);
        assert!((report.highlights_clipped - 0.5).abs() < 0.001);
        assert_eq!(report.histogram.len(), 64);
        assert_eq!(report.waveform.len(), 64);
        assert_eq!(report.vectorscope.len(), 32 * 32);
    }

    #[test]
    fn a_red_frame_reads_as_saturated() {
        let pixels = [255, 0, 0, 255];
        let report = analyze_rgba(1, 1, &pixels).unwrap();
        assert!((report.saturation_mean - 1.0).abs() < 0.001);
        assert!(report.luma_max <= 60);
        assert_eq!(report.luma_p50, report.luma_max);
    }

    #[test]
    fn a_short_buffer_is_refused() {
        assert!(analyze_rgba(2, 2, &[0; 4]).is_err());
    }

    #[test]
    fn color_stats_measure_channel_means_and_luma() {
        let pixels = [
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 128, 128, 128, 255,
        ];
        let stats = analyze_color(2, 2, &pixels).unwrap();
        assert!((stats.red_mean - 0.375).abs() < 0.01);
        assert!((stats.green_mean - 0.375).abs() < 0.01);
        assert!((stats.blue_mean - 0.375).abs() < 0.01);
        assert!(stats.luma_p50 > 0.0);
    }
}
