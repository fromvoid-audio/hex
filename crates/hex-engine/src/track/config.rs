//! Compiled track constructors, device/source builders, and mixer/automation queries.

use std::sync::Arc;

use super::{CompiledSend, InstrumentTrack, PreparedTrackMix, Track};
use crate::{Clip, Frame, GainEnvelopeKnot, Invalid, clip_index, gain_envelope, shared_analytic};

pub(crate) struct TrackBuildConfig {
    pub(crate) clips: Vec<Clip>,
    pub(crate) has_streamed_clips: bool,
    pub(crate) gain: f32,
    pub(crate) muted: bool,
    pub(crate) balance: f32,
    pub(crate) instrument: Option<InstrumentTrack>,
    pub(crate) instrument_position: usize,
    pub(crate) effects: Option<hex_lattice::StereoMatrix>,
    pub(crate) ordered_prefix: Option<hex_lattice::StereoMatrix>,
    pub(crate) ordered_suffix: Option<hex_lattice::StereoMatrix>,
    pub(crate) device_chain: Vec<hex_lattice::PreparedRuntimeInstance>,
}

impl Track {
    /// Overlapping clips are summed.
    pub fn new(clips: Vec<Clip>, gain: f32, muted: bool) -> Result<Self, Invalid> {
        Self::with_balance(clips, gain, muted, 0.0)
    }
    /// Prepare validated original Hex balance coefficients for rendering.
    pub fn with_balance(
        clips: Vec<Clip>,
        gain: f32,
        muted: bool,
        balance: f32,
    ) -> Result<Self, Invalid> {
        Ok(Self {
            track_id: None,
            clip_index: clip_index::build(&clips, Clip::index_bounds),
            has_streamed_clips: clips.iter().any(Clip::is_streamed),
            clips,
            mix: PreparedTrackMix::new(gain, balance, muted)?,
            source_mix: PreparedTrackMix::new(gain, balance, muted)?,
            static_gain: gain,
            static_balance: balance,
            gain_envelope: None,
            balance_envelope: None,
            mute_envelope: None,
            send_envelopes: Vec::new(),
            instrument: None,
            instrument_position: 0,
            ordered_prefix: None,
            ordered_suffix: None,
            device_chain: std::sync::Arc::from([]),
            sends: Vec::new(),
            instrument_id: None,
            instrument_state: None,
            foreign_instrument: None,
            tuning_identity: Default::default(),
            instrument_bypassed: false,
            instrument_bypass_lane: None,
            instrument_input_gain: 1.0,
            instrument_output_gain: 1.0,
            instrument_latency: Some(0),
            instrument_runtime_latency: Some(0),
            instrument_meter: Default::default(),
            source_id: None,
            source_receiver_index: None,
            source_audio_receiver: true,
            source_input_enabled: true,
            audio_content_enabled: true,
            solo_muted_key_source: false,
            input_monitoring: hex_project::InputMonitoring::Auto,
            mutable_instrument: false,
            mutable_looping_source: false,
            midi_source_index: None,
            midi_destination_kind: hex_project::TrackKind::Ordinary,
        })
    }

