//! Exact read-only observations copied from one compiled revision on control. These values own
//! only scalar MIDI gates/indexes/timing, graph latency, and scalar-atomic meter endpoints. They contain no
//! PCM, prepared revision, instrument/effect factory, native configuration or analytic context.
//! Consumers must correlate them with the actual applied output/context/audio revision.
use crate::midi_compile::{CompiledNoteSpan, SpanNode};
use crate::midi_template::PreparedMidiGateTemplate;
use crate::prepared_tempo::{
    AnchoredSessionTempoView, PreparedPeriodicSessionTempo, PreparedTempoMap,
    SessionBaseTimingView, SessionTimingView,
};
use crate::{
    Invalid, MidiSpanBuffer, OutputLatency, PreparedRevision, SessionClockAnchor,
    SessionMidiOrigin, SessionPlaybackOwner,
};
use hex_project::{BeatTime, ClipId, TrackId};
use std::sync::Arc;

/// Resource-free processing selection from one exact prepared graph.
/// Consumers must correlate this observation with its installed output/revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreparedDeviceProcessing {
    Native,
    Foreign,
    PoweredOff,
    Unavailable,
}

/// Borrowed read-only per-device render-work telemetry endpoint.
#[derive(Clone, Copy, Debug)]
pub struct DeviceRenderWorkMeter<'a> {
    pub device_id: u64,
    pub kind: hex_lattice_contract::DeviceTypeId,
    pub processing: PreparedDeviceProcessing,
    pub latency_frames: Option<u32>,
    pub meter: &'a hex_lattice::RenderWorkMeter,
}

#[derive(Debug)]
enum TimingLane {
    Effect,
    MutableInstrument,
    Unmeasured,
}

#[derive(Debug)]
struct Meter {
    id: u64,
    kind: hex_lattice_contract::DeviceTypeId,
    meter: Arc<hex_lattice::DeviceMeter>,
    processing: PreparedDeviceProcessing,
    latency: Option<crate::ProcessorGraphLatency>,
    timing: TimingLane,
}
#[derive(Debug)]
struct TrackGates {
    track: TrackId,
    output_meter: Arc<hex_lattice::DeviceMeter>,
    latency: Option<OutputLatency>,
    route: TrackId,
    spans: Vec<CompiledNoteSpan>,
    nodes: Vec<SpanNode>,
    root: Option<usize>,
    has_instrument: bool,
}
#[derive(Debug)]
struct ReturnMeter {
    id: hex_project::ReturnId,
    meter: Arc<hex_lattice::DeviceMeter>,
    latency: Option<OutputLatency>,
}
#[derive(Debug)]
struct SessionGates {
    track: TrackId,
    clip: ClipId,
    enabled: bool,
    gates: PreparedMidiGateTemplate,
}

/// Resource-free exact gate schedules, including routed Session MIDI and periodic tempo.
/// Every admitted track is represented, including audio/group/noninstrument tracks. Queries use
/// the playback reporter and existing fixed span buffer/work bounds, never sampled drawing data.
#[derive(Debug)]
pub struct PreparedMidiActivity {
    tracks: Vec<TrackGates>,
    // Keep render-work iteration in graph order while serving display-rate
    // queries from a compact index sorted by canonical track ID.
    track_index: Vec<(TrackId, usize)>,
    session: Vec<SessionGates>,
    timing: PreparedTempoMap,
    periodic: Option<PreparedPeriodicSessionTempo>,
    tempo_unavailable: bool,
}
/// Bounded read-only telemetry for one actual submitted graph. Holding this projection cannot
/// extend original PCM/configuration/factory lifetime. Control retains and charges an anchor
/// independently of graph return until all external projection copies have physically retired.
#[derive(Debug)]
pub struct PreparedPlaybackObservation {
    requires_control_sampler_sources: bool,
    meters: Vec<Meter>,
    returns: Vec<ReturnMeter>,
    activity: PreparedMidiActivity,
    sample_rate: u32,
    main_latency: Option<OutputLatency>,
    native_parameter_input: Option<crate::NativeParameterInputTarget>,
    daw_modulation: Option<Arc<crate::daw_modulation::DawModulationMeter>>,
}

