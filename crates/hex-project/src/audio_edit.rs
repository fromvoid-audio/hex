//! Saved musical audio metadata. Processing roots are immutable; editing a crop
//! never restarts resampling, grains, analysis or fades at the crop boundary.
use crate::{BeatTime, Clip, ClipFade, Invalid, TempoMap, TrimEdge};
use std::sync::Arc;

mod content;
mod outer_fade;
pub use outer_fade::ProjectedOuterAudioFade;
pub(crate) use outer_fade::retain_outer_fade_crop_context;
mod prefix;
pub(crate) use prefix::extend_frame_left;
mod timing;
pub use content::AudioContentView;
pub use timing::AudioClipTiming;

pub const MAX_AUDIO_POINTS: usize = 1_024;
pub const MAX_AUDIO_DOMAIN_FRAMES: u64 = 16_777_216;
/// Virtual frame horizon for an Arrangement event root that can be read as
/// occupied spans. It bounds editor coordinates, not allocation or DSP work.
pub const MAX_SPARSE_AUDIO_TIMELINE_FRAMES: u64 = 1 << 36;

/// Refusal for an edit whose whole root must fit the bounded resident transform
/// workspace (processed reverse, pitch, warp and stretch; #4145). Durations are
/// `MAX_AUDIO_DOMAIN_FRAMES / rate` rounded down for common project rates, so
/// the static message stays exact; other rates name the frame cap instead.
pub(crate) fn transform_domain_limit(sample_rate: u32) -> Invalid {
    Invalid(match sample_rate {
        44_100 => {
            "processed reverse, pitch, warp and stretch support clips up to about 6:20 at 44.1 khz; trim or split the clip first"
        }
        48_000 => {
            "processed reverse, pitch, warp and stretch support clips up to about 5:49 at 48 khz; trim or split the clip first"
        }
        88_200 => {
            "processed reverse, pitch, warp and stretch support clips up to about 3:10 at 88.2 khz; trim or split the clip first"
        }
        96_000 => {
            "processed reverse, pitch, warp and stretch support clips up to about 2:54 at 96 khz; trim or split the clip first"
        }
        176_400 => {
            "processed reverse, pitch, warp and stretch support clips up to about 1:35 at 176.4 khz; trim or split the clip first"
        }
        192_000 => {
            "processed reverse, pitch, warp and stretch support clips up to about 1:27 at 192 khz; trim or split the clip first"
        }
        _ => {
            "processed reverse, pitch, warp and stretch support clips up to 16777216 frames; trim or split the clip first"
        }
    })
}

/// A retained domain whose crop selects no frames; distinct from the size limit.
pub(crate) const EMPTY_DOMAIN_CROP: Invalid = Invalid("audio domain crop selects no frames");
pub const SOURCE_GAIN_UNITY: u32 = 65_536;
pub const MAX_SOURCE_GAIN: u32 = SOURCE_GAIN_UNITY * 4;

