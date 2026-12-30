//! Incremental preparation fast-paths for frame fades, mixer/automation, MIDI-note,
//! and latency-preserving native effect state/automation deltas.
//!
//! When an edit touches only scalar mixer fields or track mixer automation
//! lanes (Mute, Solo, Track Gain/Balance, `gain_lane`, `balance_lane`,
//! `mute_lane`, Master Gain, Return Gain/Mute, Send/Feed levels), Arrangement
//! clip fades on unchanged resident sources, MIDI notes on unchanged tracks/instruments,
//! or latency-preserving built-in
//! effect parameters or automation on a single chain, this module produces a
//! `PreparedRevision` semantically identical to full compilation while
//! skipping:
//! - `SignalGraph` / `LatencyPlan` rebuilding
//! - unrelated tracks' audio clip, MIDI, and effect compilation
//! - `PreparedSessionInventory` rebuilding and Sampler PCM factory rescans
//! - `AudioClipWaveform` rebuilding (caller reuses existing waveforms because
//!   `audio_clip_views` is untouched)
//!
//! Any edit outside these proven classes returns `Ok(None)` so the caller falls
//! back to the full compiler with zero loss of validation or fidelity.
mod apply;
use apply::{prepare_arrangement_midi, prepare_single_effect_chain};

use super::*;
use crate::{
    PreparedMasterGain, PreparedTrackMix, TrackSoloSelection, serial_effect_power::EffectPower,
    signal_graph::UpdatedSignalGraph,
};
use hex_lattice_contract::{CLAP_DEVICE_TYPE_ID, VST3_DEVICE_TYPE_ID};

#[derive(Clone, Copy, PartialEq, Eq)]
enum EffectChainTarget {
    Track(usize),
    Return(usize),
    Main,
}

enum IncrementalDelta {
    /// Only scalar mixer values, mute/solo flags, track gain/balance/mute
    /// automation lanes, send gains, or return feed gains changed.
    MixerOnly,
    ClipFades(Vec<(usize, usize, hex_project::ClipFade)>),
    /// Only Arrangement `midi_clips()` changed on the listed track indices,
    /// optionally alongside scalar mixer / track mixer-automation deltas
    /// (for example duplicating a MIDI time selection with following automation).
    ArrangementMidi {
        changed_tracks: Vec<usize>,
        mixer_changed: bool,
    },
    /// Only non-VST3 native effect state payloads or automation lanes changed on
    /// one chain with identical topology.
    SingleEffectChain(EffectChainTarget),
}

impl PreparedRevision {
    /// Attempt to incrementally derive a new `PreparedRevision` from an already
    /// compiled `(previous_project, previous_revision)` pair.
    ///
    /// Returns `Ok(Some(revision))` when the delta is proven to be a pure mixer
    /// or track gain/balance/mute automation edit, Arrangement MIDI-note edit,
    /// or latency-preserving single-chain native effect parameter/automation
    /// edit. The resulting revision leaves `arrangement().audio_clip_views()`
    /// unchanged and preserves `resource_scope` / `device_resource_scope` so
    /// callers can reuse their retained `PreparedDeviceResources` and
    /// `AudioClipWaveform` cache without rescanning Sampler PCM or rebuilding
    /// `SignalGraph`.
    ///
    /// Returns `Ok(None)` for any structural, audio-clip, routing, timing,
    /// tuning, Session, or VST3 change so callers run the full compiler.
    pub fn try_prepare_incremental(
        previous_project: &Project,
        project: &Project,
        previous_revision: &Self,
    ) -> Result<Option<Self>, Invalid> {
        Self::incremental(previous_project, project, previous_revision, false)
    }

    /// As in `try_prepare_incremental`, retaining live automation eligibility
    /// on rebuilt chains of the resident playback graph. Also accepts pure
    /// frame-envelope edits with unchanged source PCM and waveform views.
    pub fn try_prepare_resident_incremental(
        previous_project: &Project,
        project: &Project,
        previous_revision: &Self,
    ) -> Result<Option<Self>, Invalid> {
        Self::incremental(previous_project, project, previous_revision, true)
    }

    fn incremental(
        previous_project: &Project,
        project: &Project,
        previous_revision: &Self,
        live_inputs: bool,
    ) -> Result<Option<Self>, Invalid> {
        if previous_revision.gain_recording_track.is_some()
            || previous_revision.native_parameter_input.is_some()
            || previous_revision.scalar_automation.is_some()
            || !previous_revision.foreign_automation.is_empty()
            || previous_revision.arrangement().daw_modulation.is_some()
            || project.devices().any(|device| {
                device.modulation().routes().iter().any(|route| {
                    matches!(
                        route.destination,
                        hex_project::ModulationDestination::PeerDevice { .. }
                            | hex_project::ModulationDestination::Mixer(_)
                    )
                })
            })
        {
            return Ok(None);
        }
        // Classification and partial MIDI compilation must observe the
        // same timing and dynamics as the full arrangement compiler.
        let previous = previous_project
            .groove_playback()
            .map_err(|e| Invalid(e.0))?;
        let current = project.groove_playback().map_err(|e| Invalid(e.0))?;
        let (previous_project, project) = (previous.as_ref(), current.as_ref());
        let Some(delta) = classify_delta(previous_project, project, previous_revision) else {
            return Ok(None);
        };
        match delta {
            IncrementalDelta::ClipFades(changes) => {
                if !live_inputs {
                    return Ok(None);
                }
                let mut arrangement = previous_revision.arrangement().as_ref().clone();
                for (track, index, fade) in changes {
                    let clip = &mut arrangement.tracks[track].clips[index];
                    *clip = clip.clone().with_fade(fade)?;
                }
                finish_arrangement_update(project, previous_revision, arrangement).map(Some)
            }
            IncrementalDelta::MixerOnly => {
                prepare_mixer_only(previous_project, project, previous_revision).map(Some)
            }
            IncrementalDelta::ArrangementMidi {
                changed_tracks,
                mixer_changed,
            } => {
                let Some(midi_updated) = prepare_arrangement_midi(
                    previous_project,
                    project,
                    previous_revision,
                    &changed_tracks,
                )?
                else {
                    return Ok(None);
                };
                if mixer_changed {
                    prepare_mixer_only(previous_project, project, &midi_updated).map(Some)
                } else {
                    Ok(Some(midi_updated))
                }
            }
            IncrementalDelta::SingleEffectChain(target) => prepare_single_effect_chain(
                previous_project,
                project,
                previous_revision,
                target,
                live_inputs,
            ),
        }
    }
}

