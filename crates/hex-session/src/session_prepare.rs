//! Session revision compilation, incremental transitions, media bank snapshots, and audio clip waveforms.
use std::collections::HashMap;

use crate::*;

impl Session {
    /// Compile the current canonical snapshot on a control worker.
    pub fn compile(&self) -> Result<PlaybackProject, SessionError> {
        if self.audio_mode == DocumentAudioMode::VerifiedStreaming {
            return Err(SessionError::Invalid(
                "verified streaming requires protected native pages",
            ));
        }
        Ok(self
            .compile_prepared_revision(None)?
            .arrangement()
            .as_ref()
            .clone())
    }

    /// Compile the current snapshot once for playback and prepared UI summaries.
    pub fn compile_with_midi_preview(
        &self,
    ) -> Result<(PlaybackProject, Arc<hex_engine::MidiArrangementPreview>), SessionError> {
        if self.audio_mode == DocumentAudioMode::VerifiedStreaming {
            return Err(SessionError::Invalid(
                "verified streaming requires protected native pages",
            ));
        }
        let prepared = self.compile_prepared_revision(None)?;
        Ok((
            prepared.arrangement().as_ref().clone(),
            Arc::clone(prepared.midi_preview()),
        ))
    }

    /// Prepare transient recording capability without changing canonical state or history.
    pub fn prepare_gain_recording(
        &self,
        track: hex_project::TrackId,
        previous: Option<&hex_engine::PreparedRevision>,
    ) -> Result<Arc<hex_engine::PreparedRevision>, SessionError> {
        if self.audio_mode == DocumentAudioMode::VerifiedStreaming {
            return Err(SessionError::Invalid(
                "gain recording is unavailable for verified streaming",
            ));
        }
        hex_engine::PreparedRevision::prepare_for_gain_recording_with_audio_transforms(
            self.project(),
            &self.media_bank().resident,
            self.sine_table(),
            previous.map(|prepared| prepared.session().as_ref()),
            track,
            &self.audio_transforms,
        )
        .map(Arc::new)
        .map_err(SessionError::from)
    }

    pub fn compile_prepared_revision(
        &self,
        previous: Option<&hex_engine::PreparedRevision>,
    ) -> Result<Arc<hex_engine::PreparedRevision>, SessionError> {
        Ok(Arc::new(prepare_with_waveforms(
            self.project(),
            &self.media_bank(),
            self.sine_table(),
            previous.map(|artifact| artifact.session().as_ref()),
            &self.audio_transforms,
            &self.audio_clip_waveforms,
        )?))
    }

    pub(crate) fn media_bank(&self) -> MediaBank {
        // Sort borrowed entries before cloning the larger Audio handles into the ordered bank.
        let mut resident = self.media.iter().collect::<Vec<_>>();
        resident.sort_unstable_by_key(|(id, _)| **id);
        MediaBank {
            audio_mode: self.audio_mode,
            epoch: self.semantic_source_epoch,
            device_only: self
                .native_assets
                .ids()
                .filter(|id| !self.media.contains_key(id))
                .collect(),
            resident: resident
                .into_iter()
                .map(|(id, resident)| (*id, resident.audio.clone()))
                .collect(),
            verified: self.verified_sources.clone(),
            group_windows: Arc::clone(&self.group_window_cache),
            shutdown: Arc::clone(&self.shutdown),
        }
    }
}

/// Fast-path trivial mixer, Arrangement MIDI note, and single-chain native effect
/// deltas by reusing the previous `PreparedRevision` and existing `AudioClipWaveform`
/// cache, falling back to full compilation for any structural/audio/routing change.
pub(crate) fn prepare_transition_with_waveforms(
    source: &Project,
    candidate: &Project,
    previous: Option<&hex_engine::PreparedRevision>,
    media: &MediaBank,
    table: Arc<hex_devices::SineTable>,
    transforms: &hex_engine::audio_transform::AudioTransformPreparation,
    retained: &std::cell::RefCell<BTreeMap<hex_project::ClipId, service::AudioClipWaveform>>,
) -> Result<hex_engine::PreparedRevision, hex_engine::Invalid> {
    device_comparison::validate_project(candidate)?;
    if let Some(prev) = previous
        && let Some(incremental) =
            hex_engine::PreparedRevision::try_prepare_incremental(source, candidate, prev)?
    {
        return Ok(incremental);
    }
    prepare_with_waveforms_inner(
        candidate,
        media,
        table,
        previous.map(|artifact| artifact.session().as_ref()),
        transforms,
        retained,
        false,
    )
}

