mod borrowed;
mod compensated;
mod computer_keyboard;
mod detached_tails;
mod dispatch;
mod entrypoints;
mod instrument_automation;
mod mutable_chunk;
mod mutable_setup;
mod playing;
mod return_buses;
mod route_chunk;
mod shared_source;
mod source_live;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod wave_tests;
#[cfg(test)]
impl SessionPlayback {
    pub(super) fn render_with_foreign_and_wave_for_test(
        &mut self,
        output: &mut [Frame],
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
        wave: &mut dyn crate::wave_executor::WaveExecutor,
    ) -> Result<(), SessionPlaybackError> {
        self.render_internal_with_foreign_and_wave::<dyn MediaPages>(
            output,
            None,
            dispatch::RenderHost {
                observer: None,
                capture: None,
                foreign,
                wave: Some(wave),
            },
            None,
        )
    }

    pub(super) fn prepare_resident_sources_for_test(
        &mut self,
        frames: usize,
        eligible: &mut [bool; MAX_TRACKS],
        instruments: &mut [bool; MAX_TRACKS],
    ) -> Result<(), SessionPlaybackError> {
        let revision = Arc::clone(&self.revision);
        self.prepare_resident_sources::<dyn MediaPages>(
            &revision,
            compensated::ResidentSourceWindow {
                performance_frame: 0,
                arrangement_frame: 0,
                frames,
                mutable_loop_pass: None,
                interactive_onset_floor: None,
                chase_at_start: false,
            },
            None,
            eligible,
            instruments,
            None,
        )
    }
}

use super::capture::CaptureSink;
use super::return_effect_tails::MainTailClock;
use super::{commands::transition_captures, *};
use crate::compile::PreparedAudioSource;
use crate::{MediaPages, MidiTiming, StreamedPageSpan, render_streamed_page_span};
use detached_tails::process_mutable_tail;
use hex_project::LoopRegion;
pub(super) use mutable_chunk::collect_console_midi_onsets;
use mutable_chunk::{
    InstrumentClock, MutableInstrumentChunkContext, render_mutable_instrument_chunk,
};
pub(super) use route_chunk::normalize_loop_cursor;
use route_chunk::{
    RouteSourceContext, SourceStage, next_pending_frame, render_release_captured,
    render_release_raw, render_resident_session_audio, render_route_source_chunk,
    render_session_audio_clip,
};
use shared_source::{render_source_instrument_chunk, shared_source_has_route};
use std::sync::Arc;

/// Only the reserved route may sound the take. Due launches switch the source
/// before the first sample of the new route, even in the middle of a block.
fn recorded_source<'a>(
    capture: Option<&'a dyn CaptureSink>,
    route: &TrackRoute,
) -> Option<&'a dyn RecordedTrackSource> {
    let source = capture?
        .recorded_source()
        .filter(|source| source.track() == route.id.value())?;
    match (route.owner, source.overdub_target()) {
        (RouteOwner::Silence, None) => Some(source),
        (RouteOwner::Session { clip, origin, .. }, Some(target)) if (clip, origin) == target => {
            Some(source)
        }
        _ => None,
    }
}

fn overdub(
    source: Option<&dyn RecordedTrackSource>,
) -> Option<(
    hex_project::ClipId,
    crate::midi_capture::replay::Scheduled<'_>,
)> {
    let source = source?;
    let (clip, _) = source.overdub_target()?;
    Some((clip, source.midi_loop()?))
}

/// Borrowed live PCM frames routed into a single track before its device chain.
#[derive(Clone, Copy)]
pub struct LiveTrackAudio<'a> {
    pub track: TrackId,
    pub frames: &'a [Frame],
}

#[derive(Clone, Copy)]
pub(crate) struct LiveAudioInputs<'a> {
    pub(crate) live_audio: LiveTrackAudio<'a>,
    pub(crate) sources: Option<crate::native_device_resources::SamplerSourcesRef<'a>>,
}

#[derive(Clone, Copy)]
pub(super) struct RenderBlockInputs<'a> {
    pub(super) sources: Option<crate::native_device_resources::SamplerSourcesRef<'a>>,
    pub(super) live_audio: Option<LiveTrackAudio<'a>>,
    pub(super) pending_monitor_pcm: bool,
}

pub(super) struct RenderSinks<'a, 'obs, 'obs_in, 'cap, 'wave> {
    pub(super) observer: &'a mut Option<&'obs mut crate::NodeSignalObserver<'obs_in>>,
    pub(super) capture: &'a mut Option<&'cap mut dyn CaptureSink>,
    pub(super) wave: &'a mut Option<&'wave mut dyn crate::wave_executor::WaveExecutor>,
}

#[derive(Clone, Copy)]
pub(super) struct RouteChunkTiming {
    pub(super) performance_frame: u64,
    pub(super) arrangement_frame: u64,
    pub(super) arrangement_loop_pass: u64,
    pub(super) frame_offset: usize,
}

pub(super) struct ForeignRenderStage<'a> {
    pub(super) foreign: &'a mut dyn hex_lattice::foreign::ForeignProcessors,
    pub(super) external: Option<&'a dyn hex_lattice::NativeExternalAutomationSet>,
    pub(super) daw: Option<&'a crate::daw_modulation::DawModulationRuntime>,
}

pub(super) struct DetachedTailRouting<'a> {
    pub(super) routed: Option<&'a mut [Frame]>,
    pub(super) routed_sends: Option<&'a mut [Frame]>,
    pub(super) routed_pre: Option<&'a mut [Frame]>,
}

impl DetachedTailRouting<'_> {
    pub(super) const UNROUTED: Self = Self {
        routed: None,
        routed_sends: None,
        routed_pre: None,
    };
}