impl PreparedPlaybackObservation {
    /// Whether this revision depends on private sampler sources for a nonzero seek.
    pub fn requires_control_sampler_sources(&self) -> bool {
        self.requires_control_sampler_sources
    }

    /// The exact native input prepared on this graph, if any. The caller must
    /// correlate the observation with the applied output and audio revision.
    pub fn native_parameter_input_target(&self) -> Option<crate::NativeParameterInputTarget> {
        self.native_parameter_input
    }

    /// Control-only opt-in for Track/Return render-work sampling. These are the
    /// existing scalar endpoints, not new graph/processor/resource owners.
    /// Only enable an observation correlated with the applied output/revision.
    pub fn set_render_work_enabled(&self, enabled: bool) {
        for (_, meter) in self.render_work_meters() {
            meter.set_enabled(enabled);
        }
    }

    /// Stable canonical identities for sampled local audio-thread work. A
    /// missing sample is unknown/disabled, not zero. Main, detached historical
    /// tails and other shared costs remain in the global callback meter.
    pub fn render_work_meters(
        &self,
    ) -> impl Iterator<Item = (crate::OutputCaptureId, &hex_lattice::RenderWorkMeter)> {
        self.activity
            .tracks
            .iter()
            .map(|track| {
                (
                    crate::OutputCaptureId::Track(track.track),
                    track.output_meter.render_work(),
                )
            })
            .chain(self.returns.iter().map(|bus| {
                (
                    crate::OutputCaptureId::Return(bus.id),
                    bus.meter.render_work(),
                )
            }))
    }

    /// Enable independently ranked effects and mutable instruments without
    /// switching the track meter on or off.
    pub fn set_device_render_work_enabled(&self, enabled: bool) {
        for entry in self.device_render_work_meters() {
            entry.meter.set_enabled(enabled);
        }
    }

