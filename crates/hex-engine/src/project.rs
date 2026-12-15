//! Compiled immutable project graph and post-sum master gain stage.
use crate::{
    Frame, GainAutomationCapacity, Invalid, MAX_OUTPUT_CAPTURES, OutputCaptureId,
    PreparedAudioClipView, ReturnBus, StreamedSourceMetadata, Track, owned_shared, prepared_tempo,
    project_output, return_feed_plan, session_playback, shared_analytic, signal_graph,
    source_effect_stage,
};
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct Project {
    pub(crate) project_track_ids: project_output::ProjectTrackIds,
    pub(crate) audio_clip_views: Vec<PreparedAudioClipView>,
    pub(crate) sample_rate: u32,
    pub(crate) tracks: Vec<Track>,
    pub(crate) return_buses: Vec<ReturnBus>,
    pub(crate) return_feed_plan: return_feed_plan::ReturnFeedPlan,
    pub(crate) signal_graph: Option<Arc<signal_graph::SignalGraph>>,
    pub(crate) tempo_map: Option<hex_project::TempoMap>,
    // Validated with the immutable ordinary map; native roots borrow their
    // prepared Session inventory clock instead of retaining a second map.
    pub(crate) tempo_max_micro_bpm: u32,
    pub(crate) midi_routing: Vec<(hex_project::TrackId, hex_project::TrackId)>,
    pub(crate) loop_region: Option<hex_project::LoopRegion>,
    pub(crate) master_gain: PreparedMasterGain,
    pub(crate) main_device_chain: Arc<[hex_lattice::PreparedRuntimeInstance]>,
    pub(crate) source_effects: Vec<source_effect_stage::PreparedSourceEffects>,
    // Final causal arrival after Main, separate from the pre-Main summing graph.
    pub(crate) main_output_latency_frames: u32,
    pub(crate) audible_end_frame: Option<u64>,
    pub(crate) has_streamed_sources: bool,
    // A legacy whole-project renderer cannot silently omit recorded parameters.
    pub(crate) requires_scalar_automation: bool,
    pub(crate) shared_contexts:
        owned_shared::OwnedShared<shared_analytic::SharedAnalyticContextTable>,
    pub(crate) daw_modulation: Option<Arc<crate::daw_modulation::PreparedDawModulation>>,
}
impl Project {
    pub(crate) fn midi_volume_timing(&self) -> Option<prepared_tempo::CanonicalMidiTiming<'_>> {
        self.tempo_map.as_ref().map(|map| {
            prepared_tempo::CanonicalMidiTiming::for_validated(map, self.tempo_max_micro_bpm)
        })
    }
    pub(crate) fn new_main_device_runtime(
        &self,
    ) -> Result<hex_lattice::NativeRuntimeChain, hex_lattice_contract::DeviceContractError> {
        let mut instances = Vec::new();
        instances
            .try_reserve_exact(self.main_device_chain.len())
            .map_err(|_| hex_lattice_contract::DeviceContractError::RuntimeAllocation)?;
        instances.extend(self.main_device_chain.iter().cloned());
        hex_lattice::NativeRuntimeChain::new_prepared(instances)
    }

    /// Worker-only observation of accepted transformed PCM, independent of cache residency.
    pub fn audio_clip_views(&self) -> &[PreparedAudioClipView] {
        &self.audio_clip_views
    }

    /// Accounted Arrangement note-bank bytes, including each bank's entry
    /// allocation and fixed bank/Arc owner overhead, plus separately retained
    /// clip-volume rows/control metadata charged to the same prepared MIDI budget.
    pub fn midi_note_bank_storage_bytes(&self) -> Result<usize, Invalid> {
        self.tracks
            .iter()
            .filter_map(|track| track.instrument.as_ref())
            .try_fold(0_usize, |total, instrument| {
                total
                    .checked_add(instrument.prepared_storage_bytes()?)
                    .ok_or(Invalid("midi note bank byte count overflow"))
            })
    }

    /// Number of compact sampler indices retained by Arrangement note spans.
    pub fn midi_note_sampler_reference_count(&self) -> Result<usize, Invalid> {
        self.tracks
            .iter()
            .filter_map(|track| track.instrument.as_ref())
            .try_fold(0_usize, |total, instrument| {
                total
                    .checked_add(if instrument.mutable {
                        0
                    } else {
                        instrument.spans.len()
                    })
                    .ok_or(Invalid("midi note bank reference count overflow"))
            })
    }

    pub fn new(sample_rate: u32, tracks: Vec<Track>) -> Result<Self, Invalid> {
        Self::with_loop_region(sample_rate, tracks, None)
    }
    /// Compile an arrangement and its optional canonical playback loop region.
    pub fn with_loop_region(
        sample_rate: u32,
        tracks: Vec<Track>,
        loop_region: Option<hex_project::LoopRegion>,
    ) -> Result<Self, Invalid> {
        Self::with_master_gain(sample_rate, tracks, loop_region, 1.0)
    }
    /// Compile an arrangement with the validated linear master output gain.
    pub fn with_master_gain(
        sample_rate: u32,
        tracks: Vec<Track>,
        loop_region: Option<hex_project::LoopRegion>,
        master_gain: f32,
    ) -> Result<Self, Invalid> {
        if sample_rate == 0 {
            return Err(Invalid("sample rate must be positive"));
        }
        let master_gain = PreparedMasterGain::new(master_gain)?;
        let has_streamed_sources = tracks.iter().any(|track| track.has_streamed_clips);
        if tracks
            .iter()
            .flat_map(|t| &t.clips)
            .any(|clip| !clip.matches_sample_rate(sample_rate))
        {
            return Err(Invalid(
                "prepared audio sources must match the project rate",
            ));
        }
        Ok(Self {
            project_track_ids: project_output::ProjectTrackIds::prepare(&tracks),
            audio_clip_views: Vec::new(),
            source_effects: Vec::new(),
            audible_end_frame: tracks.iter().filter_map(Track::max_clip_end).max(),
            sample_rate,
            tracks,
            return_buses: Vec::new(),
            return_feed_plan: return_feed_plan::ReturnFeedPlan::default(),
            signal_graph: None,
            tempo_map: None,
            tempo_max_micro_bpm: 0,
            midi_routing: Vec::new(),
            loop_region,
            master_gain,
            main_device_chain: Arc::from([]),
            main_output_latency_frames: 0,
            has_streamed_sources,
            requires_scalar_automation: false,
            shared_contexts: owned_shared::OwnedShared::new_owned(
                shared_analytic::SharedAnalyticContextTable::default(),
            ),
            daw_modulation: None,
        })
    }

    pub(crate) fn with_compiled_tracks(
        sample_rate: u32,
        tracks: Vec<Track>,
        return_buses: Vec<ReturnBus>,
        loop_region: Option<hex_project::LoopRegion>,
        master_gain: f32,
        shared_contexts: Arc<shared_analytic::SharedAnalyticContextTable>,
    ) -> Result<Self, Invalid> {
        if sample_rate == 0 {
            return Err(Invalid("sample rate must be positive"));
        }
        let master_gain = PreparedMasterGain::new(master_gain)?;
        let has_streamed_sources = tracks.iter().any(|track| track.has_streamed_clips);
        let audible_end_frame = tracks
            .iter()
            .filter_map(|track| {
                let clip_end = track.max_clip_end();
                let inst_end = track.instrument.as_ref().and_then(|instrument| {
                    instrument
                        .timeline_end
                        .into_iter()
                        .chain(instrument.spans.iter().map(|span| span.end))
                        .max()
                });
                match (clip_end, inst_end) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (Some(a), None) => Some(a),
                    (None, Some(b)) => Some(b),
                    (None, None) => None,
                }
            })
            .max();
        Ok(Self {
            project_track_ids: project_output::ProjectTrackIds::prepare(&tracks),
            audio_clip_views: Vec::new(),
            source_effects: Vec::new(),
            audible_end_frame,
            sample_rate,
            tracks,
            return_buses,
            return_feed_plan: return_feed_plan::ReturnFeedPlan::default(),
            signal_graph: None,
            tempo_map: None,
            tempo_max_micro_bpm: 0,
            midi_routing: Vec::new(),
            loop_region,
            master_gain,
            main_device_chain: Arc::from([]),
            main_output_latency_frames: 0,
            has_streamed_sources,
            requires_scalar_automation: false,
            shared_contexts: owned_shared::OwnedShared::untracked(shared_contexts),
            daw_modulation: None,
        })
    }

    pub(crate) fn shared_contexts(&self) -> &Arc<shared_analytic::SharedAnalyticContextTable> {
        &self.shared_contexts
    }
    pub fn gain_automation_capacity(&self) -> GainAutomationCapacity {
        let mut capacity = GainAutomationCapacity::default();
        for track in &self.tracks {
            if let Some(envelope) = &track.gain_envelope {
                let actual = envelope.capacity();
                capacity.authored_points += actual.authored_points;
                capacity.prepared_knots += actual.prepared_knots;
                capacity.allocated_knot_slots += actual.allocated_knot_slots;
                capacity.allocated_knot_bytes += actual.allocated_knot_bytes;
                capacity.authored_units += actual.authored_units;
                capacity.prepared_touch_spans += actual.prepared_touch_spans;
                capacity.prepared_touch_steps += actual.prepared_touch_steps;
                capacity.allocated_touch_bytes += actual.allocated_touch_bytes;
            }
        }
        capacity
    }
    /// Known causal startup delay; compensation does not remove physical latency.
    pub fn main_latency_frames(&self) -> u32 {
        self.main_output_latency_frames
    }
    /// Returns `true` when any active (non-bypassed) External Audio Effect or
    /// External Instrument is present on any track, return bus, source effect
    /// chain, or the Main device chain (including nested Drum/Instrument Racks).
    pub fn has_active_external_hardware_devices(&self) -> bool {
        fn is_external_hardware_type(type_id: hex_lattice_contract::DeviceTypeId) -> bool {
            type_id == hex_lattice_contract::EXTERNAL_AUDIO_EFFECT_TYPE_ID
                || type_id == hex_lattice_contract::EXTERNAL_INSTRUMENT_TYPE_ID
        }
        fn state_has_active_external_hardware(
            state: &hex_lattice_contract::NativeDeviceState,
            depth: usize,
        ) -> bool {
            if is_external_hardware_type(state.type_id()) {
                return true;
            }
            if depth >= hex_lattice::instrument_rack::INSTRUMENT_RACK_MAX_DEPTH {
                return false;
            }
            if state.type_id() == hex_lattice::drum_rack::DRUM_RACK_TYPE_ID
                && let Ok(spec) =
                    hex_lattice::drum_rack::DrumRackSpec::decode_and_migrate_state(state)
            {
                return spec.pads.iter().any(|pad| {
                    !pad.muted
                        && pad.state.as_ref().is_some_and(|child| {
                            state_has_active_external_hardware(child, depth + 1)
                        })
                });
            }
            if state.type_id() == hex_lattice::instrument_rack::INSTRUMENT_RACK_TYPE_ID
                && let Ok(spec) =
                    hex_lattice::instrument_rack::InstrumentRackSpec::decode_and_migrate_state(
                        state,
                    )
            {
                return spec.branches.iter().any(|branch| {
                    !branch.bypassed
                        && branch.state.as_ref().is_some_and(|child| {
                            state_has_active_external_hardware(child, depth + 1)
                        })
                });
            }
            false
        }
        fn chain_has_active_external_hardware(
            chain: &[hex_lattice::PreparedRuntimeInstance],
        ) -> bool {
            chain.iter().any(|instance| {
                !instance.bypassed && is_external_hardware_type(instance.device_type)
            })
        }

        chain_has_active_external_hardware(&self.main_device_chain)
            || self
                .return_buses
                .iter()
                .any(|bus| chain_has_active_external_hardware(&bus.device_chain))
            || self
                .source_effects
                .iter()
                .any(|stage| chain_has_active_external_hardware(&stage.instances))
            || self.tracks.iter().any(|track| {
                chain_has_active_external_hardware(&track.device_chain)
                    || (!track.instrument_bypassed
                        && track
                            .instrument_state
                            .as_ref()
                            .is_some_and(|state| state_has_active_external_hardware(state, 0)))
            })
    }
    /// Pre-Main arrival latency (aligned tracks/returns before serial Main processors).
    pub(crate) fn pre_main_arrival_latency_frames(&self) -> u32 {
        self.signal_graph
            .as_ref()
            .map_or(0, |graph| graph.main_latency())
    }
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
    pub fn loop_region(&self) -> Option<hex_project::LoopRegion> {
        self.loop_region
    }
    /// Exclusive end of all compiled audio and instrument output, if any.
    pub fn audible_end_frame(&self) -> Option<u64> {
        self.audible_end_frame
    }

    /// Conservative causal end of source material at pre-Main capture taps.
    ///
    /// The graph's pre-Main arrival includes routing compensation but excludes
    /// serial Main processors. All selected taps may therefore be covered even
    /// if some finish earlier. Processor residual tails are not included.
    pub fn untrimmed_capture_source_end_frame(&self) -> Result<Option<u64>, Invalid> {
        let latency = self
            .signal_graph
            .as_ref()
            .map_or(0, |graph| graph.main_latency());
        self.audible_end_frame
            .map(|end| {
                end.checked_add(u64::from(latency))
                    .ok_or(Invalid("pre-Main capture range overflow"))
            })
            .transpose()
    }

    /// Conservative causal end for the selected pre-Main outputs, including
    /// declared residual tails along their contributing graph paths. Unknown,
    /// over-budget or overflowing tails require an explicit export range.
    pub fn untrimmed_capture_end_frame(
        &self,
        captures: &[OutputCaptureId],
    ) -> Result<Option<u64>, Invalid> {
        if captures.len() > MAX_OUTPUT_CAPTURES {
            return Err(Invalid("too many capture outputs"));
        }
        let Some(source_end) = self.untrimmed_capture_source_end_frame()? else {
            return Ok(None);
        };
        let tail = match &self.signal_graph {
            Some(graph) => graph.output_tail_frames(self, Some(captures))?,
            None => 0,
        };
        self.checked_output_tail_end(source_end, tail).map(Some)
    }

    pub(crate) fn checked_output_tail_end(
        &self,
        source_end: u64,
        tail: u64,
    ) -> Result<u64, Invalid> {
        let limit = u64::from(self.sample_rate)
            .checked_mul(session_playback::MAX_FINITE_EFFECT_TAIL_SECONDS)
            .ok_or(Invalid("automatic output drain overflow"))?;
        if tail > limit {
            return Err(Invalid(
                "automatic output drain exceeds its bounded horizon",
            ));
        }
        source_end
            .checked_add(tail)
            .ok_or(Invalid("automatic output range overflow"))
    }

    /// Causal Main output end for an untrimmed, automatically sized offline
    /// range. Ordinary source-length exports trim startup separately and must
    /// continue to use `audible_end_frame`. Explicit ranges never use this bound.
    pub fn untrimmed_main_end_frame(&self) -> Result<Option<u64>, Invalid> {
        let Some(source_end) = self.audible_end_frame else {
            return Ok(None);
        };
        let tail = match &self.signal_graph {
            Some(graph) => graph.output_tail_frames(self, None)?,
            None => {
                let mut tail = 0_u64;
                for device in self
                    .main_device_chain
                    .iter()
                    .filter(|device| !device.bypassed)
                {
                    let output = device.definition.as_ref().map_or(
                        hex_lattice::OutputTail::Finite { max_tail_frames: 0 },
                        hex_lattice::PreparedProcessorFactory::output_tail,
                    );
                    let hex_lattice::OutputTail::Finite { max_tail_frames } = output else {
                        return Err(Invalid("automatic output tail is unbounded"));
                    };
                    tail = tail
                        .checked_add(max_tail_frames)
                        .ok_or(Invalid("automatic output tail overflows"))?;
                }
                tail
            }
        };
        let causal_end = source_end
            .checked_add(u64::from(self.main_output_latency_frames))
            .ok_or(Invalid("Main export range overflow"))?;
        self.checked_output_tail_end(causal_end, tail).map(Some)
    }

    pub fn device_meter(
        &self,
        device_id: u64,
    ) -> Option<&std::sync::Arc<hex_lattice::DeviceMeter>> {
        for track in &self.tracks {
            if track
                .instrument_id
                .is_some_and(|id| id.value() == device_id)
            {
                return Some(&track.instrument_meter);
            }
            if let Some(device) = track
                .device_chain
                .iter()
                .find(|device| device.device_id == device_id)
            {
                return Some(&device.meter);
            }
        }
        self.return_buses
            .iter()
            .flat_map(|bus| bus.device_chain.iter())
            .chain(self.main_device_chain.iter())
            .find(|device| device.device_id == device_id)
            .map(|device| &device.meter)
    }

    pub fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    pub(crate) fn return_buses(&self) -> &[ReturnBus] {
        &self.return_buses
    }

    pub(crate) fn streamed_sources(&self) -> impl Iterator<Item = &StreamedSourceMetadata> {
        self.tracks
            .iter()
            .flat_map(|track| track.clips.iter())
            .filter_map(|clip| clip.metadata.as_ref().and_then(|m| m.streamed.as_deref()))
    }
    /// Whether any clip needs streamed pages to produce audio.
    pub fn contains_streamed_sources(&self) -> bool {
        self.has_streamed_sources
    }

    pub fn master_mix(&self) -> PreparedMasterGain {
        self.master_gain
    }

    pub fn daw_modulation(&self) -> Option<&crate::daw_modulation::PreparedDawModulation> {
        self.daw_modulation.as_deref()
    }
}