/// Captured Arrangement import policy. Beats uses source-local default markers
/// at the current project tempo; it does not claim tempo or transient detection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AudioImportWarp {
    #[default]
    Off,
    Beats,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceGainPoint {
    /// Absolute project-rate frame in the original decoded source.
    pub frame: u64,
    /// Unsigned Q16.16 linear gain, including exact zero and unity; maximum 4.
    pub gain_q16: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WarpMarker {
    pub source_frame: u64,
    /// Local quarter-note beat in one declared source region, beginning at zero.
    pub beat: BeatTime,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BeatsPreserve {
    Transients,
    Division(BeatTime),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BeatsTail {
    Off,
    Forward,
    Alternating,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WarpMode {
    RePitch,
    Beats {
        preserve: BeatsPreserve,
        tail: BeatsTail,
        decay: u8,
    },
    Tones {
        grain_ms: u16,
    },
    Texture {
        grain_ms: u16,
        fluctuation: u8,
        seed: u64,
    },
    Complex,
    ComplexPro {
        formants: u8,
        envelope: u16,
    },
}
impl WarpMode {
    pub fn validate(self) -> Result<(), Invalid> {
        match self {
            Self::Beats {
                preserve, decay, ..
            } => {
                if decay > 100 {
                    return Err(Invalid("transient decay must be within 0..100"));
                }
                if let BeatsPreserve::Division(beat) = preserve
                    && (beat.raw() == 0 || beat.raw() > BeatTime::ONE.raw() * 16)
                {
                    return Err(Invalid("beat preserve division must be within 0..16 beats"));
                }
            }
            Self::Tones { grain_ms } | Self::Texture { grain_ms, .. } => {
                if !(8..=200).contains(&grain_ms) {
                    return Err(Invalid("grain size must be within 8..200 ms"));
                }
                if let Self::Texture { fluctuation, .. } = self
                    && fluctuation > 100
                {
                    return Err(Invalid("grain fluctuation must be within 0..100"));
                }
            }
            Self::ComplexPro { formants, envelope } => {
                if formants > 100 || !(32..=512).contains(&envelope) {
                    return Err(Invalid(
                        "formants must be within 0..100 and envelope within 32..512",
                    ));
                }
            }
            Self::RePitch | Self::Complex => {}
        }
        Ok(())
    }
}
/// Versioned source reconstruction law for this content's pitch/warp render.
/// Each law's output is fixed once shipped; new content uses the newest law.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WarpResampler {
    /// Frozen 64-tap Blackman law that rendered every warp/pitch before v2.
    V1,
    /// Rate-scaled Kaiser law with a stopband at the output Nyquist.
    #[default]
    V2,
}
impl WarpResampler {
    /// Law implied when saved content does not name one. Content that reads
    /// fractional source positions (pitch or warp) was authored under v1 and
    /// keeps it. Other content reads integer positions at unity rate, which both
    /// laws reproduce exactly, so it takes the current default.
    pub fn implied(pitch_cents: i16, warp_enabled: bool) -> Self {
        if pitch_cents != 0 || warp_enabled {
            Self::V1
        } else {
            Self::V2
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WarpSettings {
    pub mode: WarpMode,
    pub markers: Vec<WarpMarker>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioDomainClock {
    Frames(u64),
    /// Authored musical extent. Preparation resolves an output-frame domain;
    /// unwarped sources still advance at their declared playback rate.
    Beats(BeatTime),
}
impl AudioDomainClock {
    pub fn length(self) -> u64 {
        match self {
            Self::Frames(length) => length,
            Self::Beats(length) => length.raw(),
        }
    }
}

/// Frozen projection for an output fade. The signed project origin is technical
/// context only; authored placement/source/crop coordinates stay nonnegative.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioFadeProjection {
    pub tempo: TempoMap,
    /// Outer retains this original author reference through crops and prefixes.
    /// LegacyRoot keeps its historical captured-root projection semantics.
    pub origin_beat_raw: i128,
    /// LegacyRoot: root-local fade start. Outer: full consumed raw beat ticks;
    /// subtract domain.fade_start to get signed unwrapped displacement. For
    /// Outer at most one of these two unsigned distances may be nonzero.
    pub local_start_raw: u64,
}
/// Finite musical source read retained independently of event destinations.
/// Both fields use raw quarter-note beat ticks. The source origin translates
/// with the clip, and source zero stays fixed when the destination grows left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MusicalEventSource {
    pub zero_in_destination: u64,
    pub length: BeatTime,
}

/// Immutable authored processing content, independent of an instance's crop,
/// loop phase and fade. Retained event roots never refer back to live aliases.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioClipContent {
    pub events: Option<Arc<crate::AudioEvents>>,
    pub musical_event_source: Option<MusicalEventSource>,
    pub source_offset: u64,
    pub source_length: u64,
    pub clock: AudioDomainClock,
    pub pitch_cents: i16,
    /// Authored original tempo, independent of project tempo and manual edge stretch.
    pub sample_bpm: Option<crate::Tempo>,
    pub warp: Option<WarpSettings>,
    pub warp_enabled: bool,
    pub source_gain: Vec<SourceGainPoint>,
    /// Law used by the root pitch/warp render. Directed content views carry
    /// their own law in [`AudioContentView::read_resampler`].
    pub warp_resampler: WarpResampler,
}
impl AudioClipContent {
    /// A composite has no single media clock. Its envelope follows the
    /// assembled frame timeline, including silence between retained events.
    pub fn grouped_gain_frames(&self) -> Option<u64> {
        self.events
            .as_ref()
            .filter(|events| !events.sources.is_empty())
            .map(|_| self.clock.length())
    }

    /// True when the stored law differs from [`WarpResampler::implied`], so a
    /// saved document must name it explicitly.
    pub fn has_explicit_warp_resampler(&self) -> bool {
        self.warp_resampler != WarpResampler::implied(self.pitch_cents, self.warp_enabled)
    }
}

/// Clock that authors an instance-owned clip fade. Historical projects keep
/// their retained-root law. An Outer fade uses unwrapped destination age.
/// Commands adopting the new law and the saved-format marker are separate
/// from the validity checks for restored Outer shapes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AudioClipFadeClock {
    LegacyRoot,
    Outer,
}
impl AudioClipFadeClock {
    /// Refuse Outer at a consumer that only owns the legacy processing-root law.
    pub fn require_supported(self) -> Result<(), Invalid> {
        match self {
            Self::LegacyRoot => Ok(()),
            Self::Outer => Err(Invalid("outer clip fades are not supported yet")),
        }
    }
}

/// Effective processing domain with instance-owned loop and fade settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioClipDomain {
    pub content: Arc<AudioClipContent>,
    pub source_phase: u64,
    pub looping: bool,
    pub fade: ClipFade,
    pub fade_clock: AudioClipFadeClock,
    /// LegacyRoot: retained root fade start. Outer: before-envelope distance,
    /// in frames for a frame domain or raw beat ticks for a musical domain.
    /// An Outer frame domain never combines a nonzero offset and prefix.
    pub fade_start: u64,
    pub fade_projection: Option<AudioFadeProjection>,
}
impl std::ops::Deref for AudioClipDomain {
    type Target = AudioClipContent;
    fn deref(&self) -> &Self::Target {
        &self.content
    }
}
impl std::ops::DerefMut for AudioClipDomain {
    fn deref_mut(&mut self) -> &mut Self::Target {
        Arc::make_mut(&mut self.content)
    }
}

/// Immutable original processing projection; never media or prepared PCM custody.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioProcessingProjection {
    pub tempo: Arc<TempoMap>,
    pub origin_beat_raw: i128,
}

/// A crop of a retained full processing root. View units follow `domain.clock`.
/// Live musical placement derives frame caches from the project map. A frozen
/// projection retains the old processing map and uses Clip::start as its frame
/// destination; its source/crop/loop/fade coordinates remain unchanged.
/// A section override is legal only with `AudioClipTiming::Musical`; the
/// `Frozen` variant owns its complete processing clock without an override or
/// residuals. Frame destination displacement never changes source coordinates.
/// With an outer placement, the retained projection also owns its full repeat/
/// directed read clock. Live musical endpoints plus residuals remain validated
/// independently; translating a saved frame clock never re-quantizes its seams.
/// A longer `repeat_period` adds silence after the audible crop. It is valid
/// only for an undirected frame-clock repeat; the retained source is unchanged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioClipEdit {
    /// Complete frame-clock repeat period when longer than the retained audible span.
    pub repeat_period: Option<u64>,
    /// Directed finite outer read law; source processing and editable settings stay live.
    pub content_view: Option<AudioContentView>,
    /// Complete source processing retained after structural song relocation.
    /// Only Musical timing may carry this override; Frozen owns its own clock.
    pub processing_projection: Option<Arc<AudioProcessingProjection>>,
    /// Explicit nearest-frame phase residuals, each bounded to one sample.
    pub placement_start_offset: i8,
    pub placement_end_offset: i8,
    pub domain: Arc<AudioClipDomain>,
    pub view_start: u64,
    pub view_end: u64,
    /// Retained dimmed loop brace `[start, end)` when the clip is unlooped and
    /// its loop markers differ from `view_start..view_end`.
    pub loop_range: Option<(u64, u64)>,
    /// Positive ticks before `view_start` where a `Repeat` view begins reading
    /// (`play_start = view_start - lead_in`), allowing a lead-in into the loop.
    /// Valid only with `placement.mode == AudioViewMode::Repeat`,
    /// `cycle_phase == 0`, `repeat_period.is_none()`, and `content_view.is_none()`.
    pub repeat_lead_in: Option<u64>,
    pub timing: AudioClipTiming,
    pub placement: Option<AudioViewPlacement>,
}

