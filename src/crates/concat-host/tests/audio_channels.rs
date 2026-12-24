// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! W10 audio channels, end to end: a stereo source carrying 440 Hz on the
//! left and 660 Hz on the right is exported through every channel choice,
//! channel swap and mono-to-stereo switch, and each exported channel is
//! read back by frequency. The timeline waveform extractor is then checked
//! against the same exported stereo downmix so the drawn envelope and the
//! heard output cannot drift apart.

use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use concat_doc::commands::{Command, ItemPatch};
use concat_doc::model::{ChannelMix, ChannelSource, Frame, ItemId};
use concat_doc::{Rate, Tick};
use concat_host::dirs::AppDirs;
use concat_host::export::{self, ExportSpec};
use concat_host::session::Session;
use concat_host::titles::Titles;
use concat_host::{media, projects};
use concat_media::peaks::WaveChannel;
use concat_media::{AudioDecoder, AudioOptions, ColorRange, RateMode, SampleFormat, VideoCodec};

const RATE: u32 = 48_000;
const LEFT_HZ: f64 = 440.0;
const RIGHT_HZ: f64 = 660.0;
const LEFT_AMP: f64 = 0.5;
const RIGHT_AMP: f64 = 0.25;

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir =
            std::env::temp_dir().join(format!("concat-channels-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("makes the scratch folder");
        Scratch(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn at(seconds: f64) -> Tick {
    Tick::from_display_seconds(seconds).expect("a place")
}

/// Two seconds of stereo PCM: 440 Hz at half scale on the left and 660 Hz at
/// a quarter scale on the right. Different frequencies make every routing
/// choice measurable, and different levels keep the two sides distinct in
/// the waveform too.
fn stereo_tones(path: &Path) {
    let count = 2 * RATE;
    let mut data = Vec::with_capacity(count as usize * 4);
    for index in 0..count {
        let t = f64::from(index) / f64::from(RATE);
        let left = (LEFT_AMP * (2.0 * std::f64::consts::PI * LEFT_HZ * t).sin() * 32767.0) as i16;
        let right =
            (RIGHT_AMP * (2.0 * std::f64::consts::PI * RIGHT_HZ * t).sin() * 32767.0) as i16;
        data.extend_from_slice(&left.to_le_bytes());
        data.extend_from_slice(&right.to_le_bytes());
    }
    let mut bytes = Vec::with_capacity(44 + data.len());
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&RATE.to_le_bytes());
    bytes.extend_from_slice(&(RATE * 4).to_le_bytes());
    bytes.extend_from_slice(&4u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&(data.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&data);
    std::fs::write(path, bytes).expect("writes the stereo tone wav");
}

struct Studio {
    session: Session,
    titles: Titles,
    exports: PathBuf,
}

impl Studio {
    fn new(root: &Path, name: &str) -> Studio {
        let frame = Frame {
            width: NonZeroU32::new(160).expect("width"),
            height: NonZeroU32::new(90).expect("height"),
            rate: Rate::new(30, 1).expect("rate"),
            ..Frame::hd()
        };
        let info = projects::create(
            root.to_str().expect("utf-8"),
            name,
            frame.width.get(),
            frame.height.get(),
            i64::from(frame.rate.num()),
            i64::from(frame.rate.den()),
            [0, 0, 0, 255],
        )
        .expect("creates the project");
        let session = Session::open_info(&info).expect("opens the project");
        let exports = root.join(format!("{name}-exports"));
        std::fs::create_dir_all(&exports).expect("makes the export folder");
        Studio {
            session,
            titles: Titles::new(&AppDirs::under(&root.join("app"))),
            exports,
        }
    }

    fn import(&mut self, path: &Path) -> concat_doc::model::MediaId {
        let summary = media::probe(path.to_str().expect("utf-8"))
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        self.session
            .apply(&Command::AddMedia {
                media: summary.to_new_media(),
            })
            .expect("adds the media")
            .applied
            .created
            .and_then(|id| id.typed())
            .expect("one media id")
    }

    fn apply(&mut self, command: Command) {
        let what = format!("{command:?}");
        self.session
            .apply(&command)
            .unwrap_or_else(|error| panic!("{what}: {error}"));
    }

    fn set_channels(&mut self, clip: ItemId, mix: ChannelMix) {
        self.apply(Command::UpdateClip {
            item: clip,
            patch: ItemPatch {
                channel_mix: Some(mix.clone()),
                ..ItemPatch::default()
            },
        });
        let document = self.session.document();
        assert_eq!(
            document.items.get(clip).expect("clip").sound.channel_mix,
            mix
        );
    }

    fn export(&mut self, label: &str) -> Vec<f32> {
        let frame = self.session.frame();
        let output = self.exports.join(format!("{label}.mp4"));
        let spec = ExportSpec {
            output: output.to_string_lossy().into_owned(),
            crf: 18,
            preset: "ultrafast".to_owned(),
            codec: VideoCodec::H264,
            ten_bit: false,
            rate_mode: RateMode::Vbr,
            bitrate_kbps: 0,
            color_range: ColorRange::Limited,
            hdr: false,
        };
        let titles = self
            .titles
            .clips(
                &self.session.document(),
                frame.width.get(),
                frame.height.get(),
            )
            .into_iter()
            .map(|title| title.clip)
            .collect();
        let request = export::request(&self.session, &spec, titles);
        let cancel = AtomicBool::new(false);
        let written = export::run(&request, &cancel, |_| {})
            .unwrap_or_else(|error| panic!("{label}: export failed: {error}"));
        let options = AudioOptions {
            rate: RATE,
            channels: 2,
            format: SampleFormat::F32,
            ..AudioOptions::default()
        };
        let mut decoder = AudioDecoder::open(Path::new(&written), &options)
            .unwrap_or_else(|error| panic!("{label}: audio does not open: {error}"));
        decoder
            .collect_f32()
            .unwrap_or_else(|error| panic!("{label}: audio does not decode: {error}"))
    }
}

/// The amplitude of one frequency in one channel over a quarter second of
/// steady tone. 440 and 660 Hz both complete whole cycles in 12000 samples,
/// so the projection has no leakage from the other tone.
fn tone_amplitude(audio: &[f32], channel: usize, frequency: f64) -> f64 {
    let from = RATE as usize / 4;
    let count = RATE as usize / 4;
    let mut re = 0.0;
    let mut im = 0.0;
    for index in 0..count {
        let sample = f64::from(audio[(from + index) * 2 + channel]);
        let phase = 2.0 * std::f64::consts::PI * frequency * index as f64 / f64::from(RATE);
        re += sample * phase.cos();
        im -= sample * phase.sin();
    }
    2.0 * (re * re + im * im).sqrt() / count as f64
}

fn rms(audio: &[f32], channel: usize) -> f64 {
    let samples = audio
        .chunks_exact(2)
        .skip(RATE as usize / 4)
        .take(RATE as usize / 2);
    let energy: f64 = samples
        .map(|frame| {
            let sample = f64::from(frame[channel]);
            sample * sample
        })
        .sum();
    (energy / (RATE as f64 / 2.0)).sqrt()
}

fn assert_loud(audio: &[f32], channel: usize, frequency: f64, expected: f64, label: &str) {
    let got = tone_amplitude(audio, channel, frequency);
    assert!(
        (got - expected).abs() < 0.09,
        "{label}: channel {channel} at {frequency} Hz has amplitude {got:.3}, expected about {expected:.3}"
    );
}

fn assert_quiet(audio: &[f32], channel: usize, frequency: f64, label: &str) {
    let got = tone_amplitude(audio, channel, frequency);
    assert!(
        got < 0.035,
        "{label}: channel {channel} at {frequency} Hz should be silent, has amplitude {got:.3}"
    );
}

/// The mono fold the timeline waveform is drawn from: FFmpeg's stereo-to-mono
/// matrix is 1/sqrt(2) on each side.
fn downmix_peak(audio: &[f32]) -> f32 {
    // The waveform measures the steady section. Ignore AAC priming and
    // startup transients in the exported signal as well.
    audio
        .chunks_exact(2)
        .skip(RATE as usize / 4)
        .take(RATE as usize / 2)
        .map(|frame| ((frame[0] + frame[1]) as f64 * std::f64::consts::FRAC_1_SQRT_2).abs() as f32)
        .fold(0.0f32, f32::max)
}

fn wave_channel_for(mix: &ChannelMix) -> WaveChannel {
    match (mix.source.clone(), mix.mono_to_stereo) {
        (ChannelSource::Left, false) => WaveChannel::Left,
        (ChannelSource::Right, false) => WaveChannel::Right,
        (ChannelSource::Left, true) => WaveChannel::LeftBoth,
        (ChannelSource::Right, true) => WaveChannel::RightBoth,
        _ => WaveChannel::Mix,
    }
}

fn waveform_peak(path: &Path, channel: WaveChannel) -> f32 {
    let peaks = media::peaks_channel(path.to_str().expect("utf-8"), None, None, channel)
        .expect("waveform peaks");
    peaks.max.iter().copied().fold(0.0f32, f32::max)
}

#[test]
fn channel_selection_swap_and_mono_to_stereo_export_and_waveform_agree() {
    let scratch = Scratch::new("end-to-end");
    let wav = scratch.path().join("tones.wav");
    stereo_tones(&wav);

    let mut studio = Studio::new(scratch.path(), "Channels");
    let media = studio.import(&wav);
    studio.apply(Command::AddClipAtFirstFree {
        media,
        start: at(0.0),
    });
    let clip = studio
        .session
        .document()
        .items
        .iter()
        .map(|(id, _)| id)
        .next()
        .expect("the imported clip is on the timeline");

    let cases: Vec<(&str, ChannelMix)> = vec![
        ("stereo", ChannelMix::default()),
        (
            "left",
            ChannelMix {
                source: ChannelSource::Left,
                swap: false,
                mono_to_stereo: false,
            },
        ),
        (
            "right",
            ChannelMix {
                source: ChannelSource::Right,
                swap: false,
                mono_to_stereo: false,
            },
        ),
        (
            "swap",
            ChannelMix {
                source: ChannelSource::Stereo,
                swap: true,
                mono_to_stereo: false,
            },
        ),
        (
            "mono-to-stereo",
            ChannelMix {
                source: ChannelSource::Stereo,
                swap: false,
                mono_to_stereo: true,
            },
        ),
        (
            "left-to-both",
            ChannelMix {
                source: ChannelSource::Left,
                swap: false,
                mono_to_stereo: true,
            },
        ),
        (
            "right-to-both",
            ChannelMix {
                source: ChannelSource::Right,
                swap: false,
                mono_to_stereo: true,
            },
        ),
        (
            "left-swapped",
            ChannelMix {
                source: ChannelSource::Left,
                swap: true,
                mono_to_stereo: false,
            },
        ),
    ];

    for (label, mix) in cases {
        studio.set_channels(clip, mix.clone());
        let audio = studio.export(label);
        match label {
            "stereo" => {
                assert_loud(&audio, 0, LEFT_HZ, LEFT_AMP, label);
                assert_quiet(&audio, 0, RIGHT_HZ, label);
                assert_loud(&audio, 1, RIGHT_HZ, RIGHT_AMP, label);
                assert_quiet(&audio, 1, LEFT_HZ, label);
            }
            "left" => {
                assert_loud(&audio, 0, LEFT_HZ, LEFT_AMP, label);
                assert_quiet(&audio, 0, RIGHT_HZ, label);
                assert!(
                    rms(&audio, 1) < 0.02,
                    "{label}: right output must be silent"
                );
            }
            "right" => {
                assert!(rms(&audio, 0) < 0.02, "{label}: left output must be silent");
                assert_loud(&audio, 1, RIGHT_HZ, RIGHT_AMP, label);
                assert_quiet(&audio, 1, LEFT_HZ, label);
            }
            "swap" => {
                assert_loud(&audio, 0, RIGHT_HZ, RIGHT_AMP, label);
                assert_quiet(&audio, 0, LEFT_HZ, label);
                assert_loud(&audio, 1, LEFT_HZ, LEFT_AMP, label);
                assert_quiet(&audio, 1, RIGHT_HZ, label);
            }
            "mono-to-stereo" => {
                for channel in 0..2 {
                    assert_loud(&audio, channel, LEFT_HZ, LEFT_AMP / 2.0, label);
                    assert_loud(&audio, channel, RIGHT_HZ, RIGHT_AMP / 2.0, label);
                }
            }
            "left-to-both" => {
                for channel in 0..2 {
                    assert_loud(&audio, channel, LEFT_HZ, LEFT_AMP, label);
                    assert_quiet(&audio, channel, RIGHT_HZ, label);
                }
            }
            "right-to-both" => {
                for channel in 0..2 {
                    assert_loud(&audio, channel, RIGHT_HZ, RIGHT_AMP, label);
                    assert_quiet(&audio, channel, LEFT_HZ, label);
                }
            }
            "left-swapped" => {
                assert!(rms(&audio, 0) < 0.02, "{label}: left output must be silent");
                assert_loud(&audio, 1, LEFT_HZ, LEFT_AMP, label);
                assert_quiet(&audio, 1, RIGHT_HZ, label);
            }
            _ => unreachable!(),
        }

        let view = wave_channel_for(&mix);
        let drawn = waveform_peak(&wav, view);
        let heard = downmix_peak(&audio);
        assert!(
            (drawn - heard).abs() < 0.1,
            "{label}: waveform peak {drawn:.3} does not match the exported stereo downmix peak {heard:.3}"
        );
    }
}