    pub(crate) fn with_audio_instrument_and_effects(
        config: TrackBuildConfig,
    ) -> Result<Self, Invalid> {
        let TrackBuildConfig {
            clips,
            has_streamed_clips,
            gain,
            muted,
            balance,
            instrument,
            instrument_position,
            effects,
            ordered_prefix,
            ordered_suffix,
            device_chain,
        } = config;
        let stateful = !device_chain.is_empty();
        let ordered = instrument_position != 0;
        let segmented =
            stateful || (ordered && (ordered_prefix.is_some() || ordered_suffix.is_some()));
        let mix_effects = if segmented { None } else { effects };
        let mix = PreparedTrackMix::with_effects(gain, balance, muted, mix_effects)?;
        let source_mix = if segmented {
            PreparedTrackMix::new(1.0, 0.0, false)?
        } else {
            mix
        };
        Ok(Self {
            track_id: None,
            clip_index: clip_index::build(&clips, Clip::index_bounds),
            has_streamed_clips,
            clips,
            mix,
            source_mix,
            static_gain: gain,
            static_balance: balance,
            gain_envelope: None,
            balance_envelope: None,
            mute_envelope: None,
            send_envelopes: Vec::new(),
            instrument,
            instrument_position,
            ordered_prefix,
            ordered_suffix,
            device_chain: std::sync::Arc::from(device_chain),
            sends: Vec::new(),
            instrument_id: None,
            instrument_state: None,
            foreign_instrument: None,
            tuning_identity: Default::default(),
            instrument_bypassed: false,
            instrument_bypass_lane: None,
            instrument_input_gain: 1.0,
            instrument_output_gain: 1.0,
            instrument_latency: Some(0),
            instrument_runtime_latency: Some(0),
            instrument_meter: Default::default(),
            source_id: None,
            source_receiver_index: None,
            source_audio_receiver: true,
            source_input_enabled: true,
            audio_content_enabled: true,
            solo_muted_key_source: false,
            input_monitoring: hex_project::InputMonitoring::Auto,
            mutable_instrument: false,
            mutable_looping_source: false,
            midi_source_index: None,
            midi_destination_kind: hex_project::TrackKind::Ordinary,
        })
    }

    pub(crate) fn max_clip_end(&self) -> Option<u64> {
        if self.clips.is_empty() {
            return None;
        }
        clip_index::max_end(&self.clip_index, self.clips.len())
            .or_else(|| self.clips.iter().map(|clip| clip.index_bounds().1).max())
    }

    pub(crate) fn with_instrument_config(
        mut self,
        instrument: Option<&hex_project::Device>,
    ) -> Self {
        self.instrument_id = instrument.map(hex_project::Device::id);
        self.instrument_state =
            instrument.map(|device| device.state().clone().without_host_gains());
        self.instrument_bypassed = instrument.is_some_and(hex_project::Device::bypassed);
        self.instrument_input_gain =
            instrument.map_or(1.0, |device| device.state().input_gain_linear());
        self.instrument_output_gain =
            instrument.map_or(1.0, |device| device.state().output_gain_linear());
        if self.instrument_output_gain != 1.0 || self.instrument_input_gain != 1.0 {
            self.source_mix = PreparedTrackMix {
                channel_gain: [1.0; 2],
                effects: None,
                muted: false,
            };
        }
        self
    }

    pub(crate) fn with_instrument_bypass_lane(
        mut self,
        lane: Option<Arc<crate::mixer_envelope::PreparedBypassLane>>,
    ) -> Self {
        self.instrument_bypass_lane = lane;
        if self.instrument_bypass_lane.is_some() {
            self.source_mix = PreparedTrackMix {
                channel_gain: [1.0; 2],
                effects: None,
                muted: false,
            };
        }
        self
    }

    pub(crate) fn with_instrument_latency(
        mut self,
        source: Option<u32>,
        runtime: Option<u32>,
    ) -> Self {
        self.instrument_latency = source;
        self.instrument_runtime_latency = runtime;
        self
    }
    pub(crate) fn with_tuning_identity(mut self, tuning: shared_analytic::TuningIdentity) -> Self {
        self.tuning_identity = tuning;
        self
    }
    pub(crate) fn instrument_config_matches(&self, other: &Self) -> bool {
        self.tuning_identity == other.tuning_identity
            && self.instrument_id == other.instrument_id
            && self.instrument_state == other.instrument_state
            && self.instrument_bypassed == other.instrument_bypassed
            && self.instrument_bypass_lane == other.instrument_bypass_lane
    }

    /// A contributor retains its MIDI bank and local audio/effects, but only the
    /// selected receiver may render a retained source's generator output.
    pub(crate) fn with_source_audio_receiver(mut self, receiver: bool) -> Self {
        self.source_audio_receiver = receiver;
        self
    }
    pub(crate) fn with_source_mix_scope(
        mut self,
        input_enabled: bool,
        audio_enabled: bool,
    ) -> Self {
        self.source_input_enabled = input_enabled;
        self.audio_content_enabled = audio_enabled;
        self
    }
    pub(crate) fn source_input_enabled(&self) -> bool {
        self.source_input_enabled
    }
    pub(crate) fn audio_content_enabled(&self) -> bool {
        self.audio_content_enabled
    }