    /// Stable canonical identities for sampled per-device audio-thread work.
    /// A missing sample is unknown/disabled, not zero.
    pub fn device_render_work_meters(&self) -> impl Iterator<Item = DeviceRenderWorkMeter<'_>> {
        self.meters.iter().filter_map(|entry| {
            let meter = match entry.timing {
                TimingLane::MutableInstrument => entry.meter.instrument_work(),
                TimingLane::Unmeasured => return None,
                TimingLane::Effect => entry.meter.render_work(),
            };
            Some(DeviceRenderWorkMeter {
                device_id: entry.id,
                kind: entry.kind,
                processing: entry.processing,
                latency_frames: entry.latency.map(|latency| latency.stage_frames),
                meter,
            })
        })
    }

    /// Finite requested construction storage before allocation, including the outer Arc header
    /// and conservative backing for shared meter endpoints. Actual capacities are checked after
    /// capture. This is control metadata accounting, not allocator/RSS or graph provenance.
    pub fn preparation_storage_quote_on_control(
        revision: &PreparedRevision,
    ) -> Result<usize, Invalid> {
        Self::storage_quote(
            revision,
            crate::session_inventory::EffectiveSessionMidi::new(revision.session(), None),
        )
    }
    pub(crate) fn storage_quote(
        revision: &PreparedRevision,
        midi: crate::session_inventory::EffectiveSessionMidi<'_>,
    ) -> Result<usize, Invalid> {
        let count = meter_sources(revision).count();
        if count > hex_project::MAX_DEVICES {
            return Err(Invalid("observation device count exceeds its limit"));
        }
        let mut bytes = std::mem::size_of::<Self>()
            .checked_add(2 * std::mem::size_of::<usize>())
            .and_then(|n| {
                n.checked_add(
                    count.checked_mul(std::mem::size_of::<Meter>() + meter_backing_bytes())?,
                )
            })
            .ok_or(Invalid("observation storage overflow"))?;
        add(
            &mut bytes,
            revision
                .arrangement()
                .return_buses()
                .len()
                .checked_mul(std::mem::size_of::<ReturnMeter>() + meter_backing_bytes()),
        )?;
        add(
            &mut bytes,
            revision.session().timing().observation_copy_quote(),
        )?;
        add(
            &mut bytes,
            revision.arrangement().tracks().len().checked_mul(
                std::mem::size_of::<TrackGates>()
                    + std::mem::size_of::<(TrackId, usize)>()
                    + meter_backing_bytes(),
            ),
        )?;
        for track in revision.arrangement().tracks() {
            if let Some(source) = &track.instrument {
                add(
                    &mut bytes,
                    source
                        .spans
                        .len()
                        .checked_mul(std::mem::size_of::<CompiledNoteSpan>()),
                )?;
                add(
                    &mut bytes,
                    source
                        .nodes
                        .len()
                        .checked_mul(std::mem::size_of::<SpanNode>()),
                )?;
            }
        }
        for clip in midi.activity_midi_clips() {
            add(&mut bytes, Some(std::mem::size_of::<SessionGates>()))?;
            add(
                &mut bytes,
                clip.instrument_template()
                    .gate_capture_quote()
                    .and_then(|n| n.checked_sub(std::mem::size_of::<PreparedMidiGateTemplate>())),
            )?;
        }
        if let Some(plan) = revision.arrangement().daw_modulation() {
            add(&mut bytes, Some(plan.meter().storage_bytes()))?;
        }
        Ok(bytes)
    }
    pub fn prepare_on_control(revision: &PreparedRevision) -> Result<Self, Invalid> {
        Self::prepare_effective(
            revision,
            crate::session_inventory::EffectiveSessionMidi::new(revision.session(), None),
            revision.session().periodic_tempo(),
            revision.session().periodic_tempo_error().is_some(),
        )
    }
    pub(crate) fn prepare_effective(
        revision: &PreparedRevision,
        midi: crate::session_inventory::EffectiveSessionMidi<'_>,
        periodic: Option<PreparedPeriodicSessionTempo>,
        tempo_unavailable: bool,
    ) -> Result<Self, Invalid> {
        let quote = Self::storage_quote(revision, midi)?;
        let mut meters = reserved(meter_sources(revision).count())?;
        let arrangement = revision.arrangement();
        let graph = arrangement.signal_graph.as_deref();
        for (id, kind, meter, processing, generator_track) in meter_sources(revision) {
            meters.push(Meter {
                id,
                kind,
                meter: Arc::clone(meter),
                processing,
                latency: graph.and_then(|graph| {
                    graph.processor_latency(
                        id,
                        generator_track.and_then(crate::Track::canonical_track_id),
                    )
                }),
                timing: match generator_track {
                    None => TimingLane::Effect,
                    Some(track) if track.instrument.as_ref().is_some_and(|i| i.mutable) => {
                        TimingLane::MutableInstrument
                    }
                    Some(_) => TimingLane::Unmeasured,
                },
            });
        }
        meters.sort_unstable_by_key(|meter| meter.id);
        if meters.windows(2).any(|pair| pair[0].id == pair[1].id) {
            return Err(Invalid("observation device identity is duplicated"));
        }
        let mut tracks = reserved(arrangement.tracks().len())?;
        let mut returns = reserved(arrangement.return_buses().len())?;
        for (index, bus) in arrangement.return_buses().iter().enumerate() {
            returns.push(ReturnMeter {
                id: bus.id,
                meter: Arc::clone(&bus.output_meter),
                latency: graph.and_then(|graph| graph.return_latency(index)),
            });
        }
        for (index, track) in arrangement.tracks().iter().enumerate() {
            let id = track
                .canonical_track_id()
                .ok_or(Invalid("observation track identity unavailable"))?;
            let (spans, nodes, root) = match &track.instrument {
                Some(source) => (copy(&source.spans)?, copy(&source.nodes)?, source.root),
                None => (Vec::new(), Vec::new(), None),
            };
            tracks.push(TrackGates {
                track: id,
                output_meter: Arc::clone(&track.instrument_meter),
                latency: graph
                    .and_then(|graph| graph.track_latency(index, track.instrument_position())),
                route: revision.midi_activity_route_for(track)?,
                spans,
                nodes,
                root,
                has_instrument: track.instrument.is_some(),
            });
        }
        let mut track_index = reserved(tracks.len())?;
        track_index.extend(tracks.iter().enumerate().map(|(i, item)| (item.track, i)));
        track_index.sort_unstable_by_key(|&(id, _)| id);
        let mut session = reserved(midi.activity_midi_clips().count())?;
        for clip in midi.activity_midi_clips() {
            session.push(SessionGates {
                track: clip.track,
                clip: clip.id,
                enabled: clip.instrument_enabled(),
                gates: clip
                    .instrument_template()
                    .capture_gate_template()
                    .map_err(|_| Invalid("could not capture activity gates"))?,
            });
        }
        session.sort_unstable_by_key(|source| (source.clip.value(), source.track));
        let result = Self {
            requires_control_sampler_sources: revision.requires_control_sampler_sources(),
            meters,
            returns,
            sample_rate: arrangement.sample_rate(),
            main_latency: graph.and_then(|graph| graph.main_output_latency()),
            native_parameter_input: revision.native_parameter_input_target(),
            daw_modulation: arrangement
                .daw_modulation()
                .map(|plan| Arc::clone(plan.meter())),
            activity: PreparedMidiActivity {
                tracks,
                track_index,
                session,
                timing: revision.session().timing().observation_copy()?,
                periodic,
                tempo_unavailable,
            },
        };
        if result
            .retained_bytes_on_control()
            .is_none_or(|bytes| bytes > quote)
        {
            return Err(Invalid(
                "observation allocation exceeds its construction quote",
            ));
        }
        Ok(result)
    }
    /// Borrow an endpoint without allowing its owner to escape the charged observation.
    pub fn meter(
        &self,
        device_id: u64,
        device_type: hex_lattice_contract::DeviceTypeId,
    ) -> Option<&hex_lattice::DeviceMeter> {
        self.meters
            .binary_search_by_key(&device_id, |meter| meter.id)
            .ok()
            .and_then(|index| self.meters.get(index))
            .filter(|meter| meter.kind == device_type)
            .map(|meter| meter.meter.as_ref())
    }
    /// Modulators driving the mixer or other devices, if any.
    pub fn daw_modulation(&self) -> Option<&crate::daw_modulation::DawModulationMeter> {
        self.daw_modulation.as_deref()
    }
    pub fn activity(&self) -> &PreparedMidiActivity {
        &self.activity
    }
    /// Admitted algorithmic facts. Correlate this observation with the actual
    /// applied audio revision before displaying them.
    pub fn track_latency(&self, track: TrackId) -> Option<OutputLatency> {
        self.activity.track(track)?.latency
    }
    pub fn return_latency(&self, id: hex_project::ReturnId) -> Option<OutputLatency> {
        self.returns.iter().find(|item| item.id == id)?.latency
    }
    /// Graph-only transit for an exact canonical device and type. Match this
    /// observation to the applied output/context/audio revision. Missing stages
    /// or graphs are unavailable, not zero. These scalar facts retain no graph
    /// and cannot authorize native preparation or publication; hardware I/O and
    /// foreign bridge placement must be resolved before reporting SDK timing.
    pub fn processor_latency(
        &self,
        device_id: u64,
        device_type: hex_lattice_contract::DeviceTypeId,
    ) -> Option<crate::ProcessorGraphLatency> {
        self.meters
            .binary_search_by_key(&device_id, |meter| meter.id)
            .ok()
            .and_then(|index| self.meters.get(index))
            .filter(|meter| meter.kind == device_type)?
            .latency
    }
    pub fn main_latency(&self) -> Option<OutputLatency> {
        self.main_latency
    }
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
    /// Borrow the independently drained post-fader peak for a canonical track.
    /// The caller must match this observation to the applied audio revision.
    pub fn track_output_meter(&self, track: TrackId) -> Option<&hex_lattice::DeviceMeter> {
        self.activity
            .track(track)
            .map(|item| item.output_meter.as_ref())
    }
    /// Borrow a return's independently drained post-fader peak.
    pub fn return_output_meter(
        &self,
        id: hex_project::ReturnId,
    ) -> Option<&hex_lattice::DeviceMeter> {
        self.returns
            .iter()
            .find(|item| item.id == id)
            .map(|item| item.meter.as_ref())
    }
    /// Whether this exact compiled device selected a foreign processor. This
    /// scalar is not native admission or ACK: consumers must first match this
    /// observation to the actual applied output/context/audio revision.
    pub fn foreign_processor(
        &self,
        device_id: u64,
        device_type: hex_lattice_contract::DeviceTypeId,
    ) -> Option<bool> {
        self.processor_status(device_id, device_type)
            .map(|status| status == PreparedDeviceProcessing::Foreign)
    }

    /// Explicit Off is distinct from native processing and unavailable hosting.
    /// This scalar observation grants no source or installation authority.
    pub fn processor_status(
        &self,
        device_id: u64,
        device_type: hex_lattice_contract::DeviceTypeId,
    ) -> Option<PreparedDeviceProcessing> {
        self.meters
            .binary_search_by_key(&device_id, |meter| meter.id)
            .ok()
            .and_then(|index| self.meters.get(index))
            .filter(|meter| meter.kind == device_type)
            .map(|meter| meter.processing)
    }
    pub fn retained_bytes_on_control(&self) -> Option<usize> {
        let mut bytes = std::mem::size_of::<Self>()
            .checked_add(2 * std::mem::size_of::<usize>())?
            .checked_add(
                self.daw_modulation
                    .as_ref()
                    .map_or(0, |meter| meter.storage_bytes()),
            )?
            .checked_add(
                self.meters
                    .capacity()
                    .checked_mul(std::mem::size_of::<Meter>())?,
            )?
            .checked_add(self.meters.len().checked_mul(meter_backing_bytes())?)?
            .checked_add(
                self.returns
                    .capacity()
                    .checked_mul(std::mem::size_of::<ReturnMeter>())?,
            )?
            .checked_add(self.returns.len().checked_mul(meter_backing_bytes())?)?
            .checked_add(
                self.activity
                    .track_index
                    .capacity()
                    .checked_mul(std::mem::size_of::<(TrackId, usize)>())?,
            )?
            .checked_add(
                self.activity
                    .tracks
                    .capacity()
                    .checked_mul(std::mem::size_of::<TrackGates>())?,
            )?
            .checked_add(
                self.activity
                    .tracks
                    .len()
                    .checked_mul(meter_backing_bytes())?,
            )?
            .checked_add(
                self.activity
                    .session
                    .capacity()
                    .checked_mul(std::mem::size_of::<SessionGates>())?,
            )?
            .checked_add(self.activity.timing.observation_heap_bytes()?)?;
        for track in &self.activity.tracks {
            bytes = bytes
                .checked_add(
                    track
                        .spans
                        .capacity()
                        .checked_mul(std::mem::size_of::<CompiledNoteSpan>())?,
                )?
                .checked_add(
                    track
                        .nodes
                        .capacity()
                        .checked_mul(std::mem::size_of::<SpanNode>())?,
                )?;
        }
        for clip in &self.activity.session {
            bytes = bytes.checked_add(
                clip.gates
                    .storage_bytes()?
                    .checked_sub(std::mem::size_of::<PreparedMidiGateTemplate>())?,
            )?;
        }
        Some(bytes)
    }
}
impl PreparedMidiActivity {
    fn track(&self, id: TrackId) -> Option<&TrackGates> {
        let index = self
            .track_index
            .binary_search_by_key(&id, |&(track, _)| track)
            .ok()?;
        self.tracks.get(self.track_index[index].1)
    }

