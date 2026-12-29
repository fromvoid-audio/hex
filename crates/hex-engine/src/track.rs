//! Compiled tracks, solo/mix projection, return buses, and instrument tracks.

mod config;
mod mix;
mod render_audio;
mod render_instrument;

pub(crate) use config::TrackBuildConfig;
pub(crate) use mix::TrackSoloSelection;
pub use mix::{MixInspection, PreparedTrackMix, TrackMixFacts};
pub(crate) use render_audio::AudioRangeMix;
pub(crate) use render_instrument::{MidiPaste, TrackInstrumentContext};

use crate::{
    Clip, Invalid, clip_index, gain_envelope, midi_activity, midi_clip_volume, midi_compile,
    midi_note_bank, shared_analytic,
};
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct Track {
    pub(crate) track_id: Option<hex_project::TrackId>,
    pub(crate) source_id: Option<hex_project::SourceId>,
    pub(crate) source_receiver_index: Option<usize>,
    pub(crate) source_audio_receiver: bool,
    pub(crate) source_input_enabled: bool,
    pub(crate) audio_content_enabled: bool,
    /// True when this track is silenced on audible outputs solely by another
    /// track's solo (not explicitly muted) while still producing a post-fader
    /// key signal for an active sidechain destination.
    pub(crate) solo_muted_key_source: bool,
    pub(crate) input_monitoring: hex_project::InputMonitoring,
    pub(crate) clips: Vec<Clip>,
    /// Control-built `clip_index` over `clips`; rendering never scans them.
    pub(crate) clip_index: Vec<clip_index::ClipIndexEntry>,
    /// Whether any clip pages from a stream; fixed with `clips`.
    pub(crate) has_streamed_clips: bool,
    pub(crate) mix: PreparedTrackMix,
    pub(crate) source_mix: PreparedTrackMix,
    pub(crate) static_gain: f32,
    pub(crate) static_balance: f32,
    pub(crate) gain_envelope: Option<gain_envelope::PreparedGainEnvelope>,
    pub(crate) balance_envelope: Option<crate::mixer_envelope::PreparedMixerLane>,
    pub(crate) mute_envelope: Option<crate::mixer_envelope::PreparedMixerLane>,
    pub(crate) send_envelopes: Vec<Option<crate::mixer_envelope::PreparedMixerLane>>,
    pub(crate) instrument: Option<InstrumentTrack>,
    pub(crate) instrument_position: usize,
    pub(crate) ordered_prefix: Option<hex_lattice::StereoMatrix>,
    pub(crate) ordered_suffix: Option<hex_lattice::StereoMatrix>,
    pub(crate) device_chain: std::sync::Arc<[hex_lattice::PreparedRuntimeInstance]>,
    pub(crate) sends: Vec<CompiledSend>,
    pub(crate) instrument_id: Option<hex_project::DeviceId>,
    pub(crate) instrument_state: Option<hex_lattice_contract::NativeDeviceState>,
    pub(crate) foreign_instrument: Option<hex_lattice::PreparedRuntimeInstance>,
    pub(crate) tuning_identity: shared_analytic::TuningIdentity,
    pub(crate) instrument_bypassed: bool,
    pub(crate) instrument_bypass_lane: Option<Arc<crate::mixer_envelope::PreparedBypassLane>>,
    pub(crate) instrument_input_gain: f32,
    pub(crate) instrument_output_gain: f32,
    pub(crate) instrument_latency: Option<u32>,
    pub(crate) instrument_runtime_latency: Option<u32>,
    pub(crate) instrument_meter: std::sync::Arc<hex_lattice::DeviceMeter>,
    pub(crate) mutable_instrument: bool,
    pub(crate) mutable_looping_source: bool,
    pub(crate) midi_source_index: Option<usize>,
    /// The destination that projected the source notes during preparation.
    pub(crate) midi_destination_kind: hex_project::TrackKind,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CompiledSend {
    pub return_index: usize,
    pub gain: f32,
}

#[derive(Clone, Debug)]
pub(crate) struct ReturnBus {
    pub pre_fader: bool,
    pub id: hex_project::ReturnId,
    pub gain: f32,
    pub muted: bool,
    pub matrix: Option<hex_lattice::StereoMatrix>,
    pub device_chain: std::sync::Arc<[hex_lattice::PreparedRuntimeInstance]>,
    pub output_meter: std::sync::Arc<hex_lattice::DeviceMeter>,
}

#[derive(Debug, Clone)]
pub(crate) struct InstrumentTrack {
    pub(crate) spans: Vec<midi_compile::CompiledNoteSpan>,
    pub(crate) nodes: Vec<midi_compile::SpanNode>,
    pub(crate) root: Option<usize>,
    pub(crate) timeline_end: Option<u64>,
    pub(crate) bank: Arc<midi_note_bank::PreparedMidiNoteBank>,
    pub(crate) shared_contexts: Arc<shared_analytic::SharedAnalyticContextTable>,
    pub(crate) mutable: bool,
    pub(crate) volumes: Option<midi_clip_volume::arrangement::PreparedArrangementVolumes>,
    pub(crate) expression_events: Vec<midi_compile::ExpressionRun>,
}

impl InstrumentTrack {
    pub(crate) fn prepared_storage_bytes(&self) -> Result<usize, Invalid> {
        let mut bytes = self.bank.storage_bytes()?;
        if let Some(volumes) = &self.volumes {
            bytes = bytes
                .checked_add(volumes.allocated_row_bytes()?)
                .and_then(|n| n.checked_add(volumes.retained_control_metadata_bytes()))
                .ok_or(Invalid("prepared midi volume byte count overflow"))?;
        }
        Ok(bytes)
    }
    pub(crate) fn for_each_intersecting(
        &self,
        start: u64,
        end: u64,
        minimum_start_exclusive: Option<u64>,
        visit: impl FnMut(&midi_compile::CompiledNoteSpan),
    ) {
        self.visit_spans(
            start,
            end,
            midi_compile::SpanQuery::Sounding {
                minimum_start_exclusive,
            },
            visit,
        );
    }

    fn visit_spans(
        &self,
        start: u64,
        end: u64,
        query: midi_compile::SpanQuery,
        visit: impl FnMut(&midi_compile::CompiledNoteSpan),
    ) {
        midi_activity::visit_arrangement_spans(
            &self.spans,
            &self.nodes,
            self.root,
            start,
            end,
            query,
            visit,
        );
    }
}