/// All waveform work runs in the same control preparation closure as accepted PCM.
/// Root summaries deduplicate exact retained Audio owners; views never reprocess PCM.
pub(crate) fn prepare_with_waveforms(
    project: &Project,
    media: &MediaBank,
    table: Arc<hex_devices::SineTable>,
    previous: Option<&hex_engine::PreparedSessionInventory>,
    transforms: &hex_engine::audio_transform::AudioTransformPreparation,
    retained: &std::cell::RefCell<BTreeMap<hex_project::ClipId, service::AudioClipWaveform>>,
) -> Result<hex_engine::PreparedRevision, hex_engine::Invalid> {
    prepare_with_waveforms_inner(project, media, table, previous, transforms, retained, true)
}

fn prepare_with_waveforms_inner(
    project: &Project,
    media: &MediaBank,
    table: Arc<hex_devices::SineTable>,
    previous: Option<&hex_engine::PreparedSessionInventory>,
    transforms: &hex_engine::audio_transform::AudioTransformPreparation,
    retained: &std::cell::RefCell<BTreeMap<hex_project::ClipId, service::AudioClipWaveform>>,
    validate_comparisons: bool,
) -> Result<hex_engine::PreparedRevision, hex_engine::Invalid> {
    prepare_with_waveforms_using_options(
        project,
        media,
        transforms,
        retained,
        validate_comparisons,
        || {
            if media.verified.is_empty() {
                hex_engine::PreparedRevision::prepare_with_audio_transforms(
                    project,
                    &media.resident,
                    table,
                    previous,
                    transforms,
                )
            } else {
                media.prepare_with_effects(project, table, previous, None, Some(transforms))
            }
        },
    )
}

pub(crate) fn prepare_with_waveforms_using(
    project: &Project,
    media: &MediaBank,
    transforms: &hex_engine::audio_transform::AudioTransformPreparation,
    retained: &std::cell::RefCell<BTreeMap<hex_project::ClipId, service::AudioClipWaveform>>,
    prepare: impl FnOnce() -> Result<hex_engine::PreparedRevision, hex_engine::Invalid>,
) -> Result<hex_engine::PreparedRevision, hex_engine::Invalid> {
    prepare_with_waveforms_using_options(project, media, transforms, retained, true, prepare)
}

/// Compile an isolated offline bounce revision without cloning or constructing
/// UI display clip waveforms that are discarded immediately after rendering.
pub(crate) fn prepare_for_offline_bounce_using(
    project: &Project,
    media: &MediaBank,
    transforms: &hex_engine::audio_transform::AudioTransformPreparation,
    prepare: impl FnOnce() -> Result<hex_engine::PreparedRevision, hex_engine::Invalid>,
) -> Result<hex_engine::PreparedRevision, hex_engine::Invalid> {
    media.validate_clip_sources(project)?;
    device_comparison::validate_project(project)?;
    let group_windows =
        crate::audio_sources::group_windows::prepare_group_source_windows(project, media)?;
    let run = || transforms.transaction(prepare);
    match group_windows {
        Some(windows) => transforms.with_group_source_windows(windows, run),
        None => run(),
    }
}