    pub fn route_track(&self, track: TrackId) -> Result<TrackId, Invalid> {
        self.track(track)
            .map(|candidate| candidate.route)
            .ok_or(Invalid("midi activity track is unavailable"))
    }
    pub fn session_midi_clip(&self, track: TrackId, clip_id: u64) -> Option<ClipId> {
        self.session_gates(track, clip_id).map(|source| source.clip)
    }

    fn session_gates(&self, track: TrackId, clip_id: u64) -> Option<&SessionGates> {
        self.session
            .binary_search_by_key(&(clip_id, track), |source| {
                (source.clip.value(), source.track)
            })
            .ok()
            .map(|index| &self.session[index])
    }
    /// Resolve an accepted performance cursor on the exact Session clock,
    /// including periodic tempo and the applied runtime's revision translation.
    pub fn performance_beat_at(
        &self,
        frame: u64,
        clock_anchor: Option<SessionClockAnchor>,
    ) -> Result<BeatTime, Invalid> {
        use crate::MidiTiming;
        self.activity_timing(clock_anchor)?
            .frame_to_beat(frame)
            .map_err(|_| Invalid("midi activity performance beat is unavailable"))
    }

    /// Map the playback cursor of a grid-bound recording through the audible clock.
    pub fn recorded_audio_frame(
        &self,
        clip: &hex_project::SessionAudioClip,
        launch: u64,
        frame: u64,
        clock_anchor: Option<SessionClockAnchor>,
    ) -> Option<u64> {
        let timing = self.activity_timing(clock_anchor).ok()?;
        crate::session_playback::recording_clock::AudioCycle::recorded_frame(
            &timing, clip, launch, frame,
        )
    }