    pub(crate) fn with_solo_muted_key_source(mut self, enabled: bool) -> Self {
        self.solo_muted_key_source = enabled;
        self
    }

    pub(crate) fn solo_muted_key_source(&self) -> bool {
        self.solo_muted_key_source
    }

    /// Whether this track's sidechain key path is muted at `frame`.
    /// When `solo_muted_key_source` is active, solo silencing is bypassed on
    /// the key path while authored mute automation (`mute_envelope`) still
    /// applies.
    pub(crate) fn key_muted_at(&self, frame: u64) -> bool {
        if !self.solo_muted_key_source {
            return self.mix_at(frame).muted();
        }
        self.mute_envelope
            .as_ref()
            .is_some_and(|env| env.value_at(frame) >= 0.5)
    }
    pub(crate) fn with_input_monitoring(mut self, mode: hex_project::InputMonitoring) -> Self {
        self.input_monitoring = mode;
        self
    }
    pub fn input_monitoring(&self) -> hex_project::InputMonitoring {
        self.input_monitoring
    }
    pub fn receives_source_audio(&self) -> bool {
        self.source_audio_receiver
    }
    pub(crate) fn with_source_binding(
        mut self,
        source: Option<hex_project::SourceId>,
        receiver_index: Option<usize>,
    ) -> Self {
        self.source_id = source;
        self.source_receiver_index = receiver_index;
        self
    }
    pub fn source_id(&self) -> Option<hex_project::SourceId> {
        self.source_id
    }
    pub(crate) fn source_receiver_index(&self) -> Option<usize> {
        self.source_receiver_index
    }

    pub(crate) fn with_mutable_instrument(mut self, mutable: bool, looping_source: bool) -> Self {
        if mutable {
            // Device effects were prepared before the instrument capability
            // was attached. A gap-zero stateless chain may therefore still be
            // fused into the source/mix path; ordered rendering owns every
            // effect application once the mutable instrument is admitted.
            self.mix = self.mix.without_effects();
            self.source_mix = PreparedTrackMix::identity();
        }
        self.mutable_instrument = mutable;
        self.mutable_looping_source = mutable && looping_source;
        self
    }

    pub(crate) fn has_mutable_instrument(&self) -> bool {
        self.mutable_instrument
    }

    pub(crate) fn instrument_enabled(&self) -> bool {
        self.instrument_id.is_some()
            && (!self.instrument_bypassed || self.instrument_bypass_lane.is_some())
            && self.instrument.is_some()
    }

    pub(crate) fn instrument_slot_enabled(&self) -> bool {
        self.instrument_id.is_some()
            && (!self.instrument_bypassed || self.instrument_bypass_lane.is_some())
    }

    pub(crate) fn new_device_runtime(
        &self,
    ) -> Result<hex_lattice::NativeRuntimeChain, hex_lattice_contract::DeviceContractError> {
        let mut instances = Vec::new();
        instances
            .try_reserve_exact(self.device_chain.len())
            .map_err(|_| hex_lattice_contract::DeviceContractError::RuntimeAllocation)?;
        instances.extend(self.device_chain.iter().cloned());
        hex_lattice::NativeRuntimeChain::new_prepared(instances)
    }

    pub(crate) fn device_runtime_storage_preflight_bytes(&self) -> Option<usize> {
        hex_lattice::NativeRuntimeChain::declared_storage_preflight_bytes_for_prepared(
            &self.device_chain,
        )
    }

    pub(crate) fn with_sends(mut self, sends: Vec<CompiledSend>) -> Self {
        self.sends = sends;
        if !self.sends.is_empty() {
            self.source_mix = PreparedTrackMix::identity();
        }
        self
    }

    pub(crate) fn sends(&self) -> &[CompiledSend] {
        &self.sends
    }