/// Validated post-sum master stage, reusable by other track-source mixes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PreparedMasterGain {
    gain: f32,
    mono: bool,
}
impl PreparedMasterGain {
    pub fn new(gain: f32) -> Result<Self, Invalid> {
        Self::with_mono(gain, false)
    }

    pub fn with_mono(gain: f32, mono: bool) -> Result<Self, Invalid> {
        if !gain.is_finite() || !(0.0..=2.0).contains(&gain) {
            return Err(Invalid("master gain must be finite and within 0..2"));
        }
        Ok(Self { gain, mono })
    }

    pub fn value(self) -> f32 {
        self.gain
    }

    pub fn mono(self) -> bool {
        self.mono
    }

    /// Apply after all track contributions have been accumulated.
    pub fn apply(self, output: &mut [Frame]) {
        if self.mono {
            let scale = 0.5 * self.gain;
            for frame in output {
                let sum = (frame[0] + frame[1]) * scale;
                frame[0] = sum;
                frame[1] = sum;
            }
        } else if self.gain != 1.0 {
            for frame in output {
                frame[0] *= self.gain;
                frame[1] *= self.gain;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Audio, Clip};

    #[test]
    fn automatic_tail_end_refuses_overflow_and_excessive_drain() {
        let project = Project::new(48_000, Vec::new()).unwrap();
        let limit = 48_000 * session_playback::MAX_FINITE_EFFECT_TAIL_SECONDS;
        assert_eq!(
            project.checked_output_tail_end(1, limit).unwrap(),
            1 + limit
        );
        assert!(project.checked_output_tail_end(1, limit + 1).is_err());
        assert!(project.checked_output_tail_end(u64::MAX, 1).is_err());
    }

    #[test]
    fn project_rejects_mismatched_track_sample_rate_and_invalid_master_gain() {
        let a = Audio::new(44_100, vec![[0.0; 2]]).unwrap();
        let t = Track::new(vec![Clip::new(a, 0, 1, false).unwrap()], 1.0, false).unwrap();
        assert!(Project::new(48_000, vec![t]).is_err());
        assert!(PreparedMasterGain::new(-0.1).is_err());
        assert!(PreparedMasterGain::new(2.5).is_err());
        assert!(PreparedMasterGain::new(f32::NAN).is_err());
    }

    #[test]
    fn main_mono_sums_stereo_frames_and_prepares_incrementally() {
        use crate::{PreparedRevision, SessionPlayback, SessionPlaybackCommand, SineTable};
        use hex_project::{
            BeatTime, Command, Created, Editor, Project as SourceProject, TrackCommand,
        };
        use std::collections::BTreeMap;

        // Direct post-sum stage: stereo -> 0.5*(L+R)*gain, unity on mono, zero on anti-phase.
        let mut frames = [[1.0, 0.0], [0.5, 0.5], [0.8, -0.8]];
        PreparedMasterGain::with_mono(0.5, true)
            .unwrap()
            .apply(&mut frames);
        assert_eq!(frames, [[0.25, 0.25], [0.25, 0.25], [0.0, 0.0]]);

        // End-to-end playback with hard-left panned instrument + incremental MixerOnly toggle.
        let mut editor = Editor::new(SourceProject::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(TrackCommand::InsertTrackWithDevice {
                name: "left".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: hex_project::default_instrument_state().unwrap(),
            }))
            .unwrap()
        else {
            panic!("track");
        };
        editor
            .execute(Command::from(TrackCommand::Balance {
                track,
                balance: -1.0,
            }))
            .unwrap();
        let Created::Clip(clip) = editor
            .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(2).unwrap(),
            }))
            .unwrap()
        else {
            panic!("clip");
        };
        editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                clip,
                pitch: 60,
                start: BeatTime::ZERO,
                duration: BeatTime::from_quarters(1).unwrap(),
                velocity: 100,
                channel: 0,
            }))
            .unwrap();

        let render = |revision: Arc<PreparedRevision>| {
            let mut playback = SessionPlayback::new(revision).unwrap();
            playback.apply(SessionPlaybackCommand::Play).unwrap();
            let mut out = [[0.0_f32; 2]; 128];
            playback.render(&mut out).unwrap();
            out
        };
        let stereo_project = editor.project().clone();
        let stereo_rev = Arc::new(
            PreparedRevision::prepare(
                &stereo_project,
                &BTreeMap::new(),
                Arc::new(SineTable::new()),
                None,
            )
            .unwrap(),
        );
        let stereo_out = render(Arc::clone(&stereo_rev));
        assert!(stereo_out.iter().any(|f| f[0].abs() > 1e-3));
        assert!(stereo_out.iter().all(|f| f[1].abs() < 1e-6));

        editor
            .execute(Command::from(TrackCommand::ToggleMainMono))
            .unwrap();
        let mono_inc = Arc::new(
            PreparedRevision::try_prepare_incremental(
                &stereo_project,
                editor.project(),
                &stereo_rev,
            )
            .unwrap()
            .expect("toggling main mono must prepare incrementally"),
        );
        let mono_full = Arc::new(
            PreparedRevision::prepare(
                editor.project(),
                &BTreeMap::new(),
                Arc::new(SineTable::new()),
                None,
            )
            .unwrap(),
        );
        let mono_inc_out = render(mono_inc);
        let mono_full_out = render(mono_full);
        assert_eq!(mono_inc_out, mono_full_out);
        for (mono, stereo) in mono_inc_out.iter().zip(stereo_out.iter()) {
            let expected = 0.5 * (stereo[0] + stereo[1]);
            assert!((mono[0] - expected).abs() < 1e-6);
            assert_eq!(mono[0], mono[1]);
        }
    }
}