    fn activity_timing(
        &self,
        clock_anchor: Option<SessionClockAnchor>,
    ) -> Result<SessionTimingView<'_>, Invalid> {
        if self.tempo_unavailable {
            return Err(Invalid("midi activity tempo is unavailable"));
        }
        let base = self
            .periodic
            .map_or(SessionBaseTimingView::Canonical(&self.timing), |periodic| {
                SessionBaseTimingView::Periodic(periodic.view(&self.timing))
            });
        Ok(clock_anchor.map_or_else(
            || SessionTimingView::from_base(base),
            |anchor| SessionTimingView::Anchored(AnchoredSessionTempoView::new(base, anchor)),
        ))
    }

    pub fn gate_keys(
        &self,
        track: TrackId,
        owner: SessionPlaybackOwner,
        origin: Option<SessionMidiOrigin>,
        clock_anchor: Option<SessionClockAnchor>,
        cursors: (u64, u64),
        spans: &mut MidiSpanBuffer,
    ) -> Result<[u64; 2], Invalid> {
        Ok(self
            .gate_activity(track, owner, origin, clock_anchor, cursors, spans)?
            .0)
    }

    /// The gate mask and greatest sounding velocity at each pitch for the
    /// same applied cursor. Release tails are excluded.
    pub fn gate_activity(
        &self,
        track: TrackId,
        owner: SessionPlaybackOwner,
        origin: Option<SessionMidiOrigin>,
        clock_anchor: Option<SessionClockAnchor>,
        cursors: (u64, u64),
        spans: &mut MidiSpanBuffer,
    ) -> Result<([u64; 2], [u8; 128]), Invalid> {
        let mut keys = [0; 2];
        let mut velocities = [0u8; 128];
        let mut mark = |pitch: u8, velocity: u8| {
            let index = usize::from(pitch);
            keys[index / 64] |= 1u64 << (pitch % 64);
            velocities[index] = velocities[index].max(velocity);
        };
        match owner {
            SessionPlaybackOwner::Arrangement => {
                let source = self
                    .track(track)
                    .ok_or(Invalid("midi activity track is unavailable"))?;
                if !source.has_instrument {
                    return Ok((keys, velocities));
                }
                let end = cursors
                    .0
                    .checked_add(1)
                    .ok_or(Invalid("midi activity frame exhausted"))?;
                crate::midi_activity::visit_arrangement_spans(
                    &source.spans,
                    &source.nodes,
                    source.root,
                    cursors.0,
                    end,
                    crate::midi_compile::SpanQuery::Gates,
                    |span| {
                        if span.start <= cursors.0 && cursors.0 < span.gate_end {
                            mark(span.pitch, span.velocity);
                        }
                    },
                );
            }
            SessionPlaybackOwner::Session { clip } => {
                let source = self
                    .session_gates(track, clip.value())
                    .ok_or(Invalid("midi activity source is unavailable"))?;
                if source.enabled {
                    let origin = origin.ok_or(Invalid("midi activity origin is unavailable"))?;
                    let timing = self.activity_timing(clock_anchor)?;
                    source
                        .gates
                        .query_with_origin(
                            origin,
                            &timing,
                            cursors.1,
                            cursors
                                .1
                                .checked_add(1)
                                .ok_or(Invalid("midi activity frame exhausted"))?,
                            spans,
                        )
                        .map_err(|_| Invalid("midi activity query was refused"))?;
                    for span in spans.spans() {
                        if span.start_frame <= cursors.1 && cursors.1 < span.gate_end_frame {
                            mark(span.pitch, span.velocity);
                        }
                    }
                }
            }
            SessionPlaybackOwner::Silence => {}
        }
        Ok((keys, velocities))
    }
}
fn meter_backing_bytes() -> usize {
    std::mem::size_of::<hex_lattice::DeviceMeter>() + 2 * std::mem::size_of::<usize>()
}
fn meter_sources(
    revision: &PreparedRevision,
) -> impl Iterator<
    Item = (
        u64,
        hex_lattice_contract::DeviceTypeId,
        &Arc<hex_lattice::DeviceMeter>,
        PreparedDeviceProcessing,
        Option<&crate::Track>,
    ),
