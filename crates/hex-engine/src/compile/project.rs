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
    // At most 262,144 neutral leaf bins (~6 MiB of peak+RMS data) per
    // Arrangement revision. Allocate them evenly among candidates, including
    // clips before their first fade.
    // Computed lazily on the first clip with an `audio_edit()` so plain
    // arrangements skip an extra full-project clip scan.
    let musical_peak_candidate = |clip: &hex_project::Clip| {
        clip.audio_edit().is_some_and(|edit| {
            matches!(edit.domain.clock, hex_project::AudioDomainClock::Beats(_))
                && (edit.domain.fade_clock == hex_project::AudioClipFadeClock::Outer
                    || edit.domain.fade.is_neutral())
        })
    };
    let mut musical_peak_limit: Option<usize> = None;
    // The bake already visits every sample. Bound the additional optional read
    // for unfaded candidates across the entire revision, including repeats.
    let mut neutral_peak_budget = hex_project::MAX_AUDIO_DOMAIN_FRAMES;
    let solo = crate::TrackSoloSelection::prepare(snapshot);
    let any_soloed = solo.any;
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
        let (clips, has_streamed_clips) = if let Some(freeze) = track.frozen() {
            let asset = snapshot
                .asset(freeze.asset)
                .ok_or(Invalid("frozen track asset missing"))?;
            if any_offline_assets && snapshot.asset_offline(asset.id()) {
                (Vec::new(), false)
            } else {
                let source = resolve_source(asset, project_rate)?;
                let (clip, streamed) = match source {
                    PreparedAudioSourceRef::Resident(audio) => (
                        crate::Clip::region(
                            audio.clone(),
                            freeze.start,
                            freeze.duration,
                            0,
                            freeze.source_frames,
                            false,
                        )?,
                        false,
                    ),
                    PreparedAudioSourceRef::Streamed(stream)
                    | PreparedAudioSourceRef::StreamedWithPitch(stream, _) => (
                        crate::Clip::streamed_region(
                            Arc::clone(stream),
                            freeze.start,
                            freeze.duration,
                            0,
                            freeze.source_frames,
                            false,
                        )?,
                        true,
                    ),
                };
                if !clip.matches_sample_rate(project_rate) {
                    return Err(Invalid(
                        "prepared audio sources must match the project rate",
                    ));
                }
                (vec![clip], streamed)
            }
        } else {
            let mut compiled_clips = Vec::new();
            compiled_clips
                .try_reserve_exact(track.clips().len())
                .map_err(|_| Invalid("could not reserve compiled clips"))?;
            let mut track_has_streamed = false;
            for clip in track.clips() {
                let asset_id = clip.asset();
                let (asset, asset_offline, cached_source) = match cached_asset {
                    Some((id, asset, offline, source)) if id == asset_id => {
                        (asset, offline, source)
                    }
                    _ => {
                        let asset = snapshot
                            .asset(asset_id)
                            .ok_or(Invalid("project asset missing"))?;
                        let offline = any_offline_assets && snapshot.asset_offline(asset_id);
                        cached_asset = Some((asset_id, asset, offline, None));
                        (asset, offline, None)
                    }
                };
                if clip.audio_edit().is_none() {
                    if asset_offline {
                        continue;
                    }
                    let source = match cached_source {
                        Some(source) => source,
                        None => {
                            let resolved = resolve_source(asset, project_rate)?;
                            cached_asset = Some((asset_id, asset, false, Some(resolved)));
                            resolved
                        }
                    };
                    let compiled = match source {
                        PreparedAudioSourceRef::Resident(audio) => {
                            crate::Clip::direct_resident(audio.clone(), clip)?
                        }
                        PreparedAudioSourceRef::Streamed(stream)
                        | PreparedAudioSourceRef::StreamedWithPitch(stream, _) => {
                            track_has_streamed = true;
                            crate::Clip::direct_streamed(Arc::clone(stream), clip)?
                        }
                    };
                    if !compiled.matches_sample_rate(project_rate) {
                        return Err(Invalid(
                            "prepared audio sources must match the project rate",
                        ));
                    }
                    if let Some(audio) = &compiled.audio
                        && audio.has_custody()
                    {
                        audio_clip_views
                            .try_reserve(1)
                            .map_err(|_| Invalid("audio waveform sidecar allocation failed"))?;
                        audio_clip_views.push(crate::PreparedAudioClipView {
                            clip: clip.id(),
                            audio: audio.clone(),
                            offset: compiled.source_offset as u64,
                            length: compiled.end - compiled.start,
                            sparse: compiled.metadata.as_deref().and_then(|m| m.sparse.clone()),
                            neutral_musical_peaks: Vec::new(),
                            neutral_musical_mean_squares: Vec::new(),
                            neutral_musical_identical_channels: false,
                            event_source_peaks: None,
                            event_source_repeat: None,
                            event_source_occurrences: None,
                            event_sources: None,
                            repeat: crate::PreparedAudioRepeat::from_clip(&compiled),
                        });
                    }
                    compiled_clips.push(compiled);
                    continue;
                }
                // Offline media (missing at open) compiles to no playback: the clip
                // stays in the project and renders silence with no callback work.
                if asset_offline
                    || (any_offline_assets
                        && clip.has_retained_audio_roots()
                        && clip
                            .retained_audio_roots()
                            .any(|root| snapshot.asset_offline(root.clip.asset())))
                {
                    continue;
                }
                let musical_peak_limit = *musical_peak_limit.get_or_insert_with(|| {
                    let candidates = snapshot
                        .tracks()
                        .iter()
                        .flat_map(|track| track.clips())
                        .filter(|clip| musical_peak_candidate(clip))
                        .count();
                    (262_144 / candidates.max(1))
                        .min(crate::audio_transform::MAX_PREPARED_PEAK_BINS)
                });
                let bakes_musical_fade = clip
                    .audio_edit()
                    .is_some_and(materializes_musical_outer_fade);
                let (mut compiled, materialized) = if let Some(events) = clip
                    .audio_edit()
                    .and_then(|edit| edit.domain.events.as_ref())
                    .filter(|events| !events.sources.is_empty())
                {
                    let mut resolved = Vec::new();
                    resolved
                        .try_reserve_exact(events.sources.len())
                        .map_err(|_| Invalid("grouped audio dependency allocation failed"))?;
                    for root in clip.retained_audio_roots() {
                        resolved
                            .try_reserve(1)
                            .map_err(|_| Invalid("grouped audio dependency allocation failed"))?;
                        let asset = snapshot
                            .asset(root.clip.asset())
                            .ok_or(Invalid("grouped audio source asset missing"))?;
                        let backing = match resolve_source(asset, project_rate) {
                            Ok(PreparedAudioSourceRef::Resident(audio)) => {
                                ResolvedGroupAudio::Resident(audio)
                            }
                            Ok(
                                PreparedAudioSourceRef::Streamed(_)
                                | PreparedAudioSourceRef::StreamedWithPitch(_, _),
                            ) => match transforms.resolve_group_source_window(
                                root,
                                asset,
                                project_rate,
                            )? {
                                Some(window) => ResolvedGroupAudio::Window(window),
                                None => {
                                    return Err(Invalid(
                                        "grouped audio preparation requires resident sources; source changes were not committed",
                                    ));
                                }
                            },
                            Err(Invalid("decoded media missing")) => match transforms
                                .resolve_group_source_window(root, asset, project_rate)?
                            {
                                Some(window) => ResolvedGroupAudio::Window(window),
                                None => return Err(Invalid("decoded media missing")),
                            },
                            Err(error) => return Err(error),
                        };
                        resolved.push((root, asset, backing));
                    }
                    let mut sources = Vec::new();
                    sources
                        .try_reserve_exact(resolved.len())
                        .map_err(|_| Invalid("grouped audio dependency allocation failed"))?;
                    for (root, asset, backing) in &resolved {
                        let (audio, window_offset) = backing.audio_and_offset();
                        sources.push(crate::audio_transform::GroupSource {
                            root,
                            asset,
                            audio,
                            window_offset,
                        });
                    }
                    (
                        Some(transforms.compile_arrangement_group(clip, &sources)?),
                        None,
                    )
                } else {
                    let source = match cached_source {
                        Some(source) => source,
                        None => {
                            let resolved = resolve_source(asset, project_rate)?;
                            cached_asset = Some((asset_id, asset, false, Some(resolved)));
                            resolved
                        }
                    };
                    if bakes_musical_fade {
                        let (compiled, peaks) = transforms
                            .capture_musical_peaks(musical_peak_limit, || {
                                transforms.compile_clip(snapshot, clip, asset, source)
                            })?;
                        (compiled, Some(peaks))
                    } else {
                        (
                            transforms.compile_clip(snapshot, clip, asset, source)?,
                            None,
                        )
                    }
                };
                let mut materialized = materialized.unwrap_or_default();
                let mut neutral_musical_peaks = std::mem::take(&mut materialized.destination);
                let mut neutral_musical_mean_squares =
                    std::mem::take(&mut materialized.destination_mean_squares);
                let mut neutral_musical_identical_channels =
                    materialized.destination_identical_channels;
                if let Some(compiled) = compiled.as_mut() {
                    if !bakes_musical_fade && musical_peak_candidate(clip) {
                        let summary = transforms.capture_unbaked_musical_peaks(
                            compiled,
                            musical_peak_limit,
                            &mut neutral_peak_budget,
                        );
                        neutral_musical_peaks = summary.peaks;
                        neutral_musical_mean_squares = summary.mean_squares;
                        neutral_musical_identical_channels = summary.identical_channels;
                    }
                    compiled.active = clip.active();
                }
                if let Some(compiled) = &compiled
                    && let Some(audio) = &compiled.audio
                    && (audio.has_custody() || !neutral_musical_peaks.is_empty())
                {
                    let event_source_peaks = materialized.event_source.or_else(|| {
                        clip.audio_edit()
                            .filter(|edit| previews_event_source_peaks(edit))
                            .and_then(|_| transforms.event_source_peaks(audio))
                    });
                    let repeat = crate::PreparedAudioRepeat::from_clip(compiled);
                    let event_source_repeat = event_source_peaks
                        .as_ref()
                        .filter(|source| source.musical_clock().is_some())
                        .and(materialized.event_source_repeat.or(repeat));
                    let event_source_occurrences =
                        materialized.event_source_occurrences.or_else(|| {
                            clip.audio_edit()
                                .filter(|edit| {
                                    (edit.placement.is_some() || edit.content_view.is_some())
                                        && matches!(
                                            edit.domain.clock,
                                            hex_project::AudioDomainClock::Beats(_)
                                        )
                                })
                                .and_then(|_| transforms.event_source_occurrences(audio))
                        });
                    audio_clip_views
                        .try_reserve(1)
                        .map_err(|_| Invalid("audio waveform sidecar allocation failed"))?;
                    audio_clip_views.push(crate::PreparedAudioClipView {
                        clip: clip.id(),
                        audio: audio.clone(),
                        offset: compiled.source_offset as u64,
                        length: compiled.end - compiled.start,
                        sparse: compiled.metadata.as_deref().and_then(|m| m.sparse.clone()),
                        neutral_musical_peaks,
                        neutral_musical_mean_squares,
                        neutral_musical_identical_channels,
                        event_source_peaks,
                        event_source_repeat,
                        event_source_occurrences,
                        event_sources: (clip.has_retained_audio_roots()
                            || clip
                                .audio_edit()
                                .and_then(|edit| edit.domain.events.as_ref())
                                .is_some_and(|events| !events.warp_sources.is_empty()))
                        .then(|| transforms.event_sources(audio))
                        .flatten(),
                        repeat,
                    });
                }
                if let Some(compiled) = compiled {
                    if !compiled.matches_sample_rate(project_rate) {
                        return Err(Invalid(
                            "prepared audio sources must match the project rate",
                        ));
                    }
                    track_has_streamed |= compiled.is_streamed();
                    compiled_clips.push(compiled);
                }
            }
            (compiled_clips, track_has_streamed)
        };
        let input_muted = solo.muted(track_index, track)?;
        let shared_source = track.source_id().filter(|source| {
            snapshot.source_contributors(*source).count() > 1
                || snapshot
                    .native_source(*source)
                    .and_then(|definition| definition.receiver())
                    .and_then(|receiver| snapshot.track(receiver))
                    .is_some_and(hex_project::Track::retained_source_path)
        });
        let muted = if track.receives_source_audio()
            && let Some(source) = shared_source
        {
            (track.muted() && !track.soloed())
                || (any_soloed && !solo.source_selected(snapshot, source)?)
        } else {
            input_muted
        };
        let plays_clips = crate::monitoring_plays_clips(track.input_monitoring());
        let local_content_enabled = (shared_source.is_none() || !input_muted) && plays_clips;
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
        for send in track.sends() {
            let return_index = snapshot
                .return_tracks()
                .iter()
                .position(|candidate| candidate.id() == send.return_track())
                .ok_or(Invalid("send return target is missing during compile"))?;
            let env = match track.send_lane(send.return_track()) {
                Some(lane) => {
                    crate::mixer_envelope::PreparedMixerLane::prepare(lane, snapshot.tempo_map())?
                }
                None => None,
            };
            sends.push(crate::CompiledSend {
                return_index,
                gain: send.gain(),
            });
            send_envelopes.push(env);
        }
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
        let balance_envelope = crate::mixer_envelope::PreparedMixerLane::prepare(
            track.balance_lane(),
            snapshot.tempo_map(),
        )?;
        let mute_envelope = crate::mixer_envelope::PreparedMixerLane::prepare(
            track.mute_lane(),
            snapshot.tempo_map(),
        )?;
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
            .with_instrument_bypass_lane(if is_frozen {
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
                track.gain_lane(),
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
            matrix: effect_plan.fused,
            device_chain: std::sync::Arc::from(effect_plan.device_chain),
            output_meter: Default::default(),
        });
    }
    let main_plan = compile_effect_devices(
        EffectPower::new(snapshot.main_devices())?,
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
        prepare_source_effect_recipes(&project, snapshot, registry, &context, native_input)?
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
    Ok((
        project,
        previews.map(std::mem::take).unwrap_or_default(),
        source_instruments,
    ))
}