pub(crate) fn prepare_with_waveforms_using_options(
    project: &Project,
    media: &MediaBank,
    transforms: &hex_engine::audio_transform::AudioTransformPreparation,
    retained: &std::cell::RefCell<BTreeMap<hex_project::ClipId, service::AudioClipWaveform>>,
    validate_comparisons: bool,
    prepare: impl FnOnce() -> Result<hex_engine::PreparedRevision, hex_engine::Invalid>,
) -> Result<hex_engine::PreparedRevision, hex_engine::Invalid> {
    media.validate_clip_sources(project)?;
    if validate_comparisons {
        device_comparison::validate_project(project)?;
    }
    let mut old = retained
        .try_borrow_mut()
        .map_err(|_| hex_engine::Invalid("audio waveform state is already borrowed"))?;
    let group_windows =
        crate::audio_sources::group_windows::prepare_group_source_windows(project, media)?;
    let run = || {
        transforms.transaction(|| {
            let prepared = prepare()?;
            // Both editors share a single peak budget. Use the already compiled
            // launch bodies, including projects with no Arrangement clips left.
            let views = prepared.arrangement().audio_clip_views().iter().chain(
                prepared
                    .session()
                    .audio_clips()
                    .iter()
                    .filter_map(|cell| cell.placement_view()),
            );
            if views.clone().next().is_none() && media.verified.is_empty() {
                return Ok((prepared, BTreeMap::new()));
            }
            // At most 262144 leaf bins per accepted revision (plus bounded pyramid
            // and per-root metadata). Dense projects receive coarser truthful peaks.
            // Only placed or directed clips can request a separate preview root.
            // Index those once; Project::clip scans every Arrangement track.
            let mut preview_clips = Vec::new();
            let mut pitched = Vec::new();
            for clip in project
                .tracks()
                .iter()
                .flat_map(|track| track.clips())
                .chain(project.session_audio_placements())
            {
                // Direct file pitch streams have no resident prepared clip view.
                // Reuse the verified source summary without decoding the file again.
                if let Some(edit) = clip.audio_edit()
                    && edit.domain.pitch_cents < 0
                    && let Some(source) = media
                        .verified
                        .get(&clip.asset())
                        .and_then(|file| file.cached_waveform())
                    && !project.asset_offline(clip.asset())
                    && crate::audio_sources::plain_pitch_requirement(project, clip).is_some()
                {
                    pitched.try_reserve(1).map_err(|_| {
                        hex_engine::Invalid("pitch waveform index allocation failed")
                    })?;
                    pitched.push((clip, edit, source));
                } else if clip
                    .audio_edit()
                    .is_some_and(|edit| edit.placement.is_some() || edit.content_view.is_some())
                {
                    preview_clips.try_reserve(1).map_err(|_| {
                        hex_engine::Invalid("audio preview clip index allocation failed")
                    })?;
                    preview_clips.push(clip);
                }
            }
            preview_clips.sort_unstable_by_key(|clip| clip.id());
            let preview_clip = |id| {
                preview_clips
                    .binary_search_by_key(&id, |clip| clip.id())
                    .ok()
                    .map(|index| preview_clips[index])
            };
            let preview_roots = views
                .clone()
                .filter(|view| preview_clip(view.clip).is_some())
                .count();
            let repeat_roots = views.clone().filter(|view| view.repeat.is_some()).count();
            let raw_bins = (262_144
                / views
                    .clone()
                    .count()
                    .saturating_add(pitched.len())
                    .saturating_add(preview_roots)
                    .saturating_add(repeat_roots)
                    .max(1))
            .clamp(1, waveform::MAX_BINS);
            // Quantize to a power-of-two tier (65536, 32768, 16384, ..., 1) so
            // adding or duplicating clips within a tier keeps exact bin counts
            // and reuses cached waveforms without rescanning project PCM.
            let requested_bins = 1_usize << raw_bins.ilog2();
            // A repeated view plays a shared root as a loop; its summary is still in
            // outer-clip frames, built from the root without materializing PCM.
            let mut roots: HashMap<(usize, WaveformShape), (Audio, Arc<Waveform>)> = HashMap::new();
            let mut old_by_root: Option<HashMap<(usize, WaveformShape, usize), Arc<Waveform>>> =
                None;
            let mut next = BTreeMap::new();
            for (clip, edit, source) in pitched {
                next.insert(
                    clip.id(),
                    pitched_waveform(clip, edit, source, requested_bins)?,
                );
            }
            let mut musical_tempo = None;
            let mut event_roots: HashMap<usize, EventWaveformRoot> = HashMap::new();
            let mut section_views = HashMap::new();
            let mut source_tables: HashMap<usize, Arc<service::AudioEventSourceWaveforms>> =
                HashMap::new();
            for view in views {
                let event_sources = view.event_sources.as_ref().and_then(|prepared| {
                    event_source_waveforms(
                        prepared,
                        old.get(&view.clip)
                            .and_then(|entry| entry.event_sources.as_ref()),
                        &mut source_tables,
                    )
                });
                if let Some(peaks) = &view.section_peaks {
                    let sources = view
                        .event_sources
                        .as_ref()
                        .ok_or(hex_engine::Invalid("section sources unavailable"))?;
                    let key = Arc::as_ptr(sources);
                    let existing = old
                        .get(&view.clip)
                        .filter(|entry| {
                            entry
                                .event_sources
                                .as_ref()
                                .is_some_and(|table| Arc::ptr_eq(&table.prepared, sources))
                        })
                        .map(|entry| &entry.waveform)
                        .or_else(|| section_views.get(&key));
                    let waveform = if let Some(previous) = existing {
                        Arc::clone(previous)
                    } else {
                        let waveform = prepared_peak_waveform(
                            view.length as usize,
                            &peaks.peaks,
                            &peaks.mean_squares,
                            peaks.identical_channels,
                            None,
                        )
                        .ok_or(hex_engine::Invalid("section waveform preparation failed"))?;
                        with_section_reader(waveform, sources, 0)
                    };
                    section_views.try_reserve(1).map_err(|_| {
                        hex_engine::Invalid("section waveform index allocation failed")
                    })?;
                    section_views.insert(key, Arc::clone(&waveform));
                    next.insert(
                        view.clip,
                        service::AudioClipWaveform {
                            waveform,
                            offset: 0,
                            length: view.length,
                            preview_root: None,
                            neutral_musical: None,
                            event_source: None,
                            event_sources,
                        },
                    );
                    continue;
                }
                if let Some(map) = &view.sparse {
                    let expected_bins = requested_bins.min(map.extent());
                    let waveform = if let Some(existing) = old.get(&view.clip).filter(|entry| {
                        entry.waveform.bins().len() == expected_bins
                            && entry.waveform.shares_sparse_with(&view.audio, map)
                    }) {
                        Arc::clone(&existing.waveform)
                    } else {
                        Arc::new(
                            waveform::summarize_sparse(
                                &view.audio,
                                Arc::clone(map),
                                requested_bins,
                            )
                            .map_err(|_| {
                                hex_engine::Invalid("sparse waveform preparation failed")
                            })?,
                        )
                    };
                    next.insert(
                        view.clip,
                        service::AudioClipWaveform {
                            waveform,
                            offset: view.offset,
                            length: view.length,
                            preview_root: None,
                            neutral_musical: None,
                            event_source: None,
                            event_sources,
                        },
                    );
                    continue;
                }
                let shape: WaveformShape = view
                    .repeat
                    .map(|repeat| {
                        let size = |n: u64| {
                            usize::try_from(n).map_err(|_| {
                                hex_engine::Invalid("repeated waveform exceeds address range")
                            })
                        };
                        Ok::<_, hex_engine::Invalid>((
                            waveform::Repeat {
                                offset: size(view.offset)?,
                                period: size(repeat.period)?,
                                phase: size(repeat.phase)?,
                            },
                            size(view.length)?,
                        ))
                    })
                    .transpose()?;
                let pcm_key = Arc::as_ptr(view.audio.shared_data()) as usize;
                let waveform = if let Some((_, waveform)) = roots
                    .get(&(pcm_key, shape))
                    .filter(|(audio, _)| audio.shares_pcm_with(&view.audio))
                {
                    Arc::clone(waveform)
                } else {
                    // Existing summaries retain exact PCM identity for safe cross-revision reuse.
                    let expected_frames = match shape {
                        None => view.audio.frames().len(),
                        Some((_, frames)) => frames,
                    };
                    let expected_bins = requested_bins.min(expected_frames);
                    let matches_waveform = |waveform: &Arc<Waveform>| {
                        waveform.bins().len() == expected_bins
                            && match shape {
                                None => waveform.shares_audio_with(&view.audio),
                                Some((repeat, frames)) => {
                                    waveform.shares_repeat_with(&view.audio, repeat, frames)
                                }
                            }
                    };
                    let existing = old
                        .get(&view.clip)
                        .map(|entry| &entry.waveform)
                        .filter(|waveform| matches_waveform(waveform))
                        .or_else(|| {
                            let index =
                                old_by_root.get_or_insert_with(|| build_old_waveform_index(&old));
                            index
                                .get(&(pcm_key, shape, expected_bins))
                                .filter(|waveform| matches_waveform(waveform))
                        });
                    let waveform = if let Some(existing) = existing {
                        Arc::clone(existing)
                    } else {
                        let summary = match shape {
                            None => waveform::summarize(&view.audio, requested_bins),
                            Some((repeat, frames)) => waveform::summarize_repeated(
                                &view.audio,
                                repeat,
                                frames,
                                requested_bins,
                            ),
                        };
                        Arc::new(summary.map_err(|_| {
                            hex_engine::Invalid("transformed waveform preparation failed")
                        })?)
                    };
                    roots.try_reserve(1).map_err(|_| {
                        hex_engine::Invalid("audio waveform root index allocation failed")
                    })?;
                    roots.insert(
                        (pcm_key, shape),
                        (view.audio.clone(), Arc::clone(&waveform)),
                    );
                    waveform
                };
                let event_occurrences = view.event_source_occurrences.as_ref();
                let first_occurrence = event_occurrences.and_then(|table| table.reads().first());
                let mut event_peaks = view.event_source_peaks.clone();
                let preview_root = if let Some(clip) = preview_clip(view.clip) {
                    transforms
                        .preview_root_with_sources(project, clip.id(), |asset| {
                            media.resident.get(&asset)
                        })?
                        .map(|root| {
                            if view.event_source_repeat.is_none()
                                && root.event_source_peaks.is_some()
                            {
                                event_peaks = root.event_source_peaks;
                            }
                            // A placement-only change can leave a large preview
                            // root byte-for-byte identical even when it differs
                            // from the outer clip waveform. Keep its exact peaks.
                            let expected_root_bins = requested_bins.min(root.audio.frames().len());
                            let root_ptr = Arc::as_ptr(root.audio.shared_data()) as usize;
                            let waveform = if let Some((_, waveform)) = roots
                                .get(&(root_ptr, None))
                                .filter(|(audio, _)| audio.shares_pcm_with(&root.audio))
                            {
                                Arc::clone(waveform)
                            } else {
                                let waveform = old
                                    .get(&view.clip)
                                    .and_then(|entry| entry.preview_root.as_ref())
                                    .map(|previous| &previous.waveform)
                                    .filter(|previous| {
                                        previous.bins().len() == expected_root_bins
                                            && previous.shares_audio_with(&root.audio)
                                    })
                                    .or_else(|| {
                                        let index = old_by_root
                                            .get_or_insert_with(|| build_old_waveform_index(&old));
                                        index.get(&(root_ptr, None, expected_root_bins)).filter(
                                            |previous| {
                                                previous.bins().len() == expected_root_bins
                                                    && previous.shares_audio_with(&root.audio)
                                            },
                                        )
                                    })
                                    .cloned()
                                    .map(Ok)
                                    .unwrap_or_else(|| {
                                        waveform::summarize(&root.audio, requested_bins)
                                            .map(Arc::new)
                                            .map_err(|_| {
                                                hex_engine::Invalid(
                                                    "audio preview root summary failed",
                                                )
                                            })
                                    })?;
                                roots.try_reserve(1).map_err(|_| {
                                    hex_engine::Invalid(
                                        "audio waveform root index allocation failed",
                                    )
                                })?;
                                roots.insert(
                                    (root_ptr, None),
                                    (root.audio.clone(), Arc::clone(&waveform)),
                                );
                                waveform
                            };
                            Ok::<_, hex_engine::Invalid>(service::AudioPreviewWaveform {
                                waveform,
                                origin: root.origin,
                            })
                        })
                        .transpose()?
                } else {
                    None
                };
                let neutral_musical = musical_waveform(
                    view,
                    old.get(&view.clip),
                    project.tempo_map(),
                    &mut musical_tempo,
                );
                let previous_event = old
                    .get(&view.clip)
                    .and_then(|entry| entry.event_source.as_ref());
                let event_source = event_peaks
                    .or_else(|| first_occurrence.map(|read| Arc::clone(&read.source)))
                    .and_then(|peaks| {
                        let first_matches =
                            first_occurrence.is_some_and(|read| Arc::ptr_eq(&read.source, &peaks));
                        let mut source = event_source_waveform(
                            peaks,
                            view.event_source_repeat,
                            previous_event.map(|entry| &entry.waveform),
                            &mut event_roots,
                        )?;
                        source.occurrences = event_occurrences.and_then(|table| {
                            event_occurrence_waveforms(
                                table,
                                first_matches.then_some(&source.waveform),
                                previous_event.and_then(|event| event.occurrences.as_ref()),
                            )
                        });
                        Some(source)
                    });
                next.insert(
                    view.clip,
                    service::AudioClipWaveform {
                        waveform,
                        offset: if shape.is_some() { 0 } else { view.offset },
                        length: view.length,
                        preview_root,
                        neutral_musical,
                        event_source,
                        event_sources,
                    },
                );
            }
            Ok((prepared, next))
        })
    };
    let (prepared, next) = match group_windows {
        Some(windows) => transforms.with_group_source_windows(windows, run),
        None => run(),
    }?;
    *old = next;
    Ok(prepared)
}