    pub(crate) fn has_device_chain(&self) -> bool {
        !self.device_chain.is_empty()
    }

    pub(crate) fn stateful_device_declared_bytes(&self) -> Option<usize> {
        self.device_chain
            .iter()
            .filter_map(|device| device.definition.as_ref())
            .try_fold(0_usize, |total, definition| {
                total.checked_add(definition.declared_pair_bytes()?)
            })
    }

    pub(crate) fn instrument_position(&self) -> usize {
        self.instrument_position
    }

    pub(crate) fn has_ordered_instrument(&self) -> bool {
        self.instrument_position != 0
    }

    pub(crate) fn requires_ordered_processing(&self) -> bool {
        (self.instrument_id.is_some()
            && (self.instrument_output_gain != 1.0
                || self.instrument_input_gain != 1.0
                || self.instrument_bypass_lane.is_some()))
            || self.mutable_instrument
            || self.midi_source_index.is_some()
            || self.has_device_chain()
            || (self.has_ordered_instrument()
                && (self.ordered_prefix.is_some() || self.ordered_suffix.is_some()))
    }

    pub(crate) fn apply_instrument_input_gain(&self, frames: &mut [Frame]) {
        if (!self.instrument_bypassed || self.instrument_bypass_lane.is_some())
            && self.instrument_input_gain != 1.0
        {
            for frame in frames {
                frame[0] *= self.instrument_input_gain;
                frame[1] *= self.instrument_input_gain;
            }
        }
    }
    pub(crate) fn apply_instrument_output_gain(&self, frames: &mut [Frame]) {
        if !self.instrument_bypassed || self.instrument_bypass_lane.is_some() {
            let gain = self.instrument_output_gain;
            if gain != 1.0 {
                for frame in frames {
                    frame[0] *= gain;
                    frame[1] *= gain;
                }
            }
        }
    }

    pub(crate) fn apply_ordered_prefix(&self, frames: &mut [Frame]) {
        if let Some(matrix) = self.ordered_prefix {
            matrix.apply_block(frames);
        }
    }

    pub(crate) fn apply_ordered_suffix(&self, frames: &mut [Frame]) {
        if let Some(matrix) = self.ordered_suffix {
            matrix.apply_block(frames);
        }
    }

    pub(crate) fn instrument_suffix_matrix(&self) -> Option<hex_lattice::StereoMatrix> {
        self.ordered_suffix
    }

    pub(crate) fn instrument_suffix_needs_tail(&self) -> bool {
        if self.has_ordered_instrument() {
            self.ordered_suffix.is_some()
                || self
                    .device_chain
                    .get(self.instrument_position..)
                    .is_some_and(|effects| {
                        effects.iter().any(|effect| {
                            effect.definition.is_some()
                                || !effect.automation.is_empty()
                                || effect.matrix.coefficients() != [[1.0, 0.0], [0.0, 1.0]]
                        })
                    })
        } else {
            self.has_device_chain()
        }
    }