> + Clone {
    revision
        .arrangement()
        .tracks()
        .iter()
        .flat_map(|track| {
            track
                .instrument_id
                .zip(track.instrument_state.as_ref())
                .map(|(id, state)| {
                    (
                        id.value(),
                        state.type_id(),
                        &track.instrument_meter,
                        if track.foreign_instrument.is_some() {
                            PreparedDeviceProcessing::Foreign
                        } else if state.type_id()
                            == hex_lattice_contract::DeviceTypeId::from_static("hex.vst3")
                        {
                            PreparedDeviceProcessing::Unavailable
                        } else {
                            PreparedDeviceProcessing::Native
                        },
                        Some(track),
                    )
                })
                .into_iter()
                .chain(track.device_chain.iter().map(|device| {
                    (
                        device.device_id,
                        device.device_type,
                        &device.meter,
                        processor_kind(device),
                        None,
                    )
                }))
        })
        .chain(
            revision
                .arrangement()
                .return_buses()
                .iter()
                .flat_map(|bus| bus.device_chain.iter())
                .chain(revision.arrangement().main_device_chain.iter())
                .map(|device| {
                    (
                        device.device_id,
                        device.device_type,
                        &device.meter,
                        processor_kind(device),
                        None,
                    )
                }),
        )
}
fn processor_kind(device: &hex_lattice::PreparedRuntimeInstance) -> PreparedDeviceProcessing {
    match device.definition.as_ref() {
        Some(hex_lattice::PreparedProcessorFactory::PoweredOff) => {
            PreparedDeviceProcessing::PoweredOff
        }
        Some(hex_lattice::PreparedProcessorFactory::Foreign(_)) => {
            PreparedDeviceProcessing::Foreign
        }
        None if matches!(
            device.device_type,
            hex_lattice_contract::VST3_DEVICE_TYPE_ID | hex_lattice_contract::CLAP_DEVICE_TYPE_ID
        ) =>
        {
            PreparedDeviceProcessing::Unavailable
        }
        _ => PreparedDeviceProcessing::Native,
    }
}

