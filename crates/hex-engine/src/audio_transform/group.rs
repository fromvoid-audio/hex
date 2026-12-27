//! Control-owned multi-source event composition. Each retained source is prepared
//! with its captured tempo and rendered through the existing finite clip law.
//! All metadata/work admission precedes PCM allocation; no callback work or files.
use super::*;
use std::sync::Weak;
mod source_programs;
use hex_project::{AudioDomainClock, AudioViewProjection, MAX_AUDIO_DOMAIN_FRAMES};
use source_programs::source_programs;

pub(crate) struct GroupSource<'a> {
    pub root: &'a hex_project::RetainedAudioRoot,
    pub asset: &'a Asset,
    pub audio: &'a Audio,
    pub window_offset: u64,
}

/// Semantic preparation, native storage quotes and native construction must
/// enumerate exactly the same placements. Retained IDs are never live clip IDs.
pub(crate) fn arrangement_parts<'a>(
    track: &'a hex_project::Track,
    tempo: &'a hex_project::TempoMap,
) -> impl Iterator<
    Item = (
        &'a hex_project::Clip,
        &'a hex_project::Clip,
        &'a hex_project::TempoMap,
        u64,
    ),
> {
    track.clips().iter().flat_map(move |parent| {
        let sections = parent.audio_section_placements();
        sections
            .is_none()
            .then_some((parent, parent, tempo, parent.start()))
            .into_iter()
            .chain(
                sections
                    .into_iter()
                    .flatten()
                    .map(move |(start, part)| (parent, &part.clip, part.tempo.as_ref(), start)),
            )
    })
}

/// Shared selection law for semantic compilation and native storage quoting.
pub(crate) fn sparse_group_plan(
    clip: &hex_project::Clip,
) -> Result<Option<(u64, usize, usize)>, Invalid> {
    let Some(edit) = clip.audio_edit() else {
        return Ok(None);
    };
    if edit.placement.is_some() || edit.content_view.is_some() {
        return Ok(None);
    }
    let Some(events) = &edit.domain.events else {
        return Ok(None);
    };
    let Some(anchor) = events.sources.first() else {
        return Ok(None);
    };
    let extent = edit.domain.clock.length();
    events.validate(extent)?;
    let Some((frames, spans)) = crate::sparse_audio::packing_size(extent, &events.events)? else {
        return Ok(None);
    };
    let projection = AudioViewProjection::new(clip, &anchor.tempo)?;
    if projection.occurrence_count() != 1 {
        return Ok(None);
    }
    let occurrence = projection.occurrence(0)?;
    Ok((occurrence.destination_start == clip.start()
        && occurrence.root_end.checked_sub(occurrence.root_start) == Some(clip.duration()))
    .then_some((occurrence.root_start, frames, spans)))
}

// A live revision owns both products. This index never prolongs PCM or peak
// reservations. The immutable domain fixes section IDs, child edits, fades,
// clocks and relative placements. Parent activation, repeat extent and the
// resolved PCM window can still change independently.
pub(super) struct SectionPreview {
    domain: Weak<hex_project::AudioClipDomain>,
    duration: u64,
    sources: Weak<PreparedEventSources>,
    peaks: Weak<PeakSummary>,
}

impl SectionPreview {
    fn lookup(
        &self,
        parent: &hex_project::Clip,
        clips: &[Clip],
    ) -> Option<(Arc<PreparedEventSources>, Arc<PeakSummary>)> {
        if self.duration != parent.duration()
            || self.domain.as_ptr() != Arc::as_ptr(&parent.audio_edit()?.domain)
        {
            return None;
        }
        let sources = self.sources.upgrade()?;
        if sources.sections.len() != clips.len() {
            return None;
        }
        for (old, new) in sources.sections.iter().zip(clips) {
            if old.active != new.active
                || old.source_offset != new.source_offset
                || old.source_length != new.source_length
                || !old.audio.as_ref()?.shares_pcm_with(new.audio.as_ref()?)
            {
                return None;
            }
        }
        Some((sources, self.peaks.upgrade()?))
    }
}