type WaveformShape = Option<(waveform::Repeat, usize)>;

fn build_old_waveform_index(
    old: &BTreeMap<hex_project::ClipId, service::AudioClipWaveform>,
) -> HashMap<(usize, WaveformShape, usize), Arc<Waveform>> {
    let mut map = HashMap::new();
    let capacity = old.len().saturating_mul(2);
    if map.try_reserve(capacity).is_err() {
        return map;
    }
    let mut insert = |waveform: &Arc<Waveform>| {
        if waveform.is_sparse() {
            return;
        }
        let Some(ptr) = waveform.retained_pcm_identity() else {
            return;
        };
        let shape = waveform.repeat().map(|r| (r, waveform.source_frames()));
        map.entry((ptr, shape, waveform.bins().len()))
            .or_insert_with(|| Arc::clone(waveform));
    };
    for entry in old.values() {
        insert(&entry.waveform);
        if let Some(preview_root) = &entry.preview_root {
            insert(&preview_root.waveform);
        }
    }
    map
}

fn musical_waveform(
    view: &hex_engine::PreparedAudioClipView,
    previous: Option<&service::AudioClipWaveform>,
    tempo: &hex_project::TempoMap,
    shared_tempo: &mut Option<Arc<hex_project::TempoMap>>,
) -> Option<service::AudioMusicalWaveform> {
    let peaks = &view.neutral_musical_peaks;
    if peaks.is_empty() {
        return None;
    }
    let length = usize::try_from(view.length).ok()?;
    let previous = previous.and_then(|entry| entry.neutral_musical.as_ref());
    let waveform = prepared_peak_waveform(
        length,
        peaks,
        &view.neutral_musical_mean_squares,
        view.neutral_musical_identical_channels,
        previous.map(|previous| &previous.waveform),
    )?;
    let tempo = shared_tempo.get_or_insert_with(|| {
        previous
            .filter(|previous| previous.tempo.as_ref() == tempo)
            .map_or_else(
                || Arc::new(tempo.clone()),
                |previous| Arc::clone(&previous.tempo),
            )
    });
    Some(service::AudioMusicalWaveform {
        waveform,
        tempo: Arc::clone(tempo),
    })
}