fn classify_delta(
    previous: &Project,
    project: &Project,
    previous_revision: &PreparedRevision,
) -> Option<IncrementalDelta> {
    if previous.sample_rate() != project.sample_rate()
        || previous.tuning() != project.tuning()
        || previous.loop_region() != project.loop_region()
        || previous.tempo_map() != project.tempo_map()
        || previous.meter_map() != project.meter_map()
        || previous.tracks().len() != project.tracks().len()
        || previous.return_tracks().len() != project.return_tracks().len()
        || previous.audio_feeds() != project.audio_feeds()
        || previous.midi_routes() != project.midi_routes()
        || previous.sidechains() != project.sidechains()
        || previous
            .audio_modulation_inputs()
            .ne(project.audio_modulation_inputs())
        || previous.session() != project.session()
        || previous.native_sources() != project.native_sources()
        || previous.offline_assets().ne(project.offline_assets())
        || previous.arrangement_sections() != project.arrangement_sections()
        || previous.main_automation_mode().reads_automation()
            != project.main_automation_mode().reads_automation()
    {
        return None;
    }
    let arrangement = previous_revision.arrangement();
    if arrangement.sample_rate() != project.sample_rate()
        || arrangement.tracks().len() != project.tracks().len()
        || arrangement.return_buses.len() != project.return_tracks().len()
    {
        return None;
    }
    if previous.assets().ne(project.assets()) {
        return None;
    }
    // Check return-to-return feed topology (identical source/destination order; gains may differ).
    if previous.authored_routing().len() != project.authored_routing().len()
        || previous
            .authored_routing()
            .iter()
            .zip(project.authored_routing())
            .any(|(a, b)| a.source() != b.source() || a.destination() != b.destination())
    {
        return None;
    }
    let feeds_gain_changed = previous
        .authored_routing()
        .iter()
        .zip(project.authored_routing())
        .any(|(a, b)| a.gain() != b.gain());

    let mut mixer_changed = previous.master_gain() != project.master_gain()
        || previous.main_mono() != project.main_mono()
        || feeds_gain_changed;
    let mut midi_changed_tracks = Vec::new();
    let mut fades = Vec::new();
    let mut effect_target: Option<EffectChainTarget> = None;

    for (index, ((old_track, new_track), compiled_track)) in previous
        .tracks()
        .iter()
        .zip(project.tracks())
        .zip(arrangement.tracks())
        .enumerate()
    {
        if old_track.id() != new_track.id()
            || compiled_track.canonical_track_id() != Some(new_track.id())
            || old_track.kind() != new_track.kind()
            || old_track.parent_group() != new_track.parent_group()
            || old_track.output_destination() != new_track.output_destination()
            || old_track.input_monitoring() != new_track.input_monitoring()
            || old_track.frozen() != new_track.frozen()
            || old_track.send_lanes() != new_track.send_lanes()
            || old_track.source_id() != new_track.source_id()
            || old_track.retained_source_path() != new_track.retained_source_path()
            || old_track.instrument_position() != new_track.instrument_position()
            || old_track.group_output_mutes() != new_track.group_output_mutes()
            || old_track.mute_marks().ne(new_track.mute_marks())
            || old_track.midi_processors() != new_track.midi_processors()
            || old_track.instrument() != new_track.instrument()
            || old_track.automation_mode().reads_automation()
                != new_track.automation_mode().reads_automation()
        {
            return None;
        }
        if old_track.clips() != new_track.clips() {
            // Frozen, offline and multi-part tracks need not have one prepared
            // read per authored clip. Never infer their mapping from position.
            if new_track.is_frozen()
                || old_track.clips().len() != new_track.clips().len()
                || compiled_track.clips.len() != new_track.clips().len()
                || old_track.clips().iter().any(|clip| {
                    previous.asset_offline(clip.asset()) || clip.has_retained_audio_roots()
                })
            {
                return None;
            }
            for (slot, (old, new)) in old_track.clips().iter().zip(new_track.clips()).enumerate() {
                if old == new {
                    continue;
                }
                let compiled = &compiled_track.clips[slot];
                if compiled.audio.is_none()
                    || compiled.start != new.start()
                    || compiled.end.checked_sub(compiled.start) != Some(new.duration())
                {
                    return None;
                }
                fades.push((
                    index,
                    slot,
                    frame_fade_update(old, new, project.tempo_map())?,
                ));
            }
        }
        // Check send target topology (gains may change, send edge list must match).
        if old_track.sends().len() != new_track.sends().len()
            || old_track
                .sends()
                .iter()
                .zip(new_track.sends())
                .any(|(a, b)| a.return_track() != b.return_track())
        {
            return None;
        }
        if old_track.gain() != new_track.gain()
            || old_track.balance() != new_track.balance()
            || old_track.muted() != new_track.muted()
            || old_track.soloed() != new_track.soloed()
            || old_track.solo_locked() != new_track.solo_locked()
            || old_track.gain_lane() != new_track.gain_lane()
            || old_track.balance_lane() != new_track.balance_lane()
            || old_track.mute_lane() != new_track.mute_lane()
            || old_track
                .sends()
                .iter()
                .zip(new_track.sends())
                .any(|(a, b)| a.gain() != b.gain())
        {
            mixer_changed = true;
        }
        if old_track.midi_clips() != new_track.midi_clips() {
            midi_changed_tracks.push(index);
        }
        let processing_bypass_changed =
            old_track.processing_bypassed() != new_track.processing_bypassed();
        if processing_bypass_changed {
            let has_source_post_effects = project.native_sources().iter().any(|source| {
                source.receiver() == Some(new_track.id())
                    && !source.post_instrument_effects().is_empty()
            });
            if new_track.is_frozen()
                || !new_track.midi_processors().is_empty()
                || has_source_post_effects
                || !chain_supports_incremental_bypass_toggle(new_track.devices())
            {
                return None;
            }
        }
        if (old_track.devices() != new_track.devices() || processing_bypass_changed)
            && (new_track.is_frozen()
                || (old_track.devices() != new_track.devices()
                    && !native_effect_states_or_automation_changed(
                        old_track.devices(),
                        new_track.devices(),
                    ))
                || effect_target
                    .replace(EffectChainTarget::Track(index))
                    .is_some())
        {
            return None;
        }
    }

    for (index, ((old_bus, new_bus), compiled_bus)) in previous
        .return_tracks()
        .iter()
        .zip(project.return_tracks())
        .zip(&arrangement.return_buses)
        .enumerate()
    {
        if old_bus.id() != new_bus.id()
            || compiled_bus.id != new_bus.id()
            || old_bus.automation_mode().reads_automation()
                != new_bus.automation_mode().reads_automation()
        {
            return None;
        }
        if old_bus.gain() != new_bus.gain()
            || old_bus.muted() != new_bus.muted()
            || old_bus.pre_fader() != new_bus.pre_fader()
        {
            mixer_changed = true;
        }
        if old_bus.devices() != new_bus.devices()
            && (!native_effect_states_or_automation_changed(old_bus.devices(), new_bus.devices())
                || effect_target
                    .replace(EffectChainTarget::Return(index))
                    .is_some())
        {
            return None;
        }
    }

    let main_processing_bypass_changed =
        previous.main_processing_bypassed() != project.main_processing_bypassed();
    if main_processing_bypass_changed
        && !chain_supports_incremental_bypass_toggle(project.main_devices())
    {
        return None;
    }
    if (previous.main_devices() != project.main_devices() || main_processing_bypass_changed)
        && ((previous.main_devices() != project.main_devices()
            && !native_effect_states_or_automation_changed(
                previous.main_devices(),
                project.main_devices(),
            ))
            || effect_target.replace(EffectChainTarget::Main).is_some())
    {
        return None;
    }

    if !fades.is_empty() {
        return (!mixer_changed && midi_changed_tracks.is_empty() && effect_target.is_none())
            .then_some(IncrementalDelta::ClipFades(fades));
    }
    match (
        mixer_changed,
        !midi_changed_tracks.is_empty(),
        effect_target,
    ) {
        (_, false, None) => Some(IncrementalDelta::MixerOnly),
        (mixer_changed, true, None) => Some(IncrementalDelta::ArrangementMidi {
            changed_tracks: midi_changed_tracks,
            mixer_changed,
        }),
        (false, false, Some(target)) => Some(IncrementalDelta::SingleEffectChain(target)),
        _ => None,
    }
}

// Replay the canonical authoring law and compare the entire clip. An old
// non-neutral legacy envelope may already be baked into the source. Musical
// envelopes can require new PCM, peak summaries or repeat schedules.
fn frame_fade_update(
    old: &hex_project::Clip,
    new: &hex_project::Clip,
    tempo: &hex_project::TempoMap,
) -> Option<hex_project::ClipFade> {
    if old.audio_edit().is_some_and(|edit| {
        !matches!(edit.domain.clock, hex_project::AudioDomainClock::Frames(_))
            || (edit.domain.fade_clock != hex_project::AudioClipFadeClock::Outer
                && !edit.domain.fade.is_neutral())
    }) || old
        .with_authored_outer_fade(tempo, new.retained_fade())
        .ok()?
        != *new
    {
        return None;
    }
    match new.projected_outer_fade(tempo).ok()? {
        Some(projected) => projected.frame_playback_envelope().ok(),
        None => Some(new.fade()),
    }
}

/// True when a chain contains only asset-free native devices so toggling
/// track/Main processing bypass can recompile that single chain incrementally
/// using `EMPTY_DEVICE_RESOURCES`.
fn chain_supports_incremental_bypass_toggle(devices: &[Device]) -> bool {
    devices.iter().all(|device| {
        !matches!(
            device.state().type_id(),
            VST3_DEVICE_TYPE_ID | CLAP_DEVICE_TYPE_ID
        ) && device.state().asset_references().is_empty()
    })
}

/// True when two effect chains have identical topology, IDs, parents, types,
/// bypass flags, modulation, and unchanged foreign (VST3/CLAP) or asset-bearing
/// devices, differing only in built-in native effect state bytes or authored
/// automation lanes.
fn native_effect_states_or_automation_changed(old: &[Device], new: &[Device]) -> bool {
    if old.len() != new.len() {
        return false;
    }
    let is_foreign = |d: &Device| {
        matches!(
            d.state().type_id(),
            VST3_DEVICE_TYPE_ID | CLAP_DEVICE_TYPE_ID
        )
    };
    let has_foreign = old.iter().any(is_foreign) || new.iter().any(is_foreign);
    old.iter().zip(new).all(|(a, b)| {
        if a == b {
            return true;
        }
        if is_foreign(a) || is_foreign(b) {
            return false;
        }
        // Any container/rack with children in a chain containing a foreign
        // device must keep identical bypass and automation lanes so inherited
        // effective bypass power and bypass overrides on foreign children stay
        // unchanged; pure state/comparison edits (e.g. A/B switches) preserve it.
        if has_foreign
            && (a.bypassed() != b.bypassed() || a.playback_automation() != b.playback_automation())
            && old.iter().any(|child| child.parent() == Some(a.id()))
        {
            return false;
        }
        a.id() == b.id()
            && a.parent() == b.parent()
            && a.bypassed() == b.bypassed()
            && a.state().type_id() == b.state().type_id()
            && a.state().asset_references().is_empty()
            && b.state().asset_references().is_empty()
            && a.modulation() == b.modulation()
    })
}

/// True when `Track::source_mix` must remain identity so the fader/post-fader
/// mix is applied once at the track output rather than baked into source rendering.
/// Mirrors `Track::with_audio_instrument_and_effects`, `with_instrument_config`,
/// `with_mutable_instrument`, `with_sends`, `with_gain_envelope`,
/// `with_mixer_envelopes`, `with_midi_source_index`, and `compile::compile`'s
/// upstream-routing override.
fn track_uses_identity_source_mix(compiled: &crate::Track, upstream_routing: bool) -> bool {
    upstream_routing
        || compiled.requires_ordered_processing()
        || !compiled.sends.is_empty()
        || compiled.has_gain_automation()
        || compiled.instrument_output_gain != 1.0
        || compiled.instrument_input_gain != 1.0
}