mod anchor;
mod beat_grid;
mod projection;
mod queries;
mod validate;
pub use projection::{
    ProjectedAudioFade, audio_projection_beat, audio_projection_frame, audio_projection_frame_q32,
};

mod commands;
pub use commands::default_audio_warp;
mod view;
pub(crate) use commands::{
    DEFAULT_WARP_MODE, apply, initial_audio_warp, move_clip, project_clip, reset_region,
    retained_source_interval, set_clip_fade_envelope, set_fade_envelope, set_fades, source_policy,
    trim_view, validate_clip,
};
pub(crate) use view::resize_view;
pub use view::{
    AudioViewMode, AudioViewOccurrence, AudioViewPlacement, AudioViewProjection, AudioViewResize,
    AudioViewResizeOperation, DirectedFadeClock, ProjectedAudioCycles, preview_audio_view_resize,
    preview_view_resize,
};

mod stretch;
pub use stretch::preview_audio_clip_stretch;

mod warp_projection;
pub(crate) use warp_projection::validate_warp_markers;

/// Apply only an explicitly bounded saved nearest-frame phase residual.
pub(crate) fn offset_frame(frame: u64, offset: i8) -> Result<u64, Invalid> {
    u64::try_from(i128::from(frame) + i128::from(offset))
        .map_err(|_| Invalid("audio placement residual exceeds timeline"))
}

