//! Core control-side Arrangement compilation and shared-source density
//! validation.

use super::{
    CompiledEffectPlan, PreparedAudioSourceRef, PreparedSourceInstruments, compile_device_effects,
    compile_effect_devices, prepare_foreign_instrument, prepare_source_effect_recipes,
    prepare_source_instruments_with_cache, validate_source_midi_roots,
};
use crate::{
    Invalid, Project, Track,
    audio_transform::{
        ResolvedGroupAudio, materializes_musical_outer_fade, previews_event_source_peaks,
    },
    serial_effect_power::EffectPower,
};
use hex_project::{Asset, AssetId};
use std::sync::Arc;

/// Unit admission uses the caller's actual effect registry. Live revisions
/// compile Arrangement and Session together before canonical publication.
fn validate_serial_effect_units(
    project: &hex_project::Project,
    registry: &hex_lattice::NativeDeviceRegistry<'_>,
) -> Result<(), Invalid> {
    if crate::device_automation::effect_devices(project).any(|device| {
        device.parent().is_some() && registry.definition(device.state().type_id()).is_none()
    }) {
        return Err(Invalid("serial child is not a supported effect"));
    }
    Ok(())
}

pub(super) fn compile_project_inner<'a>(
    snapshot: &'a hex_project::Project,
    mut resolve_source: impl FnMut(&'a Asset, u32) -> Result<PreparedAudioSourceRef<'a>, Invalid>,
    mut previews: Option<&mut Vec<crate::MidiClipPreview>>,
    options: super::CompileOptions<'_, '_>,
    transforms: &crate::audio_transform::AudioTransformPreparation,
) -> Result<
    (
        Project,
        Vec<crate::MidiClipPreview>,
        PreparedSourceInstruments,
    ),
    Invalid,