type EventWaveformRoot = (
    Arc<hex_engine::audio_transform::PreparedEventSourcePeaks>,
    Arc<Waveform>,
);

fn event_source_waveform(
    source: Arc<hex_engine::audio_transform::PreparedEventSourcePeaks>,
    repeat: Option<hex_engine::PreparedAudioRepeat>,
    previous: Option<&Arc<Waveform>>,
    roots: &mut HashMap<usize, EventWaveformRoot>,
) -> Option<service::AudioEventSourceWaveform> {
    let musical_clock = source.musical_clock().cloned();
    let ptr = Arc::as_ptr(&source) as usize;
    let waveform = if let Some((_, waveform)) = roots
        .get(&ptr)
        .filter(|(other, _)| Arc::ptr_eq(other, &source))
    {
        Arc::clone(waveform)
    } else {
        let waveform = prepared_peak_waveform(
            source.source_frames(),
            source.bins(),
            source.mean_squares(),
            source.identical_channels(),
            previous,
        )?;
        roots.try_reserve(1).ok()?;
        roots.insert(ptr, (source, Arc::clone(&waveform)));
        waveform
    };
    Some(service::AudioEventSourceWaveform {
        waveform,
        musical_clock,
        repeat,
        occurrences: None,
    })
}

fn event_occurrence_waveforms(
    prepared: &Arc<hex_engine::audio_transform::PreparedEventOccurrences>,
    first_waveform: Option<&Arc<Waveform>>,
    previous: Option<&Arc<service::AudioEventOccurrenceWaveforms>>,
) -> Option<Arc<service::AudioEventOccurrenceWaveforms>> {
    if let Some(previous) = previous.filter(|old| Arc::ptr_eq(prepared, &old.prepared)) {
        return Some(Arc::clone(previous));
    }
    let mut waveforms = Vec::new();
    waveforms.try_reserve_exact(prepared.reads().len()).ok()?;
    for (index, read) in prepared.reads().iter().enumerate() {
        if let Some(first) = first_waveform.filter(|_| index == 0) {
            waveforms.push(Arc::clone(first));
        } else {
            waveforms.push(prepared_peak_waveform(
                read.source.source_frames(),
                read.source.bins(),
                read.source.mean_squares(),
                read.source.identical_channels(),
                previous.and_then(|old| old.waveform(index)),
            )?);
        }
    }
    Some(Arc::new(service::AudioEventOccurrenceWaveforms {
        prepared: Arc::clone(prepared),
        waveforms,
    }))
}