#[cfg(test)]
mod fade_clock_tests;

#[cfg(test)]
mod limit_tests {
    use super::*;

    #[test]
    fn transform_limit_names_the_exact_duration_for_common_rates() {
        for (rate, label) in [
            (44_100, "44.1 khz"),
            (48_000, "48 khz"),
            (88_200, "88.2 khz"),
            (96_000, "96 khz"),
            (176_400, "176.4 khz"),
            (192_000, "192 khz"),
        ] {
            let seconds = MAX_AUDIO_DOMAIN_FRAMES / u64::from(rate);
            let duration = format!("{}:{:02} at {label};", seconds / 60, seconds % 60);
            let message = transform_domain_limit(rate).0;
            assert!(message.contains(&duration), "{rate}: {message}");
            assert!(message.ends_with("trim or split the clip first"));
            assert_eq!(message, message.to_lowercase());
        }
        let other = transform_domain_limit(22_050).0;
        assert!(other.contains("16777216 frames") && !other.contains("khz"));
        assert_ne!(EMPTY_DOMAIN_CROP.0, transform_domain_limit(48_000).0);
    }
}

#[path = "audio_edit/aliases.rs"]
mod aliases;
pub(crate) use aliases::rebase_alias_content;

#[cfg(test)]
mod long_pitch_tests;

#[cfg(test)]
mod long_granular_tests;
