//! Control-side derived audio root rendering and waveform-peak sidecar preparation.
use super::*;

impl AudioTransformPreparation {
    #[cfg(test)]
    pub(super) fn prepare_audio(
        &self,
        project: &CanonicalProject,
        edit: &AudioClipEdit,
        asset: &Asset,
        source: &Audio,
    ) -> Result<Audio, Invalid> {
        self.prepare_audio_at_tempo(project.tempo_map(), edit, asset, source)
    }
    #[cfg(test)]
    pub(super) fn prepare_audio_at_tempo(
        &self,
        tempo_map: &hex_project::TempoMap,
        edit: &AudioClipEdit,
        asset: &Asset,
        source: &Audio,
    ) -> Result<Audio, Invalid> {
        self.prepare_audio_at_tempo_with_window(tempo_map, edit, asset, source, 0)
    }

    pub(super) fn prepare_audio_at_tempo_with_window(
        &self,
        tempo_map: &hex_project::TempoMap,
        edit: &AudioClipEdit,
        asset: &Asset,
        source: &Audio,
        window_offset: u64,
    ) -> Result<Audio, Invalid> {
        if self.cancelled() {
            return Err(Invalid("audio preparation cancelled"));
        }
        // This resource is a processing root, not destination output. Only the
        // explicit Outer instance envelope is excluded; Legacy stays baked.
        let processing = processing_root::unfaded_outer_edit(edit, tempo_map)?;
        let edit = processing.as_ref();
        edit.domain
            .fade_clock
            .require_supported()
            .map_err(|error| Invalid(error.0))?;
        let (first, length, _, _) = edit.projected_domain(tempo_map)?;
        let tempo = if edit.reference_start_raw().is_some() {
            Some(self.shared_tempo(edit.processing_tempo(tempo_map))?)
        } else {
            None
        };
        let origin = if edit.reference_start_raw().is_some() {
            let origin = edit.processing_origin()?;
            let clock = edit.processing_tempo(tempo_map);
            // With only the two endpoint markers, no repeats, no events and
            // constant tempo, prepare_map has exactly one segment. Its source
            // positions and attack list depend only on content. The cache key
            // also checks the exact projected frame count and neutral fade.
            let domain = &edit.domain;
            let single_span = clock.points().len() == 1
                && origin >= 0
                && domain.warp_enabled
                && !domain.looping
                && domain.source_phase == 0
                && domain.events.is_none()
                && domain.musical_event_source.is_none()
                && domain.fade.is_neutral()
                && domain.warp.as_ref().is_some_and(|warp| {
                    warp.markers.len() == 2 && warp.markers[1].beat.raw() == domain.clock.length()
                });
            (!single_span && !translation_free_origin(clock, origin)?).then_some(origin)
        } else {
            Some(0)
        };
        if let Some(audio) = self.lookup(source, edit, &tempo, origin, length, asset)? {
            return Ok(audio);
        }
        let bytes = usize::try_from(length)
            .ok()
            .and_then(|length| length.checked_mul(std::mem::size_of::<crate::Frame>()))
            .ok_or(Invalid("derived audio byte count overflow"))?;
        // Bound pending+committed cache ownership BEFORE reserving candidate PCM.
        // These are only cache references: audible/candidate graph owners remain charged.
        let source_bytes = source
            .pcm_capacity_frames()
            .checked_mul(std::mem::size_of::<crate::Frame>())
            .ok_or(Invalid("audio source count overflow"))?;
        let cacheable =
            bytes <= self.cache_limit && source_bytes <= self.source_limit && self.entry_limit > 0;
        if cacheable {
            let mut pending = self
                .pending
                .try_borrow_mut()
                .map_err(|_| Invalid("audio pending cache is already borrowed"))?;
            let mut pending_bytes =
                pending
                    .as_ref()
                    .into_iter()
                    .flatten()
                    .try_fold(0usize, |sum, entry| {
                        sum.checked_add(entry.bytes)
                            .ok_or(Invalid("audio pending byte count overflow"))
                    })?;
            if let Some(entries) = pending.as_mut() {
                while pending_bytes
                    .checked_add(bytes)
                    .is_none_or(|sum| sum > self.cache_limit)
                    || source_charge(entries.iter(), Some(source))? > self.source_limit
                {
                    if entries.is_empty() {
                        return Err(Invalid("audio pending accounting is inconsistent"));
                    }
                    pending_bytes -= entries.remove(0).bytes;
                }
            }
            let mut cache = self
                .cache
                .try_borrow_mut()
                .map_err(|_| Invalid("audio transform cache is already borrowed"))?;
            while cache
                .bytes
                .checked_add(pending_bytes)
                .and_then(|n| n.checked_add(bytes))
                .is_none_or(|sum| sum > self.cache_limit)
                || source_charge(
                    cache
                        .entries
                        .iter()
                        .chain(pending.as_ref().into_iter().flatten()),
                    Some(source),
                )? > self.source_limit
            {
                cache.evict_oldest()?;
            }
        }
        let source_edit = edit
            .domain
            .musical_event_source
            .map(|source| {
                let origin = edit.processing_origin()? + i128::from(source.zero_in_destination);
                let mut root = view::occurrence_edit(edit, origin, self, tempo_map)?;
                root.view_end = source.length.raw();
                let domain = Arc::make_mut(&mut root.domain);
                domain.clock = hex_project::AudioDomainClock::Beats(source.length);
                domain.musical_event_source = None;
                domain.events = None;
                Ok::<_, Invalid>(root)
            })
            .transpose()?;
        let read_root = source_edit.as_ref().unwrap_or(edit);
        let (read_first, read_length) = if source_edit.is_some() {
            let (first, length, _, _) = read_root.projected_domain(tempo_map)?;
            (first, length)
        } else {
            (first, length)
        };
        let domain = &edit.domain;
        let region_start = domain
            .source_offset
            .checked_sub(window_offset)
            .ok_or(Invalid("grouped audio source window does not cover clip"))?;
        if region_start
            .checked_add(domain.source_length)
            .is_none_or(|end| end > source.frames().len() as u64)
        {
            return Err(Invalid("grouped audio source window does not cover clip"));
        }
        let direct_event_source = if edit.domain.events.is_some()
            && !read_root.domain.warp_enabled
            && read_root.domain.pitch_cents == 0
            && read_root.domain.source_gain.is_empty()
            && !read_root.domain.looping
            && read_root.domain.source_phase == 0
            && hex_lattice_contract::is_supported_device_sample_rate(source.sample_rate())
            && read_length > 0
            && read_length <= read_root.domain.source_length
            && read_length <= hex_warp::MAX_OUTPUT_FRAMES as u64
        {
            let start = usize::try_from(region_start)
                .map_err(|_| Invalid("grouped audio source window does not cover clip"))?;
            let len = usize::try_from(read_length)
                .map_err(|_| Invalid("audio event source length overflow"))?;
            let end = start
                .checked_add(len)
                .ok_or(Invalid("grouped audio source window does not cover clip"))?;
            Some(
                source
                    .frames()
                    .get(start..end)
                    .ok_or(Invalid("grouped audio source window does not cover clip"))?,
            )
        } else {
            None
        };
        let reservation = self.reserve_with_eviction(bytes)?;
        let scratch_reservation = if direct_event_source.is_none()
            && let Some(events) = &edit.domain.events
        {
            let has_live_fork = read_root.domain.warp_enabled
                && !events.warp_sources.is_empty()
                && events
                    .events
                    .iter()
                    .any(|event| event.active && event.source != 0);
            let buffers = 1 + usize::from(has_live_fork);
            let scratch_bytes = usize::try_from(read_length)
                .ok()
                .and_then(|length| length.checked_mul(std::mem::size_of::<crate::Frame>()))
                .and_then(|length| length.checked_mul(buffers))
                .ok_or(Invalid("audio event source byte count overflow"))?;
            Some(self.reserve_with_eviction(scratch_bytes)?)
        } else {
            None
        };
        let mut envelope = Vec::new();
        envelope
            .try_reserve_exact(edit.domain.source_gain.len())
            .map_err(|_| Invalid("source envelope allocation failed"))?;
        envelope.extend(edit.domain.source_gain.iter().map(|p| hex_warp::GainPoint {
            source_frame: p.frame,
            gain_q16: p.gain_q16,
        }));
        let mode = render_mode(domain)?;
        let input = hex_warp::Input {
            frames: source.frames(),
            sample_rate: source.sample_rate(),
            region_start,
            region_length: domain.source_length,
            phase: if domain.warp_enabled {
                0
            } else {
                domain.source_phase
            },
            looping: domain.looping,
            envelope: &envelope,
        };
        let render_source = |root: &AudioClipEdit| {
            let (map, attacks) = mapping::prepare_map(root, tempo_map, &self.shutdown)?;
            let request = hex_warp::Request {
                attacks: &attacks,
                input,
                map: &map,
                output_frames: read_length as usize,
                pitch_cents: domain.pitch_cents,
                mode,
            };
            hex_warp::render_with_resampler(&request, render_resampler(domain), &mut || {
                self.cancelled()
            })
            .map(|rendered| rendered.frames)
            .map_err(warp_error)
        };
        let mut owned_source = if direct_event_source.is_none() {
            Some(render_source(read_root)?)
        } else {
            None
        };
        let source_frames = direct_event_source
            .or(owned_source.as_deref())
            .ok_or(Invalid("audio event source unavailable"))?;
        let event_source_peaks = if cacheable && previews_event_source_peaks(edit) {
            let capture = |clock| {
                PreparedEventSourcePeaks::capture(
                    source_frames,
                    clock,
                    preview_peaks::event_source_budget(),
                    || self.cancelled(),
                )
            };
            match read_root.domain.clock {
                hex_project::AudioDomainClock::Frames(_) => capture(None),
                hex_project::AudioDomainClock::Beats(length) => tempo
                    .as_ref()
                    .zip(read_root.processing_origin().ok())
                    .and_then(|(tempo, origin)| {
                        capture(Some(PreparedMusicalEventSourceClock::new(
                            Arc::clone(tempo),
                            origin,
                            read_first,
                            length,
                        )))
                    }),
            }
        } else {
            None
        };
        let mut fork_peaks = if let Some(events) = &edit.domain.events
            && !events.warp_sources.is_empty()
            && read_root.domain.warp_enabled
            && event_source_peaks
                .as_ref()
                .and_then(|peaks| peaks.musical_clock())
                .is_some()
        {
            let count = events
                .warp_sources
                .iter()
                .filter(|fork| {
                    events
                        .events
                        .iter()
                        .any(|event| event.active && event.source == fork.id)
                })
                .count();
            if count > 0
                && u64::try_from(count)
                    .ok()
                    .and_then(|count| count.checked_mul(read_length))
                    .is_some_and(|frames| frames <= hex_project::MAX_AUDIO_DOMAIN_FRAMES)
            {
                PreparedEventSources::admit(count, preview_peaks::event_source_budget())
            } else {
                None
            }
        } else {
            None
        };
        let mut rendered = if edit.domain.events.is_some() {
            if self.cancelled() {
                return Err(Invalid("audio preparation cancelled"));
            }
            events::compose(
                events::EventSource {
                    frames: source_frames,
                    root: read_root,
                    zero_in_destination: edit
                        .domain
                        .musical_event_source
                        .map_or(0, |source| source.zero_in_destination),
                },
                edit,
                tempo_map,
                &self.shutdown,
                |fork| {
                    let mut root = read_root.clone();
                    Arc::make_mut(&mut root.domain)
                        .warp
                        .as_mut()
                        .ok_or(Invalid("event warp source has no original warp"))?
                        .markers = fork.markers.to_vec();
                    let pcm = render_source(&root)?;
                    if let Some(table) = &mut fork_peaks {
                        let clock = event_source_peaks
                            .as_ref()
                            .and_then(|peaks| peaks.musical_clock())
                            .cloned();
                        if let Some(peaks) = PreparedEventSourcePeaks::capture(
                            &pcm,
                            clock,
                            preview_peaks::event_source_budget(),
                            || self.cancelled(),
                        ) {
                            table.push(fork.id, peaks);
                        } else {
                            fork_peaks = None;
                        }
                    }
                    Ok(pcm)
                },
            )?
        } else {
            owned_source
                .take()
                .ok_or(Invalid("audio transform output unavailable"))?
        };
        drop(owned_source);
        drop(scratch_reservation);
        mapping::apply_fade(&mut rendered, 0, edit, tempo_map, &self.shutdown)?;
        let audio = crate::audio_from_derived(source.sample_rate(), rendered, reservation)?;
        self.retain(Entry {
            source: source.clone(),
            key: EntryKey::Root {
                domain: Arc::clone(&edit.domain),
                tempo,
                frames: length,
                origin,
            },
            algorithm_version: hex_warp::ALGORITHM_VERSION,
            conversion: asset.conversion_version(),
            source_rate: asset.source_sample_rate(),
            prepared: audio.clone(),
            event_source_peaks,
            event_source_occurrences: None,
            event_sources: fork_peaks.map(PreparedEventSources::finish),
            musical_outer_peaks: None,
            bytes,
        })?;
        Ok(audio)
    }
}