fn prepare_mixer_only(
    previous_project: &Project,
    project: &Project,
    previous_revision: &PreparedRevision,
) -> Result<PreparedRevision, Invalid> {
    if previous_project
        .tracks()
        .iter()
        .zip(project.tracks())
        .any(|(old_track, track)| old_track.gain_lane() != track.gain_lane())
    {
        crate::gain_envelope::validate_project(project)?;
    }

    let mut arrangement = previous_revision.arrangement().as_ref().clone();
    arrangement.master_gain =
        PreparedMasterGain::with_mono(project.master_gain(), project.main_mono())?;

    let solo = TrackSoloSelection::prepare(project);
    let upstream_routing = arrangement
        .signal_graph
        .as_ref()
        .is_some_and(|graph| graph.needs_upstream_frame_routing());

    for (track_index, (old_track, track)) in previous_project
        .tracks()
        .iter()
        .zip(project.tracks())
        .enumerate()
    {
        let compiled = &mut arrangement.tracks[track_index];
        let gates = solo.gates(project, track_index, track)?;
        let muted = gates.muted();
        let solo_muted_key_source = gates.key_only;
        let local_content_enabled = gates.local_content_enabled;

        let mix_effects = compiled.mix.effects;
        let mix =
            PreparedTrackMix::with_effects(track.gain(), track.balance(), muted, mix_effects)?;
        let prev_muted = previous_revision.arrangement().tracks()[track_index]
            .mix
            .muted();
        compiled.mix = mix;
        compiled.static_gain = track.gain();
        compiled.static_balance = track.balance();
        compiled.source_input_enabled = local_content_enabled && !track.retained_source_path();
        compiled.audio_content_enabled = local_content_enabled;
        compiled.solo_muted_key_source = solo_muted_key_source;

        let reads_auto = track.automation_mode().reads_automation();
        let gain_lane_changed = track.gain_lane() != old_track.gain_lane();
        if !reads_auto {
            compiled.gain_envelope = None;
            compiled.balance_envelope = None;
            compiled.mute_envelope = None;
        } else {
            if gain_lane_changed
                || (compiled.gain_envelope.is_some()
                    && (track.gain() != old_track.gain()
                        || track.balance() != old_track.balance()
                        || compiled.mix.muted() != prev_muted))
            {
                let envelope_mix = PreparedTrackMix::with_effects(
                    1.0,
                    track.balance(),
                    compiled.mix.muted(),
                    compiled.mix.effects,
                )?;
                compiled.gain_envelope = crate::gain_envelope::PreparedGainEnvelope::prepare(
                    track.gain_lane(),
                    project.tempo_map(),
                    envelope_mix,
                    track.gain(),
                )?;
            }
            if track.balance_lane() != old_track.balance_lane() {
                compiled.balance_envelope = crate::mixer_envelope::PreparedMixerLane::prepare(
                    track.balance_lane(),
                    project.tempo_map(),
                )?;
            }
            if track.mute_lane() != old_track.mute_lane() {
                compiled.mute_envelope = crate::mixer_envelope::PreparedMixerLane::prepare(
                    track.mute_lane(),
                    project.tempo_map(),
                )?;
            }
        }
        compiled.source_mix = if track_uses_identity_source_mix(compiled, upstream_routing) {
            PreparedTrackMix::identity()
        } else {
            mix
        };

        for (compiled_send, authored_send) in compiled.sends.iter_mut().zip(track.sends()) {
            compiled_send.gain = authored_send.gain();
        }
    }

    for (bus, authored) in arrangement
        .return_buses
        .iter_mut()
        .zip(project.return_tracks())
    {
        if !authored.gain().is_finite() || authored.gain() < 0.0 {
            return Err(Invalid("return gain must be finite and nonnegative"));
        }
        bus.gain = authored.gain();
        bus.muted = authored.muted();
        bus.pre_fader = authored.pre_fader();
    }

    let feeds_changed = previous_project
        .authored_routing()
        .iter()
        .zip(project.authored_routing())
        .any(|(a, b)| a.gain() != b.gain());
    if feeds_changed {
        crate::return_feed_plan::ReturnFeedPlan::validate_admission(project)?;
        arrangement.return_feed_plan = crate::return_feed_plan::ReturnFeedPlan::prepare(project)?;
    }

    let feeds = project
        .authored_routing()
        .iter()
        .map(|feed| {
            let source = project
                .return_tracks()
                .iter()
                .position(|bus| bus.id() == feed.source())
                .ok_or(Invalid("compensation feed source is missing"))?;
            let target = project
                .return_tracks()
                .iter()
                .position(|bus| bus.id() == feed.destination())
                .ok_or(Invalid("compensation feed target is missing"))?;
            Ok((source, target, feed.gain()))
        })
        .collect::<Result<Vec<_>, Invalid>>()?;

    if let Some(prev_graph) = arrangement.signal_graph.as_ref() {
        match prev_graph.with_updated_send_and_feed_gains(&arrangement, &feeds)? {
            UpdatedSignalGraph::Unchanged => {}
            UpdatedSignalGraph::Updated(updated) => {
                arrangement.signal_graph = Some(updated);
            }
            UpdatedSignalGraph::TopologyChanged => {
                arrangement.signal_graph =
                    crate::signal_graph::SignalGraph::prepare(&arrangement, &feeds, project)?;
            }
        }
    }

    finish_arrangement_update(project, previous_revision, arrangement)
}