> {
    let super::CompileOptions {
        sine_table: _prepared_sine_table,
        registry,
        instrument_registry,
        shared_contexts,
        preprepared_instruments,
        gain_envelope_validated,
        transforms: _,
        samplers,
        native_input,
        external_inputs,
    } = options;
    // #2740 supplies the pitch-aware runtime. Refuse until then rather than
    // accepting a saved tuned project and silently playing equal temperament.
    validate_serial_effect_units(snapshot, registry)?;
    crate::device_automation::validate_project_with_registry(snapshot, registry)?;
    let daw_modulation =
        crate::daw_modulation::PreparedDawModulation::prepare(snapshot)?.map(Arc::new);
    let merged_external_buf: Vec<crate::device_automation::NativeParameterInputTarget>;
    let external_inputs = if let Some(daw) = daw_modulation.as_deref()
        && !daw.external_targets().is_empty()
    {
        let mut merged = Vec::with_capacity(external_inputs.len() + daw.external_targets().len());
        merged.extend_from_slice(external_inputs);
        for &target in daw.external_targets() {
            if !merged.iter().any(|existing| {
                existing.device() == target.device() && existing.target() == target.target()
            }) {
                merged.push(target);
            }
        }
        merged_external_buf = merged;
        merged_external_buf.as_slice()
    } else {
        external_inputs
    };
    let (foreign_bytes, _) = crate::foreign_automation::candidate::quote_ordinary(snapshot)
        .map_err(|_| Invalid("authored vst3 project exceeds its preparation bounds"))?;
    if foreign_bytes > hex_lattice::MAX_PROCESSOR_BANK_RUNTIME_BYTES {
        return Err(Invalid(
            "authored vst3 project exceeds its preparation bounds",
        ));
    }
    if !gain_envelope_validated {
        crate::gain_envelope::validate_project(snapshot)?;
    }
    validate_source_midi_roots(snapshot)?;
    let return_feed_plan = crate::return_feed_plan::ReturnFeedPlan::prepare(snapshot)?;
    crate::midi_compile::validate_arrangement_occurrences(snapshot)?;
    let mut local_preprepared;
    let (shared_contexts, preprepared_instruments) = match shared_contexts {
        Some(contexts) => (contexts, preprepared_instruments),
        None => {
            let (contexts, prepared) =
                crate::shared_analytic::SharedAnalyticContextTable::prepare_scoped_with_instruments(
                    snapshot,
                    instrument_registry,
                    None,
                    samplers,
                )?;
            local_preprepared = prepared;
            (contexts, Some(&mut local_preprepared))
        }
    };
    let device_context = hex_lattice::DevicePreparationContext {
        sample_rate: snapshot.sample_rate(),
        tuning: shared_contexts.tuning(),
        resources: &hex_lattice::EMPTY_DEVICE_RESOURCES,
    };
    let source_instruments = prepare_source_instruments_with_cache(
        snapshot,
        instrument_registry,
        &shared_contexts,
        samplers,
        preprepared_instruments,
    )?;
    let project_rate = snapshot.sample_rate();
    let any_offline_assets = snapshot.offline_assets().next().is_some();
    let mut audio_clip_views = Vec::new();
    let mut musical_peak_limit: Option<usize> = None;
    // The bake already visits every sample. Bound the additional optional read
    // for unfaded candidates across the entire revision, including repeats.
    let mut neutral_peak_budget = hex_project::MAX_AUDIO_DOMAIN_FRAMES;
    let solo = crate::TrackSoloSelection::prepare(snapshot);
    let mut tracks = Vec::new();
    tracks
        .try_reserve_exact(snapshot.tracks().len())
        .map_err(|_| Invalid("could not reserve compiled tracks"))?;
    let mut stateful_count = 0_usize;
    let mut stateful_bytes = 0_usize;
    let mut midi_bank_bytes = 0_usize;
    let mut midi_bank_references = 0_usize;
    let mut cached_asset: Option<(AssetId, &'a Asset, bool, Option<PreparedAudioSourceRef<'a>>)> =
        None;
    for (track_index, track) in snapshot.tracks().iter().enumerate() {
        let source_id = snapshot.midi_source_track(track.id());
        let source_index = if source_id == track.id() {
            track_index
        } else {
            snapshot
                .tracks()
                .iter()
                .position(|track| track.id() == source_id)
                .ok_or(Invalid("midi source root is missing"))?
        };
        let midi_source = &snapshot.tracks()[source_index];
        let source_config = track
            .instrument()
            .and_then(|device| source_instruments.get(&device.id()));
        let has_receiver = track
            .source_id()
            .and_then(|id| snapshot.native_source(id))
            .and_then(hex_project::NativeSource::receiver)
            .is_some();
        let instrument_config = source_config
            .filter(|_| has_receiver)
            .map(|prepared| &prepared.config);
        let foreign_instrument =
            prepare_foreign_instrument(track, snapshot, registry, &device_context)?;
        let instrument_latency = if let Some(node) = &foreign_instrument {
            node.algorithmic_latency_frames()
        } else if track.receives_source_audio() {
            source_config.map_or(Some(0), |prepared| prepared.latency)
        } else {
            Some(0)
        };
        let instrument_runtime_latency = if foreign_instrument.is_some() {
            instrument_latency
        } else if track.receives_source_audio() {
            source_config.map_or(Some(0), |prepared| prepared.runtime_latency)
        } else {
            Some(0)
        };
        let built_in_limits = source_config.and_then(|prepared| prepared.mutable_limits);
        let foreign_limits = foreign_instrument
            .as_ref()
            .filter(|node| !node.bypassed || node.automation.has_host_bypass())
            .map(|_| crate::mutable_instrument::authored_gate::FOREIGN_GATE_LIMITS);
        let mutable_limits = built_in_limits.or(foreign_limits);
        if mutable_limits.is_some()
            && let Some(instrument) = instrument_config.map(Arc::as_ref)
        {
            for clip in midi_source.midi_clips().iter().filter(|clip| clip.active()) {
                for note in clip.source().notes().iter().filter(|note| note.active()) {
                    instrument
                        .validate_event_note(note.pitch(), note.velocity())
                        .map_err(|_| Invalid("mutable instrument note is unsupported"))?;
                }
            }
        }
        let mutable_looping_source = if track.receives_source_audio() {
            track.source_id().is_some_and(|source| {
                snapshot.source_contributors(source).any(|contributor| {
                    snapshot
                        .track(snapshot.midi_source_track(contributor.id()))
                        .is_some_and(|root| {
                            root.midi_clips()
                                .iter()
                                .any(|clip| clip.active() && clip.source().looping())
                        })
                })
            })
        } else {
            false
        };
        let mutable_instrument = built_in_limits.is_some();
        let is_frozen = track.frozen().is_some();
        let (clips, has_streamed_clips) = clips::compile_track_clips(
            track,
            clips::TrackClipsContext {
                snapshot,
                project_rate,
                any_offline_assets,
                transforms,
                audio_clip_views: &mut audio_clip_views,
                musical_peak_limit: &mut musical_peak_limit,
                neutral_peak_budget: &mut neutral_peak_budget,
                cached_asset: &mut cached_asset,
                resolve_source: &mut resolve_source,
            },
        )?;
        let gates = solo.gates(snapshot, track_index, track)?;
        let muted = gates.muted();
        let solo_muted_key_source = gates.key_only;
        let local_content_enabled = gates.local_content_enabled;
        let plays_clips = gates.plays_clips;
        if source_index != track_index && previews.is_some() && !track.midi_clips().is_empty() {
            // Authored preview remains on its canonical owner even when that owner's
            // instrument listens to a different root.
            crate::midi_compile::compile_instrument_track(
                snapshot,
                track,
                None,
                None,
                None,
                Arc::clone(&shared_contexts),
                previews.as_deref_mut(),
            )?;
        }
        let instrument = if is_frozen
            || midi_source.midi_clips().is_empty()
            || (!plays_clips && source_index == track_index)
        {
            None
        } else {
            let prepared_instrument = track
                .instrument()
                .filter(|device| !device.bypassed() || device.has_reading_host_bypass_automation())
                .and_then(|_| instrument_config.map(Arc::as_ref));
            Some(
                crate::midi_compile::compile_instrument_track(
                    snapshot,
                    midi_source,
                    prepared_instrument,
                    mutable_limits,
                    track
                        .instrument()
                        .and_then(|device| shared_contexts.index_for_device(device.id()))
                        .and_then(|index| shared_contexts.owner(index).map(|owner| (index, owner))),
                    Arc::clone(&shared_contexts),
                    if source_index == track_index {
                        previews.as_deref_mut()
                    } else {
                        None
                    },
                )?
                .ok_or(Invalid("instrument content missing after compile"))?,
            )
        };
        if let Some(instrument) = &instrument {
            midi_bank_bytes = midi_bank_bytes
                .checked_add(instrument.prepared_storage_bytes()?)
                .ok_or(Invalid("midi note bank byte count overflow"))?;
            midi_bank_references = midi_bank_references
                .checked_add(instrument.spans.len())
                .ok_or(Invalid("midi note bank reference count overflow"))?;
            crate::midi_note_bank::PreparedMidiNoteBank::validate_project_budget(
                midi_bank_bytes,
                midi_bank_references,
                crate::midi_note_bank::MAX_ARRANGEMENT_NOTE_BANK_REFERENCES,
            )?;
        }
        let effect_plan = if is_frozen {
            CompiledEffectPlan {
                fused: None,
                prefix: None,
                suffix: None,
                device_chain: Vec::new(),
            }
        } else {
            compile_device_effects(
                track,
                snapshot,
                registry,
                &device_context,
                native_input,
                external_inputs,
            )?
        };
        let device_chain = effect_plan.device_chain;
        for device in &device_chain {
            if let Some(definition) = &device.definition {
                stateful_count = stateful_count
                    .checked_add(1)
                    .ok_or(Invalid("stateful device count overflow"))?;
                stateful_bytes = stateful_bytes
                    .checked_add(
                        definition
                            .declared_pair_bytes()
                            .ok_or(Invalid("stateful pair byte count overflow"))?,
                    )
                    .ok_or(Invalid("stateful device runtime budget overflow"))?;
                if stateful_count > hex_lattice::MAX_STATEFUL_PROCESSORS
                    || stateful_bytes > hex_lattice::MAX_PROCESSOR_BANK_RUNTIME_BYTES * 2
                {
                    return Err(Invalid(
                        "stateful device runtime exceeds its bounded budget",
                    ));
                }
            }
        }
        let mut sends = Vec::new();
        let mut send_envelopes = Vec::new();
        let reads_auto = track.automation_mode().reads_automation();
        for send in track.sends() {
            let return_index = snapshot
                .return_tracks()
                .iter()
                .position(|candidate| candidate.id() == send.return_track())
                .ok_or(Invalid("send return target is missing during compile"))?;
            let env = if reads_auto {
                match track.send_lane(send.return_track()) {
                    Some(lane) => crate::mixer_envelope::PreparedMixerLane::prepare(
                        lane,
                        snapshot.tempo_map(),
                    )?,
                    None => None,
                }
            } else {
                None
            };
            sends.push(crate::CompiledSend {
                return_index,
                gain: send.gain(),
            });
            send_envelopes.push(env);
        }
        if reads_auto {
            for (return_id, lane) in track.send_lanes() {
                let return_index = snapshot
                    .return_tracks()
                    .iter()
                    .position(|candidate| candidate.id() == *return_id)
                    .ok_or(Invalid(
                        "send automation return target is missing during compile",
                    ))?;
                if sends
                    .iter()
                    .any(|existing| existing.return_index == return_index)
                {
                    continue;
                }
                let env =
                    crate::mixer_envelope::PreparedMixerLane::prepare(lane, snapshot.tempo_map())?;
                sends.push(crate::CompiledSend {
                    return_index,
                    gain: 0.0,
                });
                send_envelopes.push(env);
            }
        }
        if let Some(daw) = daw_modulation.as_deref() {
            for return_id in daw.modulated_sends_for_track(track.id()) {
                let return_index = snapshot
                    .return_tracks()
                    .iter()
                    .position(|candidate| candidate.id() == return_id)
                    .ok_or(Invalid(
                        "modulated send return target is missing during compile",
                    ))?;
                if sends
                    .iter()
                    .any(|existing| existing.return_index == return_index)
                {
                    continue;
                }
                sends.push(crate::CompiledSend {
                    return_index,
                    gain: 0.0,
                });
                send_envelopes.push(None);
            }
        }
        let balance_envelope = if reads_auto {
            crate::mixer_envelope::PreparedMixerLane::prepare(
                track.balance_lane(),
                snapshot.tempo_map(),
            )?
        } else {
            None
        };
        let mute_envelope = if reads_auto {
            crate::mixer_envelope::PreparedMixerLane::prepare(
                track.mute_lane(),
                snapshot.tempo_map(),
            )?
        } else {
            None
        };
        tracks.push(
            Track::with_audio_instrument_and_effects(crate::track::TrackBuildConfig {
                clips,
                has_streamed_clips,
                gain: track.gain(),
                muted,
                balance: track.balance(),
                instrument,
                instrument_position: if is_frozen {
                    0
                } else {
                    track.instrument_position().unwrap_or(0)
                },
                effects: effect_plan.fused,
                ordered_prefix: effect_plan.prefix,
                ordered_suffix: effect_plan.suffix,
                device_chain,
            })?
            .with_track_id(track.id())
            .with_input_monitoring(track.input_monitoring())
            .with_source_audio_receiver(track.receives_source_audio())
            .with_source_mix_scope(
                local_content_enabled && !track.retained_source_path(),
                local_content_enabled,
            )
            .with_solo_muted_key_source(solo_muted_key_source)
            .with_source_binding(
                if is_frozen { None } else { track.source_id() },
                if is_frozen {
                    None
                } else {
                    track
                        .source_id()
                        .and_then(|source| snapshot.native_source(source))
                        .and_then(hex_project::NativeSource::receiver)
                        .and_then(|receiver| {
                            snapshot
                                .tracks()
                                .iter()
                                .position(|track| track.id() == receiver)
                        })
                },
            )
            .with_midi_source_index(if is_frozen {
                None
            } else {
                (source_index != track_index).then_some(source_index)
            })
            .with_instrument_config(if is_frozen {
                None
            } else {
                track.instrument().filter(|_| track.receives_source_audio())
            })
            .with_instrument_bypass_lane(if is_frozen || !reads_auto {
                None
            } else {
                track
                    .instrument()
                    .filter(|_| track.receives_source_audio())
                    .map(|device| {
                        crate::mixer_envelope::PreparedBypassLane::prepare(
                            device,
                            snapshot.tempo_map(),
                            snapshot.sample_rate(),
                        )
                    })
                    .transpose()?
                    .flatten()
                    .map(Arc::new)
            })
            .with_tuning_identity(shared_contexts.tuning_identity())
            .with_instrument_latency(
                if is_frozen {
                    Some(0)
                } else {
                    instrument_latency
                },
                if is_frozen {
                    Some(0)
                } else {
                    instrument_runtime_latency
                },
            )
            .with_mutable_instrument(
                !is_frozen && mutable_instrument && track.receives_source_audio(),
                !is_frozen && mutable_looping_source,
            )
            .with_foreign_instrument(if is_frozen { None } else { foreign_instrument })
            .with_sends(sends)
            .with_gain_envelope(
                if reads_auto {
                    track.gain_lane()
                } else {
                    static EMPTY_GAIN_LANE: std::sync::LazyLock<hex_project::GainLane> =
                        std::sync::LazyLock::new(hex_project::GainLane::default);
                    &EMPTY_GAIN_LANE
                },
                snapshot.tempo_map(),
                track.balance(),
                track.gain(),
            )?
            .with_mixer_envelopes(balance_envelope, mute_envelope, send_envelopes),
        );
    }
    validate_shared_arrangement_density(snapshot, &tracks, &source_instruments)?;
    let mut return_buses = Vec::new();
    return_buses
        .try_reserve_exact(snapshot.return_tracks().len())
        .map_err(|_| Invalid("could not reserve compiled return tracks"))?;
    for return_track in snapshot.return_tracks() {
        let effect_plan = compile_effect_devices(
            EffectPower::new(return_track.devices())?,
            hex_lattice::ProcessorChainOwner::Return(return_track.id().value()),
            snapshot,
            &device_context,
            registry,
            native_input,
            external_inputs,
        )?;
        for device in &effect_plan.device_chain {
            if let Some(definition) = &device.definition
                && !definition.is_powered_off()
            {
                stateful_count = stateful_count
                    .checked_add(1)
                    .ok_or(Invalid("stateful device count overflow"))?;
                stateful_bytes = stateful_bytes
                    .checked_add(
                        definition
                            .declared_pair_bytes()
                            .ok_or(Invalid("stateful pair byte count overflow"))?,
                    )
                    .ok_or(Invalid("stateful device runtime budget overflow"))?;
                if stateful_count > hex_lattice::MAX_STATEFUL_PROCESSORS
                    || stateful_bytes > hex_lattice::MAX_PROCESSOR_BANK_RUNTIME_BYTES * 2
                {
                    return Err(Invalid(
                        "stateful device runtime exceeds its bounded budget",
                    ));
                }
            }
        }
        return_buses.push(crate::ReturnBus {
            id: return_track.id(),
            gain: return_track.gain(),
            muted: return_track.muted(),
            pre_fader: return_track.pre_fader(),
            matrix: effect_plan.fused,
            device_chain: std::sync::Arc::from(effect_plan.device_chain),
            output_meter: Default::default(),
        });
    }
    let main_plan = compile_effect_devices(
        EffectPower::new(snapshot.main_devices())?
            .with_chain_bypass(snapshot.main_processing_bypassed()),
        hex_lattice::ProcessorChainOwner::Main,
        snapshot,
        &device_context,
        registry,
        native_input,
        external_inputs,
    )?;
    for device in &main_plan.device_chain {
        if let Some(definition) = &device.definition {
            if !definition.is_powered_off() {
                stateful_count = stateful_count
                    .checked_add(1)
                    .ok_or(Invalid("stateful device count overflow"))?;
            }
            stateful_bytes = stateful_bytes
                .checked_add(
                    definition
                        .declared_pair_bytes()
                        .ok_or(Invalid("stateful pair byte count overflow"))?,
                )
                .ok_or(Invalid("stateful device runtime budget overflow"))?;
            if stateful_count > hex_lattice::MAX_STATEFUL_PROCESSORS
                || stateful_bytes > hex_lattice::MAX_PROCESSOR_BANK_RUNTIME_BYTES * 2
            {
                return Err(Invalid(
                    "stateful device runtime exceeds its bounded budget",
                ));
            }
        }
    }
    let mut project = Project::with_compiled_tracks(
        snapshot.sample_rate(),
        tracks,
        return_buses,
        snapshot.loop_region(),
        snapshot.master_gain(),
        shared_contexts,
    )?;
    project.master_gain =
        crate::PreparedMasterGain::with_mono(snapshot.master_gain(), snapshot.main_mono())?;
    project.main_device_chain = std::sync::Arc::from(main_plan.device_chain);
    project.audio_clip_views = audio_clip_views;
    project.return_feed_plan = return_feed_plan;
    let feeds = snapshot
        .authored_routing()
        .iter()
        .map(|feed| {
            let source = snapshot
                .return_tracks()
                .iter()
                .position(|bus| bus.id() == feed.source())
                .ok_or(Invalid("compensation feed source is missing"))?;
            let target = snapshot
                .return_tracks()
                .iter()
                .position(|bus| bus.id() == feed.destination())
                .ok_or(Invalid("compensation feed target is missing"))?;
            Ok((source, target, feed.gain()))
        })
        .collect::<Result<Vec<_>, Invalid>>()?;
    project.tempo_map = Some(snapshot.tempo_map().clone());
    project.tempo_max_micro_bpm =
        crate::PreparedTempoMap::validate_canonical(snapshot.tempo_map(), snapshot.sample_rate())
            .map_err(|_| Invalid("invalid midi volume project timing"))?;
    project.midi_routing = snapshot
        .midi_routes()
        .iter()
        .map(|route| (route.source(), route.destination()))
        .collect();
    project.midi_routing.sort_unstable();
    project.source_effects = {
        let context = hex_lattice::DevicePreparationContext {
            sample_rate: project.sample_rate(),
            tuning: project.shared_contexts().tuning(),
            resources: &hex_lattice::EMPTY_DEVICE_RESOURCES,
        };
        prepare_source_effect_recipes(
            &project,
            snapshot,
            registry,
            &context,
            native_input,
            external_inputs,
        )?
    };
    project.signal_graph = crate::signal_graph::SignalGraph::prepare(&project, &feeds, snapshot)?;
    project.main_output_latency_frames = crate::main_chain::output_latency(
        project
            .signal_graph
            .as_ref()
            .map_or(0, |graph| graph.main_latency()),
        &project.main_device_chain,
    )?;
    if project
        .signal_graph
        .as_ref()
        .is_some_and(|graph| graph.needs_upstream_frame_routing())
    {
        for track in &mut project.tracks {
            track.source_mix = crate::PreparedTrackMix::identity();
        }
    }
    if let Some(daw) = daw_modulation.as_deref() {
        for track in &mut project.tracks {
            if track
                .canonical_track_id()
                .is_some_and(|id| daw.affects_track(id))
            {
                track.source_mix = crate::PreparedTrackMix::identity();
            }
        }
    }
    project.daw_modulation = daw_modulation;
    Ok((
        project,
        previews.map(std::mem::take).unwrap_or_default(),
        source_instruments,
    ))
}

/// Independently valid contributor spans share one voice/event owner. Sweep
mod clips;
use clips::validate_shared_arrangement_density;