#[derive(Debug)]
struct SectionReader {
    sources: Arc<hex_engine::audio_transform::PreparedEventSources>,
    offset: usize,
}
impl hex_media::waveform::WaveformReader for SectionReader {
    fn frame(&self, index: usize) -> Option<[f32; 2]> {
        self.sources.section_frame(self.offset.checked_add(index)?)
    }
}
fn with_section_reader(
    waveform: Arc<Waveform>,
    sources: &Arc<hex_engine::audio_transform::PreparedEventSources>,
    offset: usize,
) -> Arc<Waveform> {
    Arc::new(
        Arc::unwrap_or_clone(waveform).with_reader(Arc::new(SectionReader {
            sources: Arc::clone(sources),
            offset,
        })),
    )
}

fn event_source_waveforms(
    prepared: &Arc<hex_engine::audio_transform::PreparedEventSources>,
    previous: Option<&Arc<service::AudioEventSourceWaveforms>>,
    shared: &mut HashMap<usize, Arc<service::AudioEventSourceWaveforms>>,
) -> Option<Arc<service::AudioEventSourceWaveforms>> {
    let ptr = Arc::as_ptr(prepared) as usize;
    if let Some(entry) = shared
        .get(&ptr)
        .filter(|entry| Arc::ptr_eq(prepared, &entry.prepared))
    {
        return Some(Arc::clone(entry));
    }
    shared.try_reserve(1).ok()?;
    let entry = if let Some(entry) = previous.filter(|entry| Arc::ptr_eq(prepared, &entry.prepared))
    {
        Arc::clone(entry)
    } else {
        let mut waveforms = Vec::new();
        waveforms.try_reserve_exact(prepared.sources().len()).ok()?;
        for (id, source) in prepared.sources() {
            let waveform = prepared_peak_waveform(
                source.source_frames(),
                source.bins(),
                source.mean_squares(),
                source.identical_channels(),
                previous
                    .filter(|_| source.section_offset.is_none())
                    .and_then(|entry| entry.waveform(*id)),
            )?;
            waveforms.push(match source.section_offset {
                Some(offset) => with_section_reader(waveform, prepared, offset),
                None => waveform,
            });
        }
        Arc::new(service::AudioEventSourceWaveforms {
            prepared: Arc::clone(prepared),
            waveforms,
        })
    };
    shared.insert(ptr, Arc::clone(&entry));
    Some(entry)
}