fn finish_arrangement_update(
    project: &Project,
    previous_revision: &PreparedRevision,
    arrangement: PlaybackProject,
) -> Result<PreparedRevision, Invalid> {
    let wave_precompute = wave_precompute::WaveParallelPrecompute::compute(&arrangement, None);
    Ok(PreparedRevision {
        source_routing: previous_revision.source_routing.clone(),
        resource_scope: previous_revision.resource_scope,
        device_resource_scope: previous_revision.device_resource_scope,
        tuning_family: TuningContinuationFamily::fresh()?,
        authored_clock_epoch: NonZeroU64::MIN,
        arrangement: crate::owned_shared::OwnedShared::new_owned(arrangement),
        session: previous_revision.session.clone_on_control(),
        midi_preview: previous_revision.midi_preview.clone_on_control(),
        mutable_track_revisions: previous_revision.mutable_track_revisions.clone(),
        authored_midi_sources: previous_revision.authored_midi_sources.clone(),
        gain_recording_track: None,
        native_parameter_input: None,
        scalar_automation: None,
        foreign_automation: Default::default(),
        wave_precompute,
        scene_recalls: crate::scene_recall::prepare(project)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SessionPlayback, SessionPlaybackCommand};
    use hex_lattice_contract::NativeDeviceMetadata;
    use hex_project::{BeatTime, Command, Created, Editor, TrackDeviceSlot};

    fn render_revision(revision: Arc<PreparedRevision>, frames: usize) -> Vec<[f32; 2]> {
        let mut playback = SessionPlayback::new(revision).unwrap();
        playback.apply(SessionPlaybackCommand::Play).unwrap();
        let mut out = vec![[0.0; 2]; frames];
        playback.render(&mut out).unwrap();
        out
    }

    #[test]
    fn linked_grooves_render_both_kinds_of_clip_exactly_as_committed() {
        use hex_project::{
            AudioEventEdit, ClipCommand, Groove, GrooveEdit, MidiCommand, MidiNoteInsert,
            TrackCommand,
        };
        let mut editor = Editor::new(Project::new(48000).unwrap(), 16).unwrap();
        let Created::Imported {
            clip: audio, asset, ..
        } = editor
            .execute(
                ClipCommand::ImportAudioTrack {
                    name: "events".into(),
                    path: "events.wav".into(),
                    sample_rate: 48000,
                    frames: 12000,
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("import")
        };
        for (start, end) in [(0, 6000), (9000, 12000)] {
            editor
                .execute(
                    ClipCommand::EditAudioEvents {
                        clip: audio,
                        operation: AudioEventEdit::Delete { start, end },
                    }
                    .into(),
                )
                .unwrap();
        }
        let Created::Track(track) = editor
            .execute(
                TrackCommand::InsertTrackWithDevice {
                    name: "tone".into(),
                    before_track: None,
                    slot: TrackDeviceSlot::Instrument,
                    state: hex_project::test_instrument_state().unwrap(),
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("track")
        };
        let tick = |n| BeatTime::from_raw(BeatTime::ONE.raw() / 32 * n);
        let Created::Clip(midi) = editor
            .execute(
                MidiCommand::PlaceMidiClipWithNotes {
                    track,
                    start: BeatTime::ZERO,
                    length: BeatTime::ONE,
                    notes: vec![MidiNoteInsert {
                        active: true,
                        start: BeatTime::ZERO,
                        duration: tick(2),
                        pitch: 60,
                        channel: 0,
                        velocity: 100,
                    }],
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("midi")
        };
        let groove = Groove {
            name: "late".into(),
            cycle: BeatTime::ONE,
            hits: vec![(tick(1), 100), (tick(9), 50)].into(),
            settings: Default::default(),
        };
        let edit = |op| TrackCommand::EditGroove(op).into();
        editor
            .execute(edit(GrooveEdit::Add(groove.clone())))
            .unwrap();
        let media = std::collections::BTreeMap::from([(
            asset,
            crate::Audio::new(48000, vec![[0.5, -0.25]; 12000]).unwrap(),
        )]);
        let table = Arc::new(crate::SineTable::new());
        let prepare =
            |p: &Project| PreparedRevision::prepare(p, &media, table.clone(), None).unwrap();
        let play = |p: &Project| render_revision(Arc::new(prepare(p)), 12000);
        let authored = editor.project().clone();
        let initial = prepare(&authored);
        let plain = play(&authored);
        editor
            .execute(edit(GrooveEdit::Assign {
                groove: Some(groove.clone()),
                clips: vec![midi, audio],
            }))
            .unwrap();
        let linked = editor.project().clone();
        let heard = play(&linked);
        assert!(plain[..750].iter().any(|f| *f != [0.; 2]));
        assert!(heard[..750].iter().all(|f| *f == [0.; 2]));
        assert_ne!(heard[6800..8700], plain[6800..8700]);
        if let Some(updated) =
            PreparedRevision::try_prepare_resident_incremental(&authored, &linked, &initial)
                .unwrap()
        {
            assert_eq!(render_revision(Arc::new(updated), 12000), heard);
        }
        editor
            .execute(edit(GrooveEdit::Commit(vec![audio, midi])))
            .unwrap();
        assert_eq!(play(editor.project()), heard);
        assert!(editor.undo());
        editor
            .execute(edit(GrooveEdit::Update {
                original: groove.clone(),
                name: "straight".into(),
                settings: hex_project::GrooveSettings {
                    timing: 0,
                    accent: 0,
                    ..Default::default()
                },
            }))
            .unwrap();
        assert_eq!(play(editor.project()), plain);
    }

    #[test]
    fn live_delay_insert_fits_twelve_tracks_with_all_timing_controls_armed() {
        use hex_devices::delay::{DEFINITION, LEFT_DIVISION, LFO_DELAY};
        use hex_project::TrackCommand::{AddTrack, SetTempoPoint};
        let tempo = |beat, micro_bpm| {
            Command::from(SetTempoPoint {
                beat,
                tempo: hex_project::Tempo::new(micro_bpm).unwrap(),
            })
        };
        let mut editor = Editor::new(Project::new(44_100).unwrap(), 32).unwrap();
        editor.execute(tempo(BeatTime::ZERO, 142_000_000)).unwrap();
        let mut tracks = Vec::new();
        for index in 0..12 {
            let Created::Track(track) = editor
                .execute(
                    AddTrack {
                        name: format!("delay {index}"),
                    }
                    .into(),
                )
                .unwrap()
            else {
                panic!("track")
            };
            tracks.push(track);
        }
        let insert = |track| {
            Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: DEFINITION.default_state().unwrap(),
            })
        };
        let prepare = |project: &Project| {
            PreparedRevision::prepare_with_armed_automation_tracks(
                project,
                &Default::default(),
                Arc::new(crate::SineTable::new()),
                None,
                &Default::default(),
                &tracks,
            )
            .unwrap()
        };
        for &track in &tracks[..11] {
            editor.execute(insert(track)).unwrap();
        }
        // A later slow passage needs the full sync range even when the
        // transport starts at 142 BPM.
        editor.execute(tempo(BeatTime::ONE, 40_000_000)).unwrap();
        let slow = prepare(editor.project());
        let bytes = |revision: &PreparedRevision| {
            revision.arrangement().tracks()[0].device_chain[0]
                .definition
                .as_ref()
                .unwrap()
                .declared_pair_bytes()
                .unwrap()
        };
        assert!(editor.undo());
        let Created::Device(device) = editor.execute(insert(tracks[11])).unwrap() else {
            panic!("delay")
        };
        let previous = editor.project().clone();
        let prepared = prepare(&previous);
        assert!(bytes(&prepared) < bytes(&slow));
        let state = DEFINITION
            .patch_parameter(
                previous.device(device).unwrap().state(),
                LEFT_DIVISION,
                hex_lattice_contract::ParameterValue::Choice(7),
            )
            .unwrap();
        editor
            .execute(hex_project::DeviceCommand::ReplaceDeviceState { device, state }.into())
            .unwrap();
        let live = PreparedRevision::try_prepare_resident_incremental(
            &previous,
            editor.project(),
            &prepared,
        )
        .unwrap()
        .expect("single-chain timing edit");
        for revision in [&live, &prepared] {
            for track in revision.arrangement().tracks() {
                let factory = track.device_chain[0].definition.as_ref().unwrap();
                assert!(factory.supports_parameter_automation(LEFT_DIVISION));
                assert!(factory.supports_parameter_automation(LFO_DELAY));
                assert_eq!(factory.declared_pair_bytes(), Some(bytes(&prepared)));
            }
        }
        SessionPlayback::new(Arc::new(live)).unwrap();
    }

    #[test]
    fn resident_fade_only_reuses_preparation_and_matches_full_render() {
        use hex_project::{ClipCommand, ClipFade};
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
        let Created::Imported { clip, asset, .. } = editor
            .execute(
                ClipCommand::ImportAudioTrack {
                    name: "fade".into(),
                    path: "fade.wav".into(),
                    sample_rate: 48_000,
                    frames: 2048,
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("import")
        };
        let media = std::collections::BTreeMap::from([(
            asset,
            crate::Audio::new(48_000, vec![[0.5, -0.25]; 2048]).unwrap(),
        )]);
        let table = Arc::new(crate::SineTable::new());
        let prepare = |project: &Project| {
            PreparedRevision::prepare(project, &media, Arc::clone(&table), None).unwrap()
        };
        for length in [1024, 256, 0] {
            let previous = editor.project().clone();
            let prepared = prepare(&previous);
            let fade = ClipFade::new(2048, 0, length, length).unwrap();
            editor
                .execute(ClipCommand::SetClipFadeEnvelope { clip, fade }.into())
                .unwrap();
            let project = editor.project();
            let updated =
                PreparedRevision::try_prepare_resident_incremental(&previous, project, &prepared)
                    .unwrap()
                    .expect("a fade-only change must reuse the prepared sources");
            assert_eq!(
                render_revision(Arc::new(updated), 2048),
                render_revision(Arc::new(prepare(project)), 2048)
            );
        }
        let before = editor.project().clone();
        let prepared = prepare(&before);
        editor
            .execute(
                ClipCommand::SetAudioClipGain {
                    clip,
                    millidb: -3000,
                }
                .into(),
            )
            .unwrap();
        editor
            .execute(
                ClipCommand::SetClipFadeEnvelope {
                    clip,
                    fade: ClipFade::new(2048, 0, 32, 0).unwrap(),
                }
                .into(),
            )
            .unwrap();
        assert!(
            PreparedRevision::try_prepare_resident_incremental(
                &before,
                editor.project(),
                &prepared
            )
            .unwrap()
            .is_none(),
            "a simultaneous source gain edit must not be dropped"
        );
    }

    #[test]
    fn incremental_mixer_midi_and_effect_deltas_match_full_compile_and_reuse_graph() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(track_a) = editor
            .execute(Command::from(
                hex_project::TrackCommand::InsertTrackWithDevice {
                    name: "lead".into(),
                    before_track: None,
                    slot: TrackDeviceSlot::Instrument,
                    state: hex_project::test_instrument_state().unwrap(),
                },
            ))
            .unwrap()
        else {
            panic!("track a");
        };
        let Created::Track(track_b) = editor
            .execute(Command::from(
                hex_project::TrackCommand::InsertTrackWithDevice {
                    name: "bass".into(),
                    before_track: None,
                    slot: TrackDeviceSlot::Instrument,
                    state: hex_project::test_instrument_state().unwrap(),
                },
            ))
            .unwrap()
        else {
            panic!("track b");
        };
        let Created::Device(utility_id) = editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track: track_a,
                before: None,
                state: hex_devices::utility::UTILITY_DEFINITION
                    .default_state()
                    .unwrap(),
            }))
            .unwrap()
        else {
            panic!("utility");
        };
        let Created::ReturnTrack(ret) = editor
            .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
                name: "bus".into(),
            }))
            .unwrap()
        else {
            panic!("return");
        };
        editor
            .execute(Command::from(hex_project::TrackCommand::SetReturnSend {
                track: track_a,
                return_track: ret,
                gain: 0.25,
            }))
            .unwrap();
        editor
            .execute(Command::from(hex_project::TrackCommand::SetReturnSend {
                track: track_b,
                return_track: ret,
                gain: 0.35,
            }))
            .unwrap();
        let Created::Clip(clip_a) = editor
            .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track: track_a,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(4).unwrap(),
            }))
            .unwrap()
        else {
            panic!("clip a");
        };
        let Created::Note(note_a) = editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                clip: clip_a,
                start: BeatTime::ZERO,
                duration: BeatTime::ONE,
                pitch: 60,
                channel: 0,
                velocity: 100,
            }))
            .unwrap()
        else {
            panic!("note a");
        };
        let Created::Clip(clip_b) = editor
            .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track: track_b,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(4).unwrap(),
            }))
            .unwrap()
        else {
            panic!("clip b");
        };
        editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                clip: clip_b,
                start: BeatTime::ZERO,
                duration: BeatTime::ONE,
                pitch: 48,
                channel: 0,
                velocity: 90,
            }))
            .unwrap();

        let table = Arc::new(SineTable::new());
        let empty = BTreeMap::new();
        let mut prev_project = editor.project_arc();
        let mut prev_rev = Arc::new(
            PreparedRevision::prepare(&prev_project, &empty, Arc::clone(&table), None).unwrap(),
        );

        // 1. Mute, Solo, Track Gain, Balance, Master Gain, Return Gain, Return Send Gain.
        let mixer_commands = [
            Command::from(hex_project::TrackCommand::Gain {
                track: track_a,
                gain: 0.4,
            }),
            Command::from(hex_project::TrackCommand::Balance {
                track: track_a,
                balance: -0.35,
            }),
            Command::from(hex_project::TrackCommand::Mute {
                track: track_b,
                muted: true,
            }),
            Command::from(hex_project::TrackCommand::ToggleSolo {
                track: track_a,
                exclusive: true,
            }),
            Command::from(hex_project::TrackCommand::ToggleSolo {
                track: track_a,
                exclusive: true,
            }),
            Command::from(hex_project::TrackCommand::MasterGain { gain: 0.8 }),
            Command::from(hex_project::TrackCommand::ReturnGain {
                return_track: ret,
                gain: 0.6,
            }),
            Command::from(hex_project::TrackCommand::SetReturnPreFader {
                return_track: ret,
                pre_fader: true,
            }),
            Command::from(hex_project::TrackCommand::SetReturnSend {
                track: track_a,
                return_track: ret,
                gain: 0.5,
            }),
            Command::from(hex_project::TrackCommand::Gain {
                track: track_b,
                gain: 0.4,
            }),
            Command::from(hex_project::TrackCommand::SetReturnSend {
                track: track_b,
                return_track: ret,
                gain: 0.7,
            }),
            Command::from(hex_project::TrackCommand::Gain {
                track: track_b,
                gain: 1.5,
            }),
        ];
        for (step, cmd) in mixer_commands.into_iter().enumerate() {
            let is_send = matches!(
                (cmd).as_track(),
                Some(hex_project::TrackCommand::SetReturnSend { .. })
            );
            editor.execute(cmd).unwrap();
            let next_project = editor.project_arc();
            let inc = Arc::new(
                PreparedRevision::try_prepare_incremental(&prev_project, &next_project, &prev_rev)
                    .unwrap()
                    .unwrap_or_else(|| panic!("mixer step {step} should hit incremental path")),
            );
            let full = Arc::new(
                PreparedRevision::prepare(
                    &next_project,
                    &empty,
                    Arc::clone(&table),
                    Some(prev_rev.session()),
                )
                .unwrap(),
            );
            for (inc_track, full_track) in inc
                .arrangement()
                .tracks()
                .iter()
                .zip(full.arrangement().tracks())
            {
                assert_eq!(inc_track.mix(), full_track.mix());
                assert_eq!(inc_track.source_mix(), full_track.source_mix());
            }
            assert!(Arc::ptr_eq(inc.session(), prev_rev.session()));
            assert!(Arc::ptr_eq(inc.midi_preview(), prev_rev.midi_preview()));
            if !is_send {
                assert!(Arc::ptr_eq(
                    inc.arrangement().signal_graph.as_ref().unwrap(),
                    prev_rev.arrangement().signal_graph.as_ref().unwrap(),
                ));
            }
            assert_eq!(
                inc.arrangement().signal_graph,
                full.arrangement().signal_graph
            );
            assert_eq!(
                render_revision(Arc::clone(&inc), 512),
                render_revision(full, 512)
            );
            prev_project = next_project;
            prev_rev = inc;
        }

        // 2. Single-clip MIDI note move/update reuses SignalGraph + session and matches full render.
        editor
            .execute(Command::from(hex_project::MidiCommand::UpdateMidiNote {
                note: note_a,
                start: BeatTime::ZERO,
                duration: BeatTime::ONE,
                pitch: 67,
                channel: 0,
                velocity: 110,
            }))
            .unwrap();
        let next_project = editor.project_arc();
        let inc_midi = Arc::new(
            PreparedRevision::try_prepare_incremental(&prev_project, &next_project, &prev_rev)
                .unwrap()
                .expect("MIDI note edit should hit incremental path"),
        );
        let full_midi = Arc::new(
            PreparedRevision::prepare(
                &next_project,
                &empty,
                Arc::clone(&table),
                Some(prev_rev.session()),
            )
            .unwrap(),
        );
        assert!(Arc::ptr_eq(inc_midi.session(), prev_rev.session()));
        assert!(Arc::ptr_eq(
            inc_midi.arrangement().signal_graph.as_ref().unwrap(),
            prev_rev.arrangement().signal_graph.as_ref().unwrap(),
        ));
        assert_eq!(inc_midi.midi_preview(), full_midi.midi_preview());
        assert_eq!(
            render_revision(Arc::clone(&inc_midi), 512),
            render_revision(full_midi, 512)
        );
        prev_project = next_project;
        prev_rev = inc_midi;

        // 3. Single-chain built-in effect parameter change reuses SignalGraph + session.
        let current_state = prev_project.device(utility_id).unwrap().state().clone();
        let patched_state = hex_devices::utility::UTILITY_DEFINITION
            .patch_parameter(
                &current_state,
                hex_devices::utility::parameter::GAIN,
                hex_lattice_contract::ParameterValue::Float(0.5),
            )
            .unwrap();
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceState {
                    device: utility_id,
                    state: patched_state,
                },
            ))
            .unwrap();
        let next_project = editor.project_arc();
        let live = PreparedRevision::try_prepare_resident_incremental(
            &prev_project,
            &next_project,
            &prev_rev,
        )
        .unwrap()
        .unwrap();
        let gain = crate::native_parameter_input_target(
            &next_project,
            utility_id,
            hex_lattice_contract::DeviceAutomationTarget::Parameter(
                hex_devices::utility::parameter::GAIN,
            ),
        )
        .unwrap();
        assert!(live.supports_native_parameter_input(gain));
        let inc_fx = Arc::new(
            PreparedRevision::try_prepare_incremental(&prev_project, &next_project, &prev_rev)
                .unwrap()
                .expect("native effect parameter edit should hit incremental path"),
        );
        let full_fx = Arc::new(
            PreparedRevision::prepare(
                &next_project,
                &empty,
                Arc::clone(&table),
                Some(prev_rev.session()),
            )
            .unwrap(),
        );
        assert!(Arc::ptr_eq(inc_fx.session(), prev_rev.session()));
        assert!(Arc::ptr_eq(
            inc_fx.arrangement().signal_graph.as_ref().unwrap(),
            prev_rev.arrangement().signal_graph.as_ref().unwrap(),
        ));
        assert_eq!(
            render_revision(Arc::clone(&inc_fx), 512),
            render_revision(full_fx, 512)
        );
    }

    #[test]
    fn incremental_track_gain_balance_and_mute_automation_match_full_compile_and_reuse_graph() {
        use hex_project::{
            AutomationInterpolation, GainInterpolation, GainPoint, MixerAutomationPoint,
            MixerLaneTarget,
        };

        let sr = 48_000;
        let mut editor = Editor::new(Project::new(sr).unwrap(), 32).unwrap();
        let Created::Imported {
            track: track_a,
            asset,
            ..
        } = editor
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: "tone".into(),
                path: "tone.wav".into(),
                sample_rate: sr,
                frames: 48_000,
            }))
            .unwrap()
        else {
            panic!("imported track");
        };
        editor
            .execute(Command::from(hex_project::TrackCommand::Gain {
                track: track_a,
                gain: 0.75,
            }))
            .unwrap();
        let Created::Track(track_b) = editor
            .execute(Command::from(
                hex_project::TrackCommand::InsertTrackWithDevice {
                    name: "synth".into(),
                    before_track: None,
                    slot: TrackDeviceSlot::Instrument,
                    state: hex_project::test_instrument_state().unwrap(),
                },
            ))
            .unwrap()
        else {
            panic!("track b");
        };
        let Created::ReturnTrack(ret) = editor
            .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
                name: "bus".into(),
            }))
            .unwrap()
        else {
            panic!("return");
        };
        editor
            .execute(Command::from(hex_project::TrackCommand::SetReturnSend {
                track: track_b,
                return_track: ret,
                gain: 0.3,
            }))
            .unwrap();

        let media = BTreeMap::from([(
            asset,
            crate::Audio::new(sr, vec![[0.4, 0.4]; 48_000]).unwrap(),
        )]);
        let table = Arc::new(SineTable::new());
        let mut prev_project = editor.project_arc();
        let mut prev_rev = Arc::new(
            PreparedRevision::prepare(&prev_project, &media, Arc::clone(&table), None).unwrap(),
        );
        // Before automation, plain audio track bakes mix into source_mix.
        assert_eq!(
            prev_rev.arrangement().tracks()[0].source_mix(),
            prev_rev.arrangement().tracks()[0].mix()
        );

        let steps = [
            // 1. Add track gain automation (source_mix must flip to identity).
            Command::from(hex_project::AutomationCommand::ReplaceTrackGainEnvelope {
                track: track_a,
                points: vec![
                    GainPoint {
                        beat: BeatTime::ZERO,
                        gain: 0.2,
                        incoming_gain: None,
                        outgoing: GainInterpolation::Linear,
                    },
                    GainPoint {
                        beat: BeatTime::from_quarters(1).unwrap(),
                        gain: 1.0,
                        incoming_gain: None,
                        outgoing: GainInterpolation::Step,
                    },
                ],
            }),
            // 2. Edit track gain automation curve.
            Command::from(hex_project::AutomationCommand::ReplaceTrackGainEnvelope {
                track: track_a,
                points: vec![
                    GainPoint {
                        beat: BeatTime::ZERO,
                        gain: 0.9,
                        incoming_gain: None,
                        outgoing: GainInterpolation::Linear,
                    },
                    GainPoint {
                        beat: BeatTime::from_quarters(1).unwrap(),
                        gain: 0.1,
                        incoming_gain: None,
                        outgoing: GainInterpolation::Step,
                    },
                ],
            }),
            // 3. Clear track gain automation (source_mix must return to mix).
            Command::from(hex_project::AutomationCommand::ClearTrackGainEnvelope {
                track: track_a,
            }),
            // 4. Add balance automation + edit static gain + add mute automation + clear both.
            Command::from(hex_project::AutomationCommand::SetTrackMixerAutomation {
                track: track_a,
                target: MixerLaneTarget::Balance,
                points: vec![
                    MixerAutomationPoint {
                        beat: BeatTime::ZERO,
                        value: -0.8,
                        outgoing: AutomationInterpolation::Linear,
                    },
                    MixerAutomationPoint {
                        beat: BeatTime::from_quarters(1).unwrap(),
                        value: 0.8,
                        outgoing: AutomationInterpolation::Step,
                    },
                ],
            }),
            Command::from(hex_project::TrackCommand::Gain {
                track: track_a,
                gain: 0.5,
            }),
            Command::from(hex_project::AutomationCommand::SetTrackMixerAutomation {
                track: track_a,
                target: MixerLaneTarget::Mute,
                points: vec![
                    MixerAutomationPoint {
                        beat: BeatTime::ZERO,
                        value: 0.0,
                        outgoing: AutomationInterpolation::Step,
                    },
                    MixerAutomationPoint {
                        beat: BeatTime::from_ratio(1, 20).unwrap(),
                        value: 1.0,
                        outgoing: AutomationInterpolation::Step,
                    },
                ],
            }),
            Command::from(hex_project::AutomationCommand::SetTrackMixerAutomation {
                track: track_a,
                target: MixerLaneTarget::Balance,
                points: Vec::new(),
            }),
            Command::from(hex_project::AutomationCommand::SetTrackMixerAutomation {
                track: track_a,
                target: MixerLaneTarget::Mute,
                points: Vec::new(),
            }),
        ];

        let mut prev_pcm = render_revision(Arc::clone(&prev_rev), 2_048);
        for (step, cmd) in steps.into_iter().enumerate() {
            editor.execute(cmd).unwrap();
            let next_project = editor.project_arc();
            let inc = Arc::new(
                PreparedRevision::try_prepare_incremental(&prev_project, &next_project, &prev_rev)
                    .unwrap()
                    .unwrap_or_else(|| {
                        panic!("track automation step {step} should hit incremental path")
                    }),
            );
            let full = Arc::new(
                PreparedRevision::prepare(
                    &next_project,
                    &media,
                    Arc::clone(&table),
                    Some(prev_rev.session()),
                )
                .unwrap(),
            );
            assert!(Arc::ptr_eq(inc.session(), prev_rev.session()));
            assert!(Arc::ptr_eq(inc.midi_preview(), prev_rev.midi_preview()));
            assert!(Arc::ptr_eq(
                inc.arrangement().signal_graph.as_ref().unwrap(),
                prev_rev.arrangement().signal_graph.as_ref().unwrap(),
            ));
            assert_eq!(
                inc.arrangement().tracks()[0].mix(),
                full.arrangement().tracks()[0].mix()
            );
            assert_eq!(
                inc.arrangement().tracks()[0].source_mix(),
                full.arrangement().tracks()[0].source_mix()
            );
            if step == 0 {
                let inspection = crate::MixInspection::new(&next_project);
                assert_eq!(inspection.at(track_a, 0).unwrap().automated_gain, Some(0.2));
                assert_eq!(inspection.at(track_b, 0).unwrap().automated_gain, None);
            }
            let inc_pcm = render_revision(Arc::clone(&inc), 2_048);
            let full_pcm = render_revision(full, 2_048);
            assert_eq!(inc_pcm, full_pcm, "step {step} PCM must match full compile");
            if step <= 2 {
                assert_ne!(
                    inc_pcm, prev_pcm,
                    "step {step} gain automation edit must change rendered audio"
                );
            }
            prev_pcm = inc_pcm;
            prev_project = next_project;
            prev_rev = inc;
        }
        assert_eq!(
            prev_rev.arrangement().tracks()[0].source_mix(),
            prev_rev.arrangement().tracks()[0].mix()
        );
    }

    #[test]
    fn incremental_single_chain_native_effect_automation_matches_full_compile_and_reuses_graph() {
        use hex_lattice_contract::DeviceAutomationTarget;
        use hex_project::{AutomationInterpolation, AutomationPoint, AutomationValue};

        let sr = 48_000;
        let mut editor = Editor::new(Project::new(sr).unwrap(), 32).unwrap();
        let Created::Imported {
            track: track_a,
            asset,
            ..
        } = editor
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: "tone".into(),
                path: "tone.wav".into(),
                sample_rate: sr,
                frames: 48_000,
            }))
            .unwrap()
        else {
            panic!("imported track");
        };
        let Created::Device(track_utility) = editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track: track_a,
                before: None,
                state: hex_devices::utility::UTILITY_DEFINITION
                    .default_state()
                    .unwrap(),
            }))
            .unwrap()
        else {
            panic!("track utility");
        };
        let filter_default_state = hex_devices::native_registry()
            .unwrap()
            .definition(hex_devices::filter::TYPE_ID)
            .unwrap()
            .default_state()
            .unwrap();
        let Created::Device(track_filter) = editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track: track_a,
                before: None,
                state: filter_default_state,
            }))
            .unwrap()
        else {
            panic!("track filter");
        };
        let Created::ReturnTrack(ret) = editor
            .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
                name: "bus".into(),
            }))
            .unwrap()
        else {
            panic!("return");
        };
        let Created::Device(ret_utility) = editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertReturnDevice {
                    return_track: ret,
                    before: None,
                    state: hex_devices::utility::UTILITY_DEFINITION
                        .default_state()
                        .unwrap(),
                },
            ))
            .unwrap()
        else {
            panic!("return utility");
        };
        let Created::Device(main_utility) = editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertMainDevice {
                    before: None,
                    state: hex_devices::utility::UTILITY_DEFINITION
                        .default_state()
                        .unwrap(),
                },
            ))
            .unwrap()
        else {
            panic!("main utility");
        };
        editor
            .execute(Command::from(hex_project::TrackCommand::SetReturnSend {
                track: track_a,
                return_track: ret,
                gain: 0.4,
            }))
            .unwrap();

        let media = BTreeMap::from([(
            asset,
            crate::Audio::new(sr, vec![[0.35, 0.35]; 48_000]).unwrap(),
        )]);
        let table = Arc::new(SineTable::new());
        let mut prev_project = editor.project_arc();
        let mut prev_rev = Arc::new(
            PreparedRevision::prepare(&prev_project, &media, Arc::clone(&table), None).unwrap(),
        );

        let ramp = |v0: f32, v1: f32| {
            vec![
                AutomationPoint {
                    beat: BeatTime::ZERO,
                    value: AutomationValue::new(v0).unwrap(),
                    outgoing: AutomationInterpolation::Linear,
                },
                AutomationPoint {
                    beat: BeatTime::from_quarters(1).unwrap(),
                    value: AutomationValue::new(v1).unwrap(),
                    outgoing: AutomationInterpolation::Step,
                },
            ]
        };

        let steps = [
            // Track HostOutputGain add -> edit -> clear.
            Command::from(
                hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                    device: track_utility,
                    target: DeviceAutomationTarget::HostOutputGain,
                    points: ramp(0.2, 0.9),
                },
            ),
            Command::from(
                hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                    device: track_utility,
                    target: DeviceAutomationTarget::HostOutputGain,
                    points: ramp(0.85, 0.15),
                },
            ),
            Command::from(
                hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                    device: track_utility,
                    target: DeviceAutomationTarget::HostOutputGain,
                    points: Vec::new(),
                },
            ),
            // Track native filter cutoff add -> edit -> clear.
            Command::from(
                hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                    device: track_filter,
                    target: DeviceAutomationTarget::Parameter(
                        hex_devices::filter::parameter::CUTOFF,
                    ),
                    points: ramp(0.2, 0.8),
                },
            ),
            Command::from(
                hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                    device: track_filter,
                    target: DeviceAutomationTarget::Parameter(
                        hex_devices::filter::parameter::CUTOFF,
                    ),
                    points: ramp(0.9, 0.1),
                },
            ),
            Command::from(
                hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                    device: track_filter,
                    target: DeviceAutomationTarget::Parameter(
                        hex_devices::filter::parameter::CUTOFF,
                    ),
                    points: Vec::new(),
                },
            ),
            // Return chain HostOutputGain add -> edit.
            Command::from(
                hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                    device: ret_utility,
                    target: DeviceAutomationTarget::HostOutputGain,
                    points: ramp(0.1, 1.0),
                },
            ),
            // Main chain HostOutputGain add -> clear.
            Command::from(
                hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                    device: main_utility,
                    target: DeviceAutomationTarget::HostOutputGain,
                    points: ramp(0.9, 0.25),
                },
            ),
            Command::from(
                hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                    device: main_utility,
                    target: DeviceAutomationTarget::HostOutputGain,
                    points: Vec::new(),
                },
            ),
            // Switch the filter from its default low-pass to a different topology.
            Command::from(
                hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                    device: track_filter,
                    target: DeviceAutomationTarget::Parameter(hex_devices::filter::parameter::TYPE),
                    points: vec![AutomationPoint {
                        beat: BeatTime::ZERO,
                        value: AutomationValue::new(1.0).unwrap(),
                        outgoing: AutomationInterpolation::Step,
                    }],
                },
            ),
        ];

        let mut prev_pcm = render_revision(Arc::clone(&prev_rev), 1_024);
        for (step, cmd) in steps.into_iter().enumerate() {
            editor.execute(cmd).unwrap();
            let next_project = editor.project_arc();
            let inc = Arc::new(
                PreparedRevision::try_prepare_incremental(&prev_project, &next_project, &prev_rev)
                    .unwrap()
                    .unwrap_or_else(|| {
                        panic!("effect automation step {step} should hit incremental path")
                    }),
            );
            let full = Arc::new(
                PreparedRevision::prepare(
                    &next_project,
                    &media,
                    Arc::clone(&table),
                    Some(prev_rev.session()),
                )
                .unwrap(),
            );
            assert!(Arc::ptr_eq(inc.session(), prev_rev.session()));
            assert!(Arc::ptr_eq(inc.midi_preview(), prev_rev.midi_preview()));
            assert!(Arc::ptr_eq(
                inc.arrangement().signal_graph.as_ref().unwrap(),
                prev_rev.arrangement().signal_graph.as_ref().unwrap(),
            ));
            let inc_pcm = render_revision(Arc::clone(&inc), 1_024);
            let full_pcm = render_revision(full, 1_024);
            assert_eq!(inc_pcm, full_pcm, "step {step} PCM must match full compile");
            if matches!(step, 0 | 1 | 6 | 7 | 9) {
                assert_ne!(
                    inc_pcm, prev_pcm,
                    "step {step} device automation edit must change rendered audio"
                );
            }
            prev_pcm = inc_pcm;
            prev_project = next_project;
            prev_rev = inc;
        }
    }

    #[test]
    fn incremental_automation_rejects_malformed_or_unsupported_edits_like_full_compile() {
        use hex_lattice_contract::DeviceAutomationTarget;
        use hex_project::{
            AutomationInterpolation, AutomationPoint, AutomationReadSelection, AutomationValue,
            DeviceAutomation,
        };

        let sr = 48_000;
        let mut editor = Editor::new(Project::new(sr).unwrap(), 16).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "fx".into(),
            }))
            .unwrap()
        else {
            panic!("track");
        };
        let compressor_default_state = hex_devices::native_registry()
            .unwrap()
            .definition(hex_devices::compressor::COMPRESSOR_TYPE_ID)
            .unwrap()
            .default_state()
            .unwrap();
        let Created::Device(_) = editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: compressor_default_state,
            }))
            .unwrap()
        else {
            panic!("compressor");
        };

        let table = Arc::new(SineTable::new());
        let empty = BTreeMap::new();
        let base_project = editor.project_arc();
        let base_rev =
            PreparedRevision::prepare(&base_project, &empty, Arc::clone(&table), None).unwrap();

        // 1. Compressor lookahead changes latency and does not support automation.
        let mut bad_fx_snapshot = base_project.snapshot();
        bad_fx_snapshot.tracks[0].devices[0]
            .automation
            .push(DeviceAutomation {
                read_selection: AutomationReadSelection::Base,
                target: DeviceAutomationTarget::Parameter(
                    hex_devices::compressor::parameter::LOOKAHEAD,
                ),
                vst3_class: None,
                points: vec![AutomationPoint {
                    beat: BeatTime::ZERO,
                    value: AutomationValue::new(0.0).unwrap(),
                    outgoing: AutomationInterpolation::Step,
                }],
                touch: Vec::new(),
            });
        let bad_fx_project = Project::from_snapshot(bad_fx_snapshot).unwrap();
        let inc_err =
            PreparedRevision::try_prepare_incremental(&base_project, &bad_fx_project, &base_rev)
                .unwrap_err();
        let full_err = PreparedRevision::prepare(&bad_fx_project, &empty, Arc::clone(&table), None)
            .unwrap_err();
        assert_eq!(inc_err, full_err);

        // 2. Unknown native parameter ID on the compressor must fail identically.
        let mut bad_param_snapshot = base_project.snapshot();
        bad_param_snapshot.tracks[0].devices[0]
            .automation
            .push(DeviceAutomation {
                read_selection: AutomationReadSelection::Base,
                target: DeviceAutomationTarget::Parameter(
                    hex_lattice_contract::ParameterId::from_static(999_999),
                ),
                vst3_class: None,
                points: vec![AutomationPoint {
                    beat: BeatTime::ZERO,
                    value: AutomationValue::new(0.5).unwrap(),
                    outgoing: AutomationInterpolation::Step,
                }],
                touch: Vec::new(),
            });
        let bad_param_project = Project::from_snapshot(bad_param_snapshot).unwrap();
        let inc_param_err =
            PreparedRevision::try_prepare_incremental(&base_project, &bad_param_project, &base_rev)
                .unwrap_err();
        let full_param_err =
            PreparedRevision::prepare(&bad_param_project, &empty, Arc::clone(&table), None)
                .unwrap_err();
        assert_eq!(inc_param_err, full_param_err);

        // 3. Send automation lane changes (which can synthesize new CompiledSend edges)
        // must fall back to full compilation (Ok(None)) instead of silently skipping.
        let Created::ReturnTrack(ret) = editor
            .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
                name: "bus".into(),
            }))
            .unwrap()
        else {
            panic!("return");
        };
        let with_ret_project = editor.project_arc();
        let with_ret_rev =
            PreparedRevision::prepare(&with_ret_project, &empty, Arc::clone(&table), None).unwrap();
        editor
            .execute(Command::from(
                hex_project::AutomationCommand::SetTrackMixerAutomation {
                    track,
                    target: hex_project::MixerLaneTarget::Send(ret),
                    points: vec![hex_project::MixerAutomationPoint {
                        beat: BeatTime::ZERO,
                        value: 0.5,
                        outgoing: AutomationInterpolation::Step,
                    }],
                },
            ))
            .unwrap();
        let send_lane_project = editor.project_arc();
        assert!(
            PreparedRevision::try_prepare_incremental(
                &with_ret_project,
                &send_lane_project,
                &with_ret_rev,
            )
            .unwrap()
            .is_none(),
            "send_lanes change must fall back to full compilation"
        );
    }

    #[test]
    fn incremental_solo_and_mute_preserve_vst3_bindings_and_foreign_program_history() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(track_a) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "vst3 track".into(),
            }))
            .unwrap()
        else {
            panic!("track a");
        };
        let Created::Track(track_b) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "other track".into(),
            }))
            .unwrap()
        else {
            panic!("track b");
        };
        let vst3_state =
            hex_lattice_contract::NativeDeviceState::new(VST3_DEVICE_TYPE_ID, 1, vec![1, 2, 3, 4])
                .unwrap();
        let Created::Device(vst3_device) = editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track: track_a,
                before: None,
                state: vst3_state,
            }))
            .unwrap()
        else {
            panic!("vst3 device");
        };
        let empty = BTreeMap::new();
        let table = Arc::new(SineTable::new());
        let owner = crate::ProcessorChainOwner::Track(track_a.value());
        let binding = hex_lattice_contract::ForeignProcessorBinding {
            root: 1,
            instance: vst3_device.value(),
            graph: 1,
            epoch: 1,
        };
        struct Vst3Fixture {
            identity: hex_lattice::ProcessorInstanceIdentity,
            binding: hex_lattice_contract::ForeignProcessorBinding,
        }
        impl NativeDeviceMetadata for Vst3Fixture {
            fn type_id(&self) -> hex_lattice_contract::DeviceTypeId {
                VST3_DEVICE_TYPE_ID
            }
            fn state_version(&self) -> u32 {
                1
            }
            fn descriptors(&self) -> &'static [hex_lattice_contract::ParameterDescriptor] {
                &[]
            }
            fn default_state(
                &self,
            ) -> Result<
                hex_lattice_contract::NativeDeviceState,
                hex_lattice_contract::DeviceContractError,
            > {
                hex_lattice_contract::NativeDeviceState::new(VST3_DEVICE_TYPE_ID, 1, vec![1])
            }
            fn migrate_state(
                &self,
                state: &hex_lattice_contract::NativeDeviceState,
            ) -> Result<
                hex_lattice_contract::NativeDeviceState,
                hex_lattice_contract::DeviceContractError,
            > {
                Ok(state.clone())
            }
            fn read_parameter(
                &self,
                _: &hex_lattice_contract::NativeDeviceState,
                _: hex_lattice_contract::ParameterId,
            ) -> Result<
                hex_lattice_contract::ParameterValue,
                hex_lattice_contract::DeviceContractError,
            > {
                Err(hex_lattice_contract::DeviceContractError::UnknownParameter)
            }
            fn patch_parameter(
                &self,
                _: &hex_lattice_contract::NativeDeviceState,
                _: hex_lattice_contract::ParameterId,
                _: hex_lattice_contract::ParameterValue,
            ) -> Result<
                hex_lattice_contract::NativeDeviceState,
                hex_lattice_contract::DeviceContractError,
            > {
                Err(hex_lattice_contract::DeviceContractError::UnknownParameter)
            }
        }
        impl hex_lattice::NativeDeviceDefinition for Vst3Fixture {
            fn prepare_matrix(
                &self,
                _: &hex_lattice_contract::NativeDeviceState,
            ) -> Result<hex_lattice::StereoMatrix, hex_lattice_contract::DeviceContractError>
            {
                Ok(hex_lattice::StereoMatrix::identity())
            }
            fn prepare_instance_runtime_factory(
                &self,
                identity: hex_lattice::ProcessorInstanceIdentity,
                _: &hex_lattice_contract::NativeDeviceState,
                _: &hex_lattice::DevicePreparationContext<'_>,
            ) -> Result<
                Option<hex_lattice::PreparedProcessorFactory>,
                hex_lattice_contract::DeviceContractError,
            > {
                if identity != self.identity {
                    return Ok(None);
                }
                let foreign = hex_lattice::foreign::PreparedForeignProcessor::new(16, 0, 16)?
                    .with_binding(self.binding)?;
                Ok(Some(hex_lattice::PreparedProcessorFactory::Foreign(
                    foreign,
                )))
            }
        }
        let fixture = Vst3Fixture {
            identity: hex_lattice::ProcessorInstanceIdentity::new(owner, vst3_device.value())
                .unwrap(),
            binding,
        };
        let base_project = editor.project_arc();
        let base_rev =
            crate::AudioCandidateEffects::with_host_definitions(&[&fixture], |effects| {
                effects.prepare_semantic_revision(
                    &base_project,
                    &empty,
                    Arc::clone(&table),
                    None,
                    &Default::default(),
                )
            })
            .unwrap();
        assert_eq!(
            base_rev.compiled_vst3_device_state(owner, false, vst3_device.value()),
            Some(crate::CompiledVst3DeviceState::Foreign(binding))
        );
        assert_eq!(base_rev.arrangement_vst3_binding_count(), 1);

        // Solo and mute edits take the incremental path, reuse the SignalGraph
        // and VST3 binding, and survive `with_foreign_program_history_from`.
        editor
            .execute(Command::from(hex_project::TrackCommand::ToggleSolo {
                track: track_b,
                exclusive: true,
            }))
            .unwrap();
        let solo_project = editor.project_arc();
        let solo_inc =
            PreparedRevision::try_prepare_incremental(&base_project, &solo_project, &base_rev)
                .unwrap()
                .expect("solo edit with unchanged VST3 must use incremental fast-path");
        let solo_inc = solo_inc
            .with_foreign_program_history_from(&base_rev, |_| {
                crate::ForeignProgramFrontier::Unknown
            })
            .expect("incremental solo revision must retain foreign program history");
        assert_eq!(
            solo_inc.compiled_vst3_device_state(owner, false, vst3_device.value()),
            Some(crate::CompiledVst3DeviceState::Foreign(binding))
        );
        assert_eq!(solo_inc.arrangement_vst3_binding_count(), 1);
        assert!(solo_inc.arrangement().tracks()[0].mix.muted());
        assert!(!solo_inc.arrangement().tracks()[1].mix.muted());
        assert!(Arc::ptr_eq(
            &solo_inc.arrangement().tracks()[0].device_chain,
            &base_rev.arrangement().tracks()[0].device_chain
        ));

        // Editing a native effect (EQ) on the SAME track as the unchanged VST3
        // device must also take the incremental fast-path and preserve the
        // hosted VST3 binding and SignalGraph.
        let Created::Device(eq_device) = editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track: track_a,
                before: None,
                state: hex_devices::eq::EQ_DEFINITION.default_state().unwrap(),
            }))
            .unwrap()
        else {
            panic!("eq device");
        };
        let eq_base_project = editor.project_arc();
        let eq_base_rev =
            crate::AudioCandidateEffects::with_host_definitions(&[&fixture], |effects| {
                effects.prepare_semantic_revision(
                    &eq_base_project,
                    &empty,
                    Arc::clone(&table),
                    None,
                    &Default::default(),
                )
            })
            .unwrap();
        let mut eq_state =
            hex_devices::eq::EqState::decode(eq_base_project.device(eq_device).unwrap().state())
                .unwrap();
        let node =
            hex_devices::eq::Node::new(hex_devices::eq::NodeId::new(1).unwrap(), 1000.0, 3.5, 0)
                .unwrap();
        eq_state.add(node).unwrap();
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceState {
                    device: eq_device,
                    state: eq_state.encode().unwrap(),
                },
            ))
            .unwrap();
        let eq_edited_project = editor.project_arc();
        let eq_inc = PreparedRevision::try_prepare_incremental(
            &eq_base_project,
            &eq_edited_project,
            &eq_base_rev,
        )
        .unwrap()
        .expect(
            "native EQ edit alongside unchanged VST3 on the same track must hit incremental path",
        );
        let eq_inc = eq_inc
            .with_foreign_program_history_from(&eq_base_rev, |_| {
                crate::ForeignProgramFrontier::Unknown
            })
            .expect("incremental EQ edit alongside VST3 must retain foreign program history");
        assert_eq!(
            eq_inc.compiled_vst3_device_state(owner, false, vst3_device.value()),
            Some(crate::CompiledVst3DeviceState::Foreign(binding))
        );
        assert_eq!(eq_inc.arrangement_vst3_binding_count(), 1);
        assert!(Arc::ptr_eq(
            eq_inc.arrangement().signal_graph.as_ref().unwrap(),
            eq_base_rev.arrangement().signal_graph.as_ref().unwrap(),
        ));

        // Bypassing the VST3 device itself must still fall back to full compile.
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::ToggleDeviceBypass {
                    device: vst3_device,
                },
            ))
            .unwrap();
        let bypass_project = editor.project_arc();
        assert!(
            PreparedRevision::try_prepare_incremental(&eq_edited_project, &bypass_project, &eq_inc)
                .unwrap()
                .is_none(),
            "VST3 bypass change must fall back to full compilation"
        );
    }

    #[test]
    fn incremental_ab_switch_reuses_graph_sibling_native_arcs_and_matches_full_compile() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(track_a) = editor
            .execute(Command::from(
                hex_project::TrackCommand::InsertTrackWithDevice {
                    name: "lead".into(),
                    before_track: None,
                    slot: TrackDeviceSlot::Instrument,
                    state: hex_project::test_instrument_state().unwrap(),
                },
            ))
            .unwrap()
        else {
            panic!("track_a");
        };
        let Created::Track(track_b) = editor
            .execute(Command::from(
                hex_project::TrackCommand::InsertTrackWithDevice {
                    name: "pad".into(),
                    before_track: None,
                    slot: TrackDeviceSlot::Instrument,
                    state: hex_project::test_instrument_state().unwrap(),
                },
            ))
            .unwrap()
        else {
            panic!("track_b");
        };
        let Created::Clip(clip_a) = editor
            .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track: track_a,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(2).unwrap(),
            }))
            .unwrap()
        else {
            panic!("clip_a");
        };
        editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                clip: clip_a,
                pitch: 60,
                channel: 0,
                start: BeatTime::ZERO,
                duration: BeatTime::ONE,
                velocity: 100,
            }))
            .unwrap();
        let Created::Device(eq_device) = editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track: track_a,
                before: None,
                state: hex_devices::eq::EQ_DEFINITION.default_state().unwrap(),
            }))
            .unwrap()
        else {
            panic!("eq");
        };
        editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track: track_a,
                before: None,
                state: hex_devices::utility::UTILITY_DEFINITION
                    .default_state()
                    .unwrap(),
            }))
            .unwrap();
        editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track: track_b,
                before: None,
                state: hex_devices::utility::UTILITY_DEFINITION
                    .default_state()
                    .unwrap(),
            }))
            .unwrap();
        // Switch EQ to slot B and modify B so A and B differ audibly.
        editor
            .execute(Command::from(hex_project::DeviceCommand::CompareDevice {
                device: eq_device,
                expected: hex_project::DeviceVariant::A,
                action: hex_project::DeviceComparisonAction::Switch,
            }))
            .unwrap();
        let mut eq_b =
            hex_devices::eq::EqState::decode(editor.project().device(eq_device).unwrap().state())
                .unwrap();
        eq_b.add(
            hex_devices::eq::Node::new(hex_devices::eq::NodeId::new(1).unwrap(), 1000.0, 6.0, 0)
                .unwrap(),
        )
        .unwrap();
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceState {
                    device: eq_device,
                    state: eq_b.encode().unwrap(),
                },
            ))
            .unwrap();

        let empty = std::collections::BTreeMap::new();
        let table = Arc::new(SineTable::new());
        let project_b = editor.project_arc();
        let rev_b = Arc::new(
            PreparedRevision::prepare(&project_b, &empty, Arc::clone(&table), None).unwrap(),
        );

        editor
            .execute(Command::from(hex_project::DeviceCommand::CompareDevice {
                device: eq_device,
                expected: hex_project::DeviceVariant::B,
                action: hex_project::DeviceComparisonAction::Switch,
            }))
            .unwrap();
        let project_a = editor.project_arc();
        let inc_a = Arc::new(
            PreparedRevision::try_prepare_incremental(&project_b, &project_a, &rev_b)
                .unwrap()
                .expect("A/B switch on native EQ must use incremental fast-path"),
        );
        let full_a = Arc::new(
            PreparedRevision::prepare(&project_a, &empty, Arc::clone(&table), None).unwrap(),
        );

        // SignalGraph, unrelated track chains, and unchanged native sibling
        // devices on the edited track must all preserve Arc::ptr_eq.
        if let (Some(g_inc), Some(g_prev)) = (
            inc_a.arrangement().signal_graph.as_ref(),
            rev_b.arrangement().signal_graph.as_ref(),
        ) {
            assert!(Arc::ptr_eq(g_inc, g_prev), "SignalGraph must be reused");
        }
        assert!(
            Arc::ptr_eq(
                &inc_a.arrangement().tracks()[1].device_chain,
                &rev_b.arrangement().tracks()[1].device_chain,
            ),
            "unrelated track chain must be reused"
        );
        assert!(
            Arc::ptr_eq(
                inc_a.arrangement().tracks()[0].device_chain[1]
                    .configuration
                    .as_ref()
                    .unwrap(),
                rev_b.arrangement().tracks()[0].device_chain[1]
                    .configuration
                    .as_ref()
                    .unwrap(),
            ),
            "unchanged native sibling device on edited track must preserve Arc::ptr_eq"
        );
        assert!(
            !Arc::ptr_eq(
                inc_a.arrangement().tracks()[0].device_chain[0]
                    .configuration
                    .as_ref()
                    .unwrap(),
                rev_b.arrangement().tracks()[0].device_chain[0]
                    .configuration
                    .as_ref()
                    .unwrap(),
            ),
            "switched EQ device must receive its new configuration"
        );
        assert_eq!(
            render_revision(inc_a, 512),
            render_revision(full_a, 512),
            "incremental A/B switch must render audio identical to full compile"
        );
    }

    #[test]
    fn midi_time_range_duplicate_with_gain_automation_uses_incremental_fast_path() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(midi_track) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "synth".into(),
            }))
            .unwrap()
        else {
            panic!("midi track");
        };
        let Created::Track(_) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "other".into(),
            }))
            .unwrap()
        else {
            panic!("other track");
        };
        let Created::Clip(midi_clip) = editor
            .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track: midi_track,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(2).unwrap(),
            }))
            .unwrap()
        else {
            panic!("midi clip");
        };
        editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                clip: midi_clip,
                start: BeatTime::ZERO,
                duration: BeatTime::from_quarters(1).unwrap(),
                pitch: 60,
                channel: 0,
                velocity: 100,
            }))
            .unwrap();
        editor
            .execute(Command::from(
                hex_project::AutomationCommand::ReplaceTrackGainEnvelope {
                    track: midi_track,
                    points: vec![
                        hex_project::GainPoint {
                            beat: BeatTime::ZERO,
                            gain: 0.4,
                            incoming_gain: None,
                            outgoing: hex_project::GainInterpolation::Linear,
                        },
                        hex_project::GainPoint {
                            beat: BeatTime::from_quarters(1).unwrap(),
                            gain: 0.9,
                            incoming_gain: None,
                            outgoing: hex_project::GainInterpolation::Step,
                        },
                    ],
                },
            ))
            .unwrap();

        let empty = std::collections::BTreeMap::new();
        let table = Arc::new(SineTable::new());
        let before = editor.project_arc();
        let prev_rev =
            Arc::new(PreparedRevision::prepare(&before, &empty, Arc::clone(&table), None).unwrap());

        let range = hex_project::TimeRange::new(vec![midi_track], 0, 48_000).unwrap();
        editor
            .execute(Command::from(hex_project::ClipCommand::CopyTimeRangeTo {
                range,
                track: midi_track,
                frame: 48_000,
            }))
            .unwrap();
        let after = editor.project_arc();
        assert_ne!(
            before.track(midi_track).unwrap().gain_lane(),
            after.track(midi_track).unwrap().gain_lane(),
            "test precondition: duplicating time range must copy gain automation"
        );
        assert_ne!(
            before.track(midi_track).unwrap().midi_clips(),
            after.track(midi_track).unwrap().midi_clips(),
            "test precondition: duplicating time range must copy MIDI clip"
        );

        let inc = Arc::new(
            PreparedRevision::try_prepare_incremental(&before, &after, &prev_rev)
                .unwrap()
                .expect("MIDI time-range duplicate with gain automation must use incremental path"),
        );
        let full =
            Arc::new(PreparedRevision::prepare(&after, &empty, Arc::clone(&table), None).unwrap());
        assert!(Arc::ptr_eq(inc.session(), prev_rev.session()));
        if let (Some(g_inc), Some(g_prev)) = (
            inc.arrangement().signal_graph.as_ref(),
            prev_rev.arrangement().signal_graph.as_ref(),
        ) {
            assert!(Arc::ptr_eq(g_inc, g_prev), "SignalGraph must be reused");
        }
        assert!(
            Arc::ptr_eq(
                &inc.arrangement().tracks()[1].device_chain,
                &prev_rev.arrangement().tracks()[1].device_chain,
            ),
            "unrelated track chain must be reused"
        );
        assert_eq!(
            render_revision(inc, 4_096),
            render_revision(full, 4_096),
            "incremental MIDI+mixer time-range duplicate must match full compile"
        );
    }
}