impl AudioTransformPreparation {
    /// Reuse the bounded group summary budget without materializing group PCM.
    /// Divide the summary budget across authored sections. Retain the shared
    /// playback reads for sample detail at any distance from the first pass.
    pub(crate) fn section_preview(
        &self,
        parent: &hex_project::Clip,
        clips: &[Clip],
    ) -> Option<crate::PreparedAudioClipView> {
        let sections = parent.audio_sections()?;
        if self.entry_limit == 0
            || sections.len() != clips.len()
            || clips.iter().any(|clip| clip.audio.is_none())
        {
            return None;
        }
        if self.cancelled() {
            return None;
        }
        let cached = self
            .section_previews
            .borrow()
            .iter()
            .rev()
            .find_map(|entry| entry.lookup(parent, clips));
        let (table, summary) = match cached {
            Some(pair) => pair,
            None => {
                let (table, summary) = self.build_section_preview(parent, sections, clips)?;
                let mut entries = self.section_previews.borrow_mut();
                if entries.len() >= self.entry_limit {
                    entries.pop_front();
                }
                if entries.try_reserve(1).is_ok() {
                    entries.push_back(SectionPreview {
                        domain: Arc::downgrade(&parent.audio_edit()?.domain),
                        duration: parent.duration(),
                        sources: Arc::downgrade(&table),
                        peaks: Arc::downgrade(&summary),
                    });
                }
                (table, summary)
            }
        };
        Some(crate::PreparedAudioClipView {
            clip: parent.id(),
            audio: clips.first()?.audio.clone()?,
            offset: 0,
            length: parent.duration(),
            section_peaks: Some(summary),
            repeat: None,
            sparse: None,
            neutral_musical_peaks: Vec::new(),
            neutral_musical_mean_squares: Vec::new(),
            neutral_musical_identical_channels: false,
            event_source_peaks: None,
            event_source_repeat: None,
            event_source_occurrences: None,
            event_sources: Some(table),
        })
    }

    fn build_section_preview(
        &self,
        parent: &hex_project::Clip,
        sections: &[hex_project::RetainedAudioRoot],
        clips: &[Clip],
    ) -> Option<(Arc<PreparedEventSources>, Arc<PeakSummary>)> {
        let budget = preview_peaks::event_source_budget();
        let storage = std::mem::size_of_val(clips).checked_add(
            clips
                .iter()
                .filter(|c| c.metadata.is_some())
                .count()
                .checked_mul(std::mem::size_of::<crate::clip::ClipMetadata>())?,
        )?;
        let mut table = PreparedEventSources::admit_with_storage(sections.len(), budget, storage)?;
        let frames = usize::try_from(parent.duration()).ok()?;
        let period = parent.audio_edit()?.domain.clock.length();
        let limit = if frames as u64 > MAX_AUDIO_DOMAIN_FRAMES {
            8192
        } else {
            MAX_PREPARED_PEAK_BINS
        };
        table.sections.try_reserve_exact(clips.len()).ok()?;
        table.sections.extend_from_slice(clips);
        let mut offset = 0usize;
        for (root, compiled) in sections.iter().zip(clips) {
            let length = usize::try_from(root.clip.duration()).ok()?;
            let bins = ((length as u128 * limit as u128).div_ceil(period as u128) as usize).max(1);
            let peaks = PreparedEventSourcePeaks::capture_bins(
                length,
                bins,
                Some(offset),
                None,
                budget,
                |i| child_sample(compiled, i as u64).ok(),
                || self.cancelled(),
            )?;
            table.push(root.id, peaks);
            offset = offset.checked_add(length)?;
        }
        let summary = preview_peaks::PeakBins::summarize(
            frames,
            frames.min(limit),
            true,
            |i| table.section_frame(i),
            || self.cancelled(),
        )?;
        Some((table.finish(), Arc::new(summary)))
    }