/// Independently valid contributor spans share one voice/event owner. Sweep
/// their combined intervals without moving or rewriting canonical clip IDs.
fn validate_shared_arrangement_density(
    snapshot: &hex_project::Project,
    tracks: &[Track],
    sources: &PreparedSourceInstruments,
) -> Result<(), Invalid> {
    for source in snapshot
        .native_sources()
        .iter()
        .filter(|source| source.receiver().is_some())
    {
        if snapshot.source_contributors(source.id()).count() < 2 {
            continue;
        }
        let limits = sources
            .get(&source.instrument().id())
            .and_then(|prepared| prepared.mutable_limits);
        let mut onsets = Vec::new();
        let mut ends = Vec::new();
        let mut events = Vec::new();
        for (canonical, track) in snapshot.tracks().iter().zip(tracks) {
            if canonical.source_id() != Some(source.id()) {
                continue;
            }
            if let Some(instrument) = &track.instrument {
                onsets
                    .try_reserve(instrument.spans.len())
                    .map_err(|_| Invalid("could not reserve shared source onsets"))?;
                ends.try_reserve(instrument.spans.len() * 2)
                    .map_err(|_| Invalid("could not reserve shared source voices"))?;
                events
                    .try_reserve(instrument.spans.len() * 2)
                    .map_err(|_| Invalid("could not reserve shared source events"))?;
                for span in &instrument.spans {
                    onsets.push(span.start);
                    ends.push((span.start, true));
                    ends.push((span.end, false));
                    events.push(span.start);
                    events.push(span.gate_end);
                }
            }
        }
        let max_voices = limits.map_or(
            crate::midi_compile::MAX_SIMULTANEOUS_VOICES_PER_TRACK,
            |limits| limits.max_active_occurrences,
        );
        ends.sort_unstable();
        let mut active = 0usize;
        for (_, starts) in ends {
            if starts {
                active += 1;
            } else {
                active = active.saturating_sub(1);
            }
            if active > max_voices {
                return Err(Invalid(
                    "shared source exceeds its aggregate voice capacity",
                ));
            }
        }
        onsets.sort_unstable();
        validate_shared_windows(&onsets, crate::midi_compile::MAX_ONSETS_PER_WINDOW)?;
        if let Some(limits) = limits {
            events.sort_unstable();
            validate_shared_windows(&events, limits.max_events_per_query)?;
        }
    }
    Ok(())
}
fn validate_shared_windows(frames: &[u64], max: usize) -> Result<(), Invalid> {
    for (index, frame) in frames.iter().enumerate() {
        let end = frame
            .checked_add(crate::midi_compile::RENDER_QUERY_FRAMES)
            .ok_or(Invalid("shared source event window exceeds frame range"))?;
        if frames.partition_point(|frame| *frame < end) - index > max {
            return Err(Invalid(
                "shared source exceeds its aggregate event capacity",
            ));
        }
    }
    Ok(())
}