    pub(crate) fn with_gain_envelope(
        mut self,
        lane: &hex_project::GainLane,
        tempo: &hex_project::TempoMap,
        balance: f32,
        fallback: f32,
    ) -> Result<Self, Invalid> {
        let neutral =
            PreparedTrackMix::with_effects(1.0, balance, self.mix.muted, self.mix.effects)?;
        self.gain_envelope =
            gain_envelope::PreparedGainEnvelope::prepare(lane, tempo, neutral, fallback)?;
        if self.gain_envelope.is_some() {
            self.source_mix = PreparedTrackMix::identity();
        }
        Ok(self)
    }
    /// Read-only prepared curve metadata. Empty means static fallback; this is not an applied-value acknowledgment.
    pub fn gain_envelope_knots(&self) -> &[GainEnvelopeKnot] {
        self.gain_envelope
            .as_ref()
            .map_or(&[], |envelope| envelope.knots())
    }
    /// Logical prepared gain at an Arrangement frame, independent of the runtime source owner.
    pub fn prepared_gain_at(&self, frame: u64) -> Option<f32> {
        self.gain_envelope
            .as_ref()
            .map(|envelope| envelope.value_at(frame))
    }
    pub(crate) fn arm_gain_recording(
        &mut self,
        fallback: f32,
        balance: f32,
    ) -> Result<(), Invalid> {
        if self.gain_envelope.is_none() {
            let neutral =
                PreparedTrackMix::with_effects(1.0, balance, self.mix.muted, self.mix.effects)?;
            self.gain_envelope = Some(gain_envelope::PreparedGainEnvelope::constant(
                neutral, fallback,
            ));
        }
        self.source_mix = PreparedTrackMix::identity();
        Ok(())
    }
    pub(crate) fn recording_mix(&self, frame: u64, gain: f32) -> PreparedTrackMix {
        // A gain touch replaces only the fader at this content frame.
        if self.balance_envelope.is_some() || self.mute_envelope.is_some() {
            return self.mix_with_live_override(frame, Some(gain), None, None);
        }
        self.gain_envelope
            .as_ref()
            .map_or(self.mix, |envelope| envelope.mix_with_gain(gain))
    }
    pub(crate) fn with_mixer_envelopes(
        mut self,
        balance: Option<crate::mixer_envelope::PreparedMixerLane>,
        mute: Option<crate::mixer_envelope::PreparedMixerLane>,
        send_envelopes: Vec<Option<crate::mixer_envelope::PreparedMixerLane>>,
    ) -> Self {
        if balance.is_some() || mute.is_some() {
            self.source_mix = PreparedTrackMix::identity();
        }
        self.balance_envelope = balance;
        self.mute_envelope = mute;
        self.send_envelopes = send_envelopes;
        self
    }

    pub(crate) fn has_gain_automation(&self) -> bool {
        self.gain_envelope.is_some()
            || self.balance_envelope.is_some()
            || self.mute_envelope.is_some()
    }

    #[inline]
    pub(crate) fn has_send_automation_for(&self, send_index: usize) -> bool {
        self.send_envelopes
            .get(send_index)
            .is_some_and(Option::is_some)
    }

    #[inline]
    pub(crate) fn send_gain_at(&self, send_index: usize, frame: u64) -> f32 {
        if let Some(Some(env)) = self.send_envelopes.get(send_index) {
            return env.value_at(frame).clamp(0.0, 2.0);
        }
        self.sends.get(send_index).map_or(0.0, |send| send.gain)
    }