    /// Arrangement playback and worker peaks share the sparse frame law.
    pub(crate) fn compile_arrangement_group(
        &self,
        clip: &hex_project::Clip,
        sources: &[GroupSource<'_>],
    ) -> Result<Clip, Invalid> {
        self.compile_group_playback(clip, sources, true, None)
    }

    fn compile_group_playback(
        &self,
        clip: &hex_project::Clip,
        sources: &[GroupSource<'_>],
        sparse: bool,
        shared_root: Option<Audio>,
    ) -> Result<Clip, Invalid> {
        let edit = clip
            .audio_edit()
            .ok_or(Invalid("grouped audio edit missing"))?;
        let fade = clip
            .projected_outer_fade(group_tempo(edit)?)?
            .map(|projection| projection.frame_playback_envelope())
            .transpose()?;
        self.compile_group_with_outer_fade(clip, sources, edit, fade, sparse, shared_root)
    }

    /// The group instance fade belongs to destination playback. Even sparse
    /// output keeps its occupied-source packing and the original child fades.
    pub(super) fn compile_group_with_outer_fade(
        &self,
        clip: &hex_project::Clip,
        sources: &[GroupSource<'_>],
        edit: &AudioClipEdit,
        fade: Option<hex_project::ClipFade>,
        sparse: bool,
        shared_root: Option<Audio>,
    ) -> Result<Clip, Invalid> {
        if fade.is_some() != (edit.domain.fade_clock == hex_project::AudioClipFadeClock::Outer) {
            return Err(Invalid("grouped fade differs from its processing clock"));
        }
        let tempo = group_tempo(edit)?;
        let processing = super::processing_root::unfaded_outer_edit(edit, tempo)?;
        let edit = processing.as_ref();
        let finish = |compiled: Clip| match fade {
            Some(fade) => compiled.with_fade(fade),
            None => Ok(compiled),
        };
        if sparse
            && let Some((offset, _, _)) = sparse_group_plan(clip)?
            && let Some(events) = &edit.domain.events
            && let Some(layout) =
                crate::sparse_audio::for_events(edit.domain.clock.length(), &events.events)?
        {
            let audio = self.prepare_group_audio(clip, sources, edit, true, Some(&layout))?;
            return Clip::sparse_region(
                audio,
                Arc::new(layout),
                clip.start(),
                clip.duration(),
                offset,
            )
            .and_then(|compiled| finish(compiled.with_gain(clip.gain())));
        }
        // A loop-shaped frame placement plays the shared composite root, so
        // split or duplicated copies of the group add no outer PCM.
        if let Some(plan) = super::view::shared_loop_plan(clip, tempo)? {
            let root = match shared_root {
                Some(root) => root,
                None => self.prepare_group_audio(clip, sources, edit, true, None)?,
            };
            return plan.attach(root, clip).and_then(finish);
        }
        let audio = self.prepare_group_audio(clip, sources, edit, false, None)?;
        super::view::placed_clip(audio, clip).and_then(finish)
    }

    /// The full composite processing domain, before finite crop/repeat and
    /// outer clip gain. Preview and playback share this exact composition law.
    pub(super) fn prepare_group_root(
        &self,
        clip: &hex_project::Clip,
        sources: &[GroupSource<'_>],
    ) -> Result<Audio, Invalid> {
        let edit = clip
            .audio_edit()
            .ok_or(Invalid("grouped audio edit missing"))?;
        let processing = super::processing_root::unfaded_outer_edit(edit, group_tempo(edit)?)?;
        self.prepare_group_audio(clip, sources, processing.as_ref(), true, None)
    }

    fn prepare_group_audio(
        &self,
        clip: &hex_project::Clip,
        sources: &[GroupSource<'_>],
        edit: &AudioClipEdit,
        root_only: bool,
        packing: Option<&crate::SparseFrameMap>,
    ) -> Result<Audio, Invalid> {
        if self.cancelled() {
            return Err(Invalid("audio preparation cancelled"));
        }
        let events = edit
            .domain
            .events
            .as_ref()
            .ok_or(Invalid("grouped audio events missing"))?;
        events.validate(edit.domain.clock.length())?;
        if !matches!(edit.domain.clock, AudioDomainClock::Frames(_))
            || edit.domain.warp_enabled
            || edit.domain.pitch_cents != 0
            || sources.is_empty()
            || events.events.iter().any(|event| event.source == 0)
        {
            return Err(Invalid(
                "grouped audio supports frame edits, fades, gain and finite placement; outer source processing is unsupported",
            ));
        }
        // A grouped root is frozen in frames, so tempo only serves the finite
        // placement projection. Its frame clock is independent of this map.
        let first_root = events
            .sources
            .first()
            .ok_or(Invalid("grouped audio source missing"))?;
        let anchor = sources
            .iter()
            .find(|source| std::ptr::eq(source.root, first_root))
            .ok_or(Invalid("grouped audio dependency missing"))?;
        let tempo = &anchor.root.tempo;
        let projection = AudioViewProjection::new(clip, tempo)?;
        if !root_only
            && ((packing.is_none() && clip.duration() > MAX_AUDIO_DOMAIN_FRAMES)
                || projection.occurrence_count() > 8_192)
        {
            return Err(Invalid("grouped audio exceeds bounded placement work"));
        }
        // A single forward occurrence can be copied from its exact root
        // interval. Root previews, directed views and multiple occurrences
        // still use the complete root.
        let root_window =
            if !root_only && edit.content_view.is_none() && projection.occurrence_count() == 1 {
                let occurrence = projection.occurrence(0)?;
                occurrence.root_start..occurrence.root_end
            } else {
                0..edit.domain.clock.length()
            };
        let root_length = packing.map_or(root_window.end - root_window.start, |map| {
            map.packed_len() as u64
        });
        let programs = source_programs(&events.sources, sources)?;
        let work = source_programs::admit_work(&programs, root_length)?;
        if !root_only {
            for index in 0..projection.occurrence_count() {
                if self.cancelled() {
                    return Err(Invalid("audio preparation cancelled"));
                }
                let occurrence = projection.occurrence(index)?;
                if edit.content_view.is_some() {
                    // Directed occurrences address the retained forward base.
                    // Their destination is resolved by copy_frame_content after
                    // reflection and crop, outside this base-frame clock.
                    super::view::validate_copy_lengths(occurrence)?;
                    if occurrence.root_frame_length != edit.domain.clock.length()
                        || occurrence.root_end > occurrence.root_frame_length
                    {
                        return Err(Invalid("directed grouped read exceeds its root"));
                    }
                } else {
                    super::view::validate_copy(clip, occurrence)?;
                }
            }
        }
        // The existing key matcher checks the anchor source. Every remaining
        // source's immutable PCM and conversion identity participates explicitly.
        // Group output is frozen in frames; translating its destination does
        // not change the captured source program or require another PCM copy.
        if let Some(audio) = self.lookup_key(anchor.audio, anchor.asset, |key| {
            matches!(key, EntryKey::Group { root_only: old_root_only, sparse, edit: old, duration, sources: old_sources }
                if *old_root_only == root_only && *sparse == packing.is_some() && same_group_program(old, edit, root_only)
                && (root_only || *duration == clip.duration())
                && old_sources.len() == sources.len()
                && old_sources.iter().zip(sources).all(|((pcm, offset, conversion, rate), source)|
                    pcm.shares_pcm_with(source.audio)
                    && *offset == source.window_offset
                    && pcm.sample_rate() == source.audio.sample_rate()
                    && *conversion == source.asset.conversion_version()
                    && *rate == source.asset.source_sample_rate()))
        })? { return Ok(audio); }
        let bytes_for = |length: u64| {
            usize::try_from(length)
                .ok()
                .and_then(|length| length.checked_mul(std::mem::size_of::<crate::Frame>()))
                .ok_or(Invalid("grouped audio byte count overflow"))
        };
        let root_bytes = bytes_for(root_length)?;
        let prepared_bytes = if root_only {
            root_bytes
        } else {
            bytes_for(clip.duration())?
        };
        // Child display reads share the preparation work ceiling and the
        // separate peak budget. A refusal abandons this optional table.
        let peak_budget = preview_peaks::event_source_budget();
        let mut event_sources = if self.entry_limit > 0
            && prepared_bytes <= self.cache_limit
            && programs
                .iter()
                .try_fold(work, |used, program| {
                    used.checked_add(program.source.root.clip.duration())
                        .filter(|total| *total <= MAX_AUDIO_DOMAIN_FRAMES)
                })
                .is_some()
        {
            PreparedEventSources::admit(events.sources.len(), peak_budget)
        } else {
            None
        };
        let root_charge = self.reserve_with_eviction(root_bytes)?;
        let output_reservation = if root_only {
            None
        } else {
            Some(self.reserve_with_eviction(prepared_bytes)?)
        };
        let mut root_pcm = Vec::new();
        root_pcm
            .try_reserve_exact(root_bytes / std::mem::size_of::<crate::Frame>())
            .map_err(|_| Invalid("grouped audio allocation failed"))?;
        root_pcm.resize(root_bytes / std::mem::size_of::<crate::Frame>(), [0.0; 2]);
        let envelope = if edit.domain.source_gain.is_empty() {
            None
        } else {
            let length = edit.domain.clock.length();
            let mut points = Vec::new();
            points
                .try_reserve_exact(edit.domain.source_gain.len())
                .map_err(|_| Invalid("group envelope allocation failed"))?;
            points.extend(
                edit.domain
                    .source_gain
                    .iter()
                    .map(|point| hex_warp::GainPoint {
                        source_frame: point.frame,
                        gain_q16: point.gain_q16,
                    }),
            );
            Some(
                hex_warp::SourceRegion::new(length, 0, length, 0, false, points)
                    .map_err(warp_error)?,
            )
        };
        let mut previous_root = None;
        let mut programs = programs.into_iter().peekable();
        while let Some(program) = programs.next() {
            if self.cancelled() {
                return Err(Invalid("audio preparation cancelled"));
            }
            let source = program.source;
            let root = source.root;
            let compiled = if root.clip.has_retained_audio_roots() {
                let compiled = self.compile_group_playback(
                    &root.clip,
                    program.descendants,
                    false,
                    previous_root.take(),
                )?;
                if programs.peek().is_some_and(|next| next.reuse_previous) {
                    previous_root = Some(
                        compiled
                            .audio
                            .clone()
                            .ok_or(Invalid("nested group root missing"))?,
                    );
                }
                Some(compiled)
            } else {
                self.compile_group_leaf_clip(
                    &root.tempo,
                    &root.clip,
                    source.asset,
                    source.audio,
                    source.window_offset,
                )?
            };
            let direct = compiled.as_ref().and_then(plain_child_frames);
            if let Some(table) = &mut event_sources {
                let peaks = usize::try_from(root.clip.duration())
                    .ok()
                    .and_then(|frames| {
                        if let Some(samples) = direct.filter(|samples| samples.len() == frames) {
                            return PreparedEventSourcePeaks::capture(
                                samples,
                                None,
                                peak_budget,
                                || self.cancelled(),
                            );
                        }
                        PreparedEventSourcePeaks::capture_with(
                            frames,
                            None,
                            peak_budget,
                            |index| {
                                compiled.as_ref().map_or(Some([0.0; 2]), |clip| {
                                    child_sample(clip, index as u64).ok()
                                })
                            },
                            || self.cancelled(),
                        )
                    });
                if let Some(peaks) = peaks {
                    for &id in &program.ids {
                        table.push(id, Arc::clone(&peaks));
                    }
                } else {
                    event_sources = None;
                }
            }
            for event in events
                .events
                .iter()
                .filter(|event| event.active && program.ids.binary_search(&event.source).is_ok())
            {
                let start = event.start.max(root_window.start);
                let end = event.end.min(root_window.end);
                if start >= end {
                    continue;
                }
                let source_start = event.source_start + (start - event.start);
                let packed_start = if let Some(map) = packing {
                    map.packed_index(start as usize)
                        .ok_or(Invalid("grouped audio sparse event is missing"))?
                } else {
                    (start - root_window.start) as usize
                };
                let destination = root_pcm
                    .get_mut(packed_start..packed_start + (end - start) as usize)
                    .ok_or(Invalid("grouped audio event exceeds root"))?;
                let event_gain = event.gain.linear();
                if event_gain == 1.0
                    && event.fade.is_none()
                    && envelope.is_none()
                    && let Some(samples) = direct
                    && let Ok(first) = usize::try_from(source_start)
                    && let Some(source) = samples
                        .get(first..)
                        .and_then(|tail| tail.get(..destination.len()))
                {
                    for (dst, src) in destination.chunks_mut(4096).zip(source.chunks(4096)) {
                        if self.cancelled() {
                            return Err(Invalid("audio preparation cancelled"));
                        }
                        dst.copy_from_slice(src);
                    }
                    continue;
                }
                for (offset, frame) in destination.iter_mut().enumerate() {
                    if offset % 4096 == 0 && self.cancelled() {
                        return Err(Invalid("audio preparation cancelled"));
                    }
                    if let Some(compiled) = compiled.as_ref() {
                        let child_frame = source_start
                            .checked_add(offset as u64)
                            .ok_or(Invalid("grouped audio source position overflow"))?;
                        let mut sample = child_sample(compiled, child_frame)?;
                        if let Some(fade) = event.fade {
                            let at = child_frame
                                .checked_sub(fade.source_start())
                                .filter(|at| *at < fade.shape().span())
                                .ok_or(Invalid("grouped event sample exceeds its fade domain"))?;
                            let gain = fade.shape().gain_at(at);
                            sample[0] *= gain;
                            sample[1] *= gain;
                        }
                        if event_gain != 1.0 {
                            sample[0] *= event_gain;
                            sample[1] *= event_gain;
                        }
                        if let Some(envelope) = &envelope {
                            // Use the unpacked destination, never the child read or sparse index.
                            let gain = envelope.gain_at(start + offset as u64) as f32;
                            sample[0] *= gain;
                            sample[1] *= gain;
                        }
                        *frame = sample;
                    }
                }
            }
        }
        if let Some(map) = packing {
            let mut result = Ok(());
            map.visit(
                root_window.start as usize..root_window.end as usize,
                |root, packed| {
                    if result.is_ok() {
                        result = mapping::apply_fade(
                            &mut root_pcm[packed],
                            root.start as u64,
                            edit,
                            tempo,
                            &self.shutdown,
                        );
                    }
                },
            );
            result?;
        } else if root_only || edit.content_view.is_none() {
            mapping::apply_fade(
                &mut root_pcm,
                root_window.start,
                edit,
                tempo,
                &self.shutdown,
            )?;
        }
        let audio = if let Some(reservation) = output_reservation {
            let mut output = Vec::new();
            output
                .try_reserve_exact(clip.duration() as usize)
                .map_err(|_| Invalid("grouped audio placement allocation failed"))?;
            output.resize(clip.duration() as usize, [0.0; 2]);
            if edit.content_view.is_some() {
                self.copy_frame_content(clip, &projection, &root_pcm, &mut output)?;
                self.apply_content_fade(tempo, clip, edit, &projection, &mut output)?;
            } else {
                for index in 0..projection.occurrence_count() {
                    if self.cancelled() {
                        return Err(Invalid("audio preparation cancelled"));
                    }
                    let occurrence = projection.occurrence(index)?;
                    let from = root_pcm
                        .get(
                            (occurrence.root_start - root_window.start) as usize
                                ..(occurrence.root_end - root_window.start) as usize,
                        )
                        .ok_or(Invalid("grouped audio crop exceeds root"))?;
                    let start = (occurrence.destination_start - clip.start()) as usize;
                    let to = output
                        .get_mut(start..start + from.len())
                        .ok_or(Invalid("grouped audio placement exceeds output"))?;
                    to.copy_from_slice(from);
                }
            }
            drop(root_pcm);
            drop(root_charge);
            crate::audio_from_derived(anchor.audio.sample_rate(), output, reservation)?
        } else {
            crate::audio_from_derived(anchor.audio.sample_rate(), root_pcm, root_charge)?
        };
        let mut identities = Vec::new();
        identities
            .try_reserve_exact(sources.len())
            .map_err(|_| Invalid("grouped audio source identity allocation failed"))?;
        for source in sources {
            identities.push((
                source.audio.clone(),
                source.window_offset,
                source.asset.conversion_version(),
                source.asset.source_sample_rate(),
            ));
        }
        self.retain(Entry {
            source: anchor.audio.clone(),
            key: EntryKey::Group {
                root_only,
                sparse: packing.is_some(),
                edit: edit.clone(),
                duration: clip.duration(),
                sources: identities,
            },
            algorithm_version: hex_warp::ALGORITHM_VERSION,
            conversion: anchor.asset.conversion_version(),
            source_rate: anchor.asset.source_sample_rate(),
            prepared: audio.clone(),
            event_source_peaks: None,
            event_source_occurrences: None,
            event_sources: event_sources.map(PreparedEventSources::finish),
            musical_outer_peaks: None,
            bytes: std::mem::size_of_val(audio.frames()),
        })?;
        Ok(audio)
    }
}

/// Only an active, unprocessed read that never wraps or runs into silence
/// can supply both event peaks and group PCM straight from its audio.
fn plain_child_frames(clip: &Clip) -> Option<&[crate::Frame]> {
    if !clip.active || clip.metadata.is_some() {
        return None;
    }
    let frames = usize::try_from(clip.end.checked_sub(clip.start)?).ok()?;
    if frames > clip.source_length {
        return None;
    }
    clip.audio
        .as_ref()?
        .frames()
        .get(clip.source_offset..)?
        .get(..frames)
}

fn child_sample(compiled: &Clip, child_frame: u64) -> Result<crate::Frame, Invalid> {
    let position = compiled
        .start
        .checked_add(child_frame)
        .ok_or(Invalid("grouped audio source position overflow"))?;
    let metadata = compiled.metadata.as_deref();
    let mut sample = compiled.at(position, metadata.map_or(0, |m| m.source_phase));
    if let Some(fade) = metadata.and_then(|m| m.fade.as_ref()) {
        let gain = fade.gain_at(child_frame);
        sample[0] *= gain;
        sample[1] *= gain;
    }
    let gain = metadata.map_or(1.0, |m| m.gain);
    if gain != 1.0 {
        sample[0] *= gain;
        sample[1] *= gain;
    }
    Ok(sample)
}

fn group_tempo(edit: &AudioClipEdit) -> Result<&hex_project::TempoMap, Invalid> {
    edit.domain
        .events
        .as_ref()
        .and_then(|events| events.sources.first())
        .map(|root| root.tempo.as_ref())
        .ok_or(Invalid("grouped audio source missing"))
}

/// The composite root depends on the frame domain (events, sources, fade) and its
/// processing clock, never on the finite crop or placement read from it. Outer
/// output additionally depends on that crop/placement and the clip duration.
fn same_group_program(old: &AudioClipEdit, edit: &AudioClipEdit, root_only: bool) -> bool {
    if !root_only {
        return old == edit;
    }
    (Arc::ptr_eq(&old.domain, &edit.domain) || old.domain == edit.domain)
        && old.timing == edit.timing
        && old.processing_projection == edit.processing_projection
}

impl PreparedEventSources {
    /// Query one display sample, with the original prepared repeat clock and fades.
    pub fn section_frame(&self, frame: usize) -> Option<crate::Frame> {
        let start = self.sections.first()?.start;
        let last = self.sections.last()?;
        let offset = frame as u64;
        if offset >= last.index_bounds().1.checked_sub(start)? {
            return None;
        }
        let position = start + offset.checked_rem(last.end.checked_sub(start)?)?;
        let clip = self
            .sections
            .get(self.sections.partition_point(|c| c.end <= position))?;
        if !clip.active {
            return Some([0.0; 2]);
        }
        child_sample(clip, position.checked_sub(clip.start)?).ok()
    }
}