pub(crate) fn prepared_peak_waveform(
    length: usize,
    peaks: &[hex_engine::PreparedAudioPeak],
    mean_squares: &[hex_engine::Frame],
    identical_channels: bool,
    previous: Option<&Arc<Waveform>>,
) -> Option<Arc<Waveform>> {
    let as_peaks = |peak: &hex_engine::PreparedAudioPeak| {
        std::array::from_fn(|channel| CachedPeak {
            min: peak.min[channel],
            max: peak.max[channel],
        })
    };
    let has_rms = mean_squares.len() == peaks.len();
    if let Some(previous) = previous.filter(|previous| {
        !previous.has_reader()
            && previous.source_frames() == length
            && previous.has_identical_channels() == identical_channels
            && previous.rms_for_frames(0, length).is_some() == has_rms
            && previous
                .bins()
                .iter()
                .copied()
                .eq(peaks.iter().map(as_peaks))
    }) {
        return Some(Arc::clone(previous));
    }
    let mut bins = Vec::new();
    bins.try_reserve_exact(peaks.len()).ok()?;
    bins.extend(peaks.iter().map(as_peaks));
    let mut waveform = if has_rms {
        let mut rms = Vec::new();
        rms.try_reserve_exact(mean_squares.len()).ok()?;
        rms.extend_from_slice(mean_squares);
        Waveform::from_peaks_and_mean_squares(length, bins, rms).ok()?
    } else {
        Waveform::from_peaks(length, bins).ok()?
    };
    if identical_channels {
        waveform = waveform.with_identical_channels().ok()?;
    }
    Some(Arc::new(waveform))
}