fn add(total: &mut usize, bytes: Option<usize>) -> Result<(), Invalid> {
    *total = total
        .checked_add(bytes.ok_or(Invalid("observation storage overflow"))?)
        .ok_or(Invalid("observation storage overflow"))?;
    Ok(())
}
fn reserved<T>(count: usize) -> Result<Vec<T>, Invalid> {
    let mut result = Vec::new();
    result
        .try_reserve_exact(count)
        .map_err(|_| Invalid("could not reserve observation storage"))?;
    Ok(result)
}
fn copy<T: Clone>(source: &[T]) -> Result<Vec<T>, Invalid> {
    let mut result = reserved(source.len())?;
    result.extend_from_slice(source);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::signal_graph::tests::{fixture, prepare};
    use hex_project::Command;

    #[test]
    fn reordered_tracks_keep_meter_latency_and_route_identity() {
        let mut f = fixture(&[&[3], &[7], &[5]], 32);
        let [a, b, c] = f.tracks[..] else {
            panic!("three tracks")
        };
        f.editor
            .execute(Command::from(hex_project::TrackCommand::MoveTrackBefore {
                track: c,
                before: Some(a),
            }))
            .unwrap();
        let revision = prepare(&f).unwrap();
        let observation = PreparedPlaybackObservation::prepare_on_control(&revision).unwrap();
        let mut meters = observation.render_work_meters();
        for (track, latency) in [(c, 5), (a, 3), (b, 7)] {
            let (owner, work) = meters.next().unwrap();
            assert_eq!(owner, crate::OutputCaptureId::Track(track));
            assert!(std::ptr::eq(
                work,
                observation.track_output_meter(track).unwrap().render_work()
            ));
            assert_eq!(
                observation.track_latency(track).unwrap().local_frames,
                latency
            );
            assert_eq!(observation.activity().route_track(track).unwrap(), track);
        }
        let missing = fixture(&[&[], &[], &[], &[]], 32).tracks[3];
        assert!(observation.track_output_meter(missing).is_none());
        assert!(observation.track_latency(missing).is_none());
        assert!(observation.activity().route_track(missing).is_err());
    }

    #[test]
    fn processor_observation_resolves_generator_identity_and_charges_scalar_storage() {
        let mut f = fixture(&[&[3]], 32);
        f.editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertInstrument {
                    track: f.tracks[0],
                    state: hex_project::test_instrument_state().unwrap(),
                },
            ))
            .unwrap();
        let instrument = f
            .editor
            .project()
            .track(f.tracks[0])
            .unwrap()
            .instrument()
            .unwrap();
        let id = instrument.id();
        let kind = instrument.state().type_id();
        let revision = prepare(&f).unwrap();
        let quote =
            PreparedPlaybackObservation::preparation_storage_quote_on_control(&revision).unwrap();
        let observation = PreparedPlaybackObservation::prepare_on_control(&revision).unwrap();
        assert!(observation.retained_bytes_on_control().unwrap() <= quote);
        drop(revision);
        assert_eq!(
            observation.processor_latency(id.value(), kind),
            Some(crate::ProcessorGraphLatency {
                upstream_frames: 0,
                stage_frames: 0,
                downstream_frames: 3,
            })
        );
        assert_eq!(
            observation.processor_latency(
                id.value(),
                hex_lattice_contract::DeviceTypeId::from_static("wrong.type")
            ),
            None
        );
        assert_eq!(observation.processor_latency(u64::MAX, kind), None);
        f.editor
            .execute(Command::from(hex_project::DeviceCommand::SetDeviceBypass {
                device: id,
                bypassed: true,
            }))
            .unwrap();
        let bypassed =
            PreparedPlaybackObservation::prepare_on_control(&prepare(&f).unwrap()).unwrap();
        assert_eq!(
            bypassed.processor_latency(id.value(), kind),
            None,
            "an absent generator is unavailable, not zero latency"
        );
    }
}