    pub(crate) fn mix_at(&self, frame: u64) -> PreparedTrackMix {
        if self.balance_envelope.is_none() && self.mute_envelope.is_none() {
            return self
                .gain_envelope
                .as_ref()
                .map_or(self.mix, |envelope| envelope.mix_at(frame));
        }
        let gain = self
            .gain_envelope
            .as_ref()
            .map_or(self.static_gain, |envelope| envelope.value_at(frame));
        let balance = self
            .balance_envelope
            .as_ref()
            .map_or(self.static_balance, |env| {
                env.value_at(frame).clamp(-1.0, 1.0)
            });
        let auto_muted = self
            .mute_envelope
            .as_ref()
            .is_some_and(|env| env.value_at(frame) >= 0.5);
        PreparedTrackMix {
            channel_gain: [
                gain * (1.0 - balance.max(0.0)),
                gain * (1.0 + balance.min(0.0)),
            ],
            effects: self.mix.effects,
            muted: self.mix.muted || auto_muted,
        }
    }
    pub(crate) fn gain_touch_target_at(&self, frame: u64) -> Option<gain_envelope::TouchTarget> {
        self.gain_envelope.as_ref()?.touch_target_at(frame)
    }
    pub(crate) fn base_gain_at(&self, frame: u64) -> Option<f32> {
        self.gain_envelope
            .as_ref()
            .map(|envelope| envelope.base_value_at(frame))
    }
    pub(crate) fn read_gain_at(&self, frame: u64) -> Option<f32> {
        self.gain_envelope
            .as_ref()
            .map(|envelope| envelope.value_at(frame))
    }
    pub(crate) fn read_gain_or_base_at(&self, frame: u64) -> f32 {
        self.gain_envelope
            .as_ref()
            .map_or(self.static_gain, |envelope| envelope.value_at(frame))
    }
    pub(crate) fn read_balance_or_base_at(&self, frame: u64) -> f32 {
        self.balance_envelope
            .as_ref()
            .map_or(self.static_balance, |env| {
                env.value_at(frame).clamp(-1.0, 1.0)
            })
    }
    pub(crate) fn read_mute_at(&self, frame: u64) -> bool {
        self.mute_envelope
            .as_ref()
            .is_some_and(|env| env.value_at(frame) >= 0.5)
    }
    pub(crate) fn mix_with_live_override(
        &self,
        frame: u64,
        gain_override: Option<f32>,
        balance_override: Option<f32>,
        mute_override: Option<bool>,
    ) -> PreparedTrackMix {
        let gain = gain_override.unwrap_or_else(|| self.read_gain_or_base_at(frame));
        let balance = balance_override
            .unwrap_or_else(|| self.read_balance_or_base_at(frame))
            .clamp(-1.0, 1.0);
        let auto_muted = mute_override.unwrap_or_else(|| self.read_mute_at(frame));
        PreparedTrackMix {
            channel_gain: [
                gain * (1.0 - balance.max(0.0)),
                gain * (1.0 + balance.min(0.0)),
            ],
            effects: self.mix.effects,
            muted: self.mix.muted || auto_muted,
        }
    }
    pub(crate) fn send_index_for_return(
        &self,
        return_buses: &[crate::track::ReturnBus],
        return_track_id: u64,
    ) -> Option<usize> {
        self.sends.iter().position(|send| {
            return_buses
                .get(send.return_index)
                .is_some_and(|bus| bus.id.value() == return_track_id)
        })
    }
    pub fn mix(&self) -> PreparedTrackMix {
        self.mix
    }

    pub(crate) fn source_mix(&self) -> PreparedTrackMix {
        self.source_mix
    }

    pub(crate) fn has_instrument_source(&self) -> bool {
        self.instrument.is_some() || self.foreign_instrument.is_some()
    }

    pub(crate) fn with_midi_source(
        mut self,
        source: Option<usize>,
        destination: hex_project::TrackKind,
    ) -> Self {
        self.midi_source_index = source;
        self.midi_destination_kind = destination;
        if source.is_some() {
            // Audio keeps its local owner; the block renderer adds the selected
            // MIDI bus at the destination instrument and applies its fader once.
            self.source_mix = PreparedTrackMix::identity();
        }
        self
    }

    pub(crate) fn with_foreign_instrument(
        mut self,
        node: Option<hex_lattice::PreparedRuntimeInstance>,
    ) -> Self {
        self.foreign_instrument = node;
        self
    }

    pub(crate) fn with_track_id(mut self, track: hex_project::TrackId) -> Self {
        self.track_id = Some(track);
        self
    }

    pub(crate) fn canonical_track_id(&self) -> Option<hex_project::TrackId> {
        self.track_id
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Audio;

    #[test]
    fn track_constructors_balance_clip_bounds_and_additive_render_preserve_contract() {
        let a = Audio::new(48_000, vec![[0.5, -0.25]; 4]).unwrap();
        let c1 = Clip::new(a.clone(), 2, 4, false).unwrap();
        let c2 = Clip::new(a, 10, 4, false).unwrap();
        let track = Track::with_balance(vec![c1, c2], 0.5, false, 1.0).unwrap();
        assert_eq!(track.max_clip_end(), Some(14));
        assert_eq!(track.mix().channel_gain(), [0.0, 0.5]);

        let mut out = [[0.0_f32; 2]; 8];
        track.render_additive(0, &mut out).unwrap();
        assert_eq!(out[0], [0.0, 0.0]);
        assert_eq!(out[2], [0.0, -0.125]);
        assert_eq!(out[5], [0.0, -0.125]);
        assert_eq!(out[6], [0.0, 0.0]);

        let invalid = Track::new(vec![], -0.1, false);
        assert!(invalid.is_err());
    }
}