pub(crate) fn tuning_prepared_transition(
    prepared: hex_engine::PreparedRevision,
    source: &Project,
    candidate: &Project,
    previous: Option<&hex_engine::PreparedRevision>,
) -> Result<hex_engine::PreparedRevision, hex_engine::Invalid> {
    if source.tuning() != candidate.tuning()
        && source.same_except_tuning(candidate)
        && let Some(previous) = previous
    {
        prepared.with_tuning_continuation_from(candidate, source, previous)
    } else {
        Ok(prepared)
    }
}

/// Map the full source summary to the slower playback clock. The Arrangement
/// reads only the gate, while the event editor can inspect the complete tail.
fn pitched_waveform(
    clip: &hex_project::Clip,
    edit: &hex_project::AudioClipEdit,
    source: &Waveform,
    requested_bins: usize,
) -> Result<service::AudioClipWaveform, hex_engine::Invalid> {
    let invalid = || hex_engine::Invalid("invalid pitched waveform extent");
    let frames = usize::try_from(edit.unwarped_source_frames()).map_err(|_| invalid())?;
    let count = requested_bins.min(source.bins().len());
    let mut peaks = Vec::new();
    peaks
        .try_reserve_exact(count)
        .map_err(|_| hex_engine::Invalid("pitch waveform allocation failed"))?;
    let original = source.source_frames();
    if let Some(grouped) = source.evenly_grouped_peaks(count)
        && (count == source.bins().len() || original.is_multiple_of(source.bins().len()))
    {
        peaks.extend_from_slice(grouped);
    } else {
        // The summary grid gives one extra frame to each leading remainder bin.
        let boundary = |i: usize| i * (original / count) + i.min(original % count);
        for i in 0..count {
            peaks.push(
                source
                    .peaks_for_frames(boundary(i), boundary(i + 1))
                    .ok_or_else(invalid)?,
            );
        }
    }
    let mut waveform =
        Waveform::from_preview_peaks(original, frames, peaks).map_err(|_| invalid())?;
    if source.has_identical_channels() {
        waveform = waveform.with_identical_channels().map_err(|_| invalid())?;
    }
    let waveform = Arc::new(waveform);
    Ok(service::AudioClipWaveform {
        preview_root: edit.placement.map(|_| service::AudioPreviewWaveform {
            waveform: Arc::clone(&waveform),
            origin: 0,
        }),
        event_source: Some(service::AudioEventSourceWaveform {
            waveform: Arc::clone(&waveform),
            musical_clock: None,
            repeat: None,
            occurrences: None,
        }),
        waveform,
        offset: 0,
        length: clip.duration(),
        neutral_musical: None,
        event_sources: None,
    })
}
