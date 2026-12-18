// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! The FFmpeg filter-chain builder for audio filters. Pictures are drawn by
//! their packages' shaders on the GPU; sound is still FFmpeg's.
//!
//! The chains come from the effect catalogue (`concat-effects`): every
//! built-in audio filter is a package whose manifest carries its template,
//! and whose fixtures pin the exact string at its default, minimum and
//! maximum settings. What this module owns is the seam the exporter calls
//! through.

use concat_doc::model::{ChannelMix, ChannelSource};
use concat_effects::AppliedFilter;
use concat_effects::Catalogue;

/// The complete FFmpeg *audio* filter string for a clip's filters, or the
/// empty string if it has none. Filters apply in the order they were added:
/// EQ before a limiter is a different sound from the reverse.
pub fn audio_filter_chain(filters: &[AppliedFilter]) -> String {
    Catalogue::builtin().audio_chain(filters)
}

/// The channel selection, swap and mono-to-stereo mapping, as a filter
/// placed before a clip's own audio filters. The stereo layout is enforced
/// first, so mono files take part with both virtual sides and surround
/// files are brought down before being picked from. The default stereo
/// pass-through has no filter, so old projects render byte-for-byte as
/// before.
pub fn channel_chain(mix: &ChannelMix) -> String {
    let mono = match mix.source {
        ChannelSource::Stereo => "0.5*c0+0.5*c1",
        ChannelSource::Left => "c0",
        ChannelSource::Right => "c1",
        ChannelSource::Unknown(_) => return String::new(),
    };
    let (mut left, mut right) = if mix.mono_to_stereo {
        (mono, mono)
    } else {
        match mix.source {
            ChannelSource::Stereo => ("c0", "c1"),
            ChannelSource::Left => ("c0", "0*c1"),
            ChannelSource::Right => ("0*c1", "c1"),
            ChannelSource::Unknown(_) => return String::new(),
        }
    };
    if mix.swap {
        std::mem::swap(&mut left, &mut right);
    }
    if matches!(mix.source, ChannelSource::Stereo) && !mix.swap && !mix.mono_to_stereo {
        return String::new();
    }
    format!("aformat=channel_layouts=stereo,pan=stereo|c0={left}|c1={right}")
}

/// A clip's channel mapping first, then its own filters.
pub fn sound_chain(mix: &ChannelMix, filters: &[AppliedFilter]) -> String {
    let channels = channel_chain(mix);
    let effects = audio_filter_chain(filters);
    match (channels.is_empty(), effects.is_empty()) {
        (true, _) => effects,
        (false, true) => channels,
        (false, false) => format!("{channels},{effects}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn applied(id: &str) -> AppliedFilter {
        AppliedFilter::new(id)
    }

    #[test]
    fn the_exporter_reaches_the_built_in_catalogue() {
        assert_eq!(
            audio_filter_chain(&[applied("echo")]),
            "aecho=0.8:0.85:250:0.40"
        );
        assert_eq!(audio_filter_chain(&[]), "");
    }

    #[test]
    fn channel_chain_maps_selection_swap_and_mono_to_stereo() {
        use concat_doc::model::ChannelSource;
        let mix = |source, swap, mono_to_stereo| ChannelMix {
            source,
            swap,
            mono_to_stereo,
        };
        assert_eq!(channel_chain(&ChannelMix::default()), "");
        assert_eq!(
            channel_chain(&mix(ChannelSource::Left, false, false)),
            "aformat=channel_layouts=stereo,pan=stereo|c0=c0|c1=0*c1"
        );
        assert_eq!(
            channel_chain(&mix(ChannelSource::Right, false, false)),
            "aformat=channel_layouts=stereo,pan=stereo|c0=0*c1|c1=c1"
        );
        assert_eq!(
            channel_chain(&mix(ChannelSource::Stereo, true, false)),
            "aformat=channel_layouts=stereo,pan=stereo|c0=c1|c1=c0"
        );
        assert_eq!(
            channel_chain(&mix(ChannelSource::Stereo, false, true)),
            "aformat=channel_layouts=stereo,pan=stereo|c0=0.5*c0+0.5*c1|c1=0.5*c0+0.5*c1"
        );
        assert_eq!(
            channel_chain(&mix(ChannelSource::Left, false, true)),
            "aformat=channel_layouts=stereo,pan=stereo|c0=c0|c1=c0"
        );
        assert_eq!(
            channel_chain(&mix(ChannelSource::Right, false, true)),
            "aformat=channel_layouts=stereo,pan=stereo|c0=c1|c1=c1"
        );
        assert_eq!(
            channel_chain(&mix(ChannelSource::Left, true, false)),
            "aformat=channel_layouts=stereo,pan=stereo|c0=0*c1|c1=c0"
        );
        assert_eq!(
            sound_chain(&mix(ChannelSource::Left, false, true), &[applied("echo")]),
            "aformat=channel_layouts=stereo,pan=stereo|c0=c0|c1=c0,aecho=0.8:0.85:250:0.40"
        );
    }
}
