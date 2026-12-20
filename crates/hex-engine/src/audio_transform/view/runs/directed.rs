//! Indexed reads of a retained directed repeat. Frame reads are integral.
//! Musical reads reuse the existing versioned resampler, including neighboring
//! cycles at internal seams. Only the actual outer boundaries are zero padded.
use super::*;
use crate::audio_transform::content::read_map;

/// A migrated envelope follows the forward base, even for reflected PCM.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct FrameFade {
    shape: hex_project::ClipFade,
    start: u64,
    delta: i128,
    length: u64,
}
impl FrameFade {
    pub(super) fn gain(&self, elapsed: u64, source: u64, phase: u64, period: u64) -> f32 {
        let age = i128::from(elapsed) - self.delta;
        if !(0..i128::from(self.length)).contains(&age) {
            return 0.0;
        }
        let root = source + ((age as u64 % period) + phase) % period;
        root.checked_sub(self.start)
            .map_or(0.0, |age| self.shape.gain_at(age))
    }
}
fn legacy(edit: &AudioClipEdit) -> bool {
    edit.domain.fade_clock == hex_project::AudioClipFadeClock::LegacyRoot
        && !edit.domain.fade.is_neutral()
}

pub(in crate::audio_transform) fn plan(
    clip: &hex_project::Clip,
    edit: &AudioClipEdit,
    projection: &AudioViewProjection,
    project_tempo: &TempoMap,
) -> Result<Option<loops::SharedLoopPlan>, Invalid> {
    if !projection.needs_indexed_repeat() {
        return Ok(None);
    }
    let view = edit
        .content_view
        .ok_or(Invalid("missing directed repeat"))?;
    let placement = view
        .base_placement
        .ok_or(Invalid("missing directed repeat placement"))?;
    let period = view.base_view_end - view.base_view_start;
    if matches!(edit.domain.clock, AudioDomainClock::Frames(_)) {
        let schedule = RepeatSchedule::DirectedFrames {
            window: view.window,
            source: view.base_view_start,
            period,
            phase: placement.cycle_phase,
            fade: if legacy(edit) {
                Some(Arc::new(FrameFade {
                    shape: edit.domain.fade,
                    start: edit.domain.fade_start,
                    delta: view.base_start_delta,
                    length: view.base_length()?,
                }))
            } else {
                None
            },
        };
        return Ok(Some(loops::SharedLoopPlan::scheduled(
            edit.domain.clock.length(),
            schedule,
        )));
    }
    let (full, crop) = projection.full_content_projection()?;
    let tempo = full.placement_tempo();
    let count = full.occurrence_count();
    let length = view.base_length()?;
    let reversed = view.window.reversed;
    let first = full.occurrence(0)?;
    let period_raw = i128::from(period);
    // Split where the processing root straddles a tempo point and where
    // a reflected destination cycle crosses one. Keep both finite edges
    // and their neighbors independent for filter context.
    let mut cuts = vec![0, count];
    let split = |cuts: &mut Vec<u64>, at: i128| {
        for delta in -1..=1 {
            cuts.push((at + delta).clamp(0, i128::from(count)) as u64);
        }
    };
    split(&mut cuts, 1);
    split(&mut cuts, i128::from(count) - 1);
    if legacy(edit) {
        // A visible crop can begin in the middle of a representative run.
        // Isolate both crop boundaries before baking its forward gain.
        for edge in [view.window.start, view.window.end] {
            split(
                &mut cuts,
                (i128::from(edge) - i128::from(first.elapsed_end)).div_euclid(period_raw) + 1,
            );
        }
    }
    for point in tempo.points() {
        let beat = i128::from(point.beat().raw());
        let next = beat - first.root_origin;
        let begin = (next - i128::from(edit.domain.clock.length())).div_euclid(period_raw) + 1;
        let end = (next + period_raw - 1).div_euclid(period_raw);
        // Every root whose DSP sees a different interior seam is distinct.
        for index in begin.max(0)..end.min(i128::from(count)) {
            if cuts.len() > MAX_VIEW_OCCURRENCES as usize * 8 {
                return Err(Invalid("too many distinct directed tempo transitions"));
            }
            split(&mut cuts, index);
        }
        let dest = beat - full.placement_reference();
        let base = if reversed {
            i128::from(length) - dest
        } else {
            dest
        };
        split(
            &mut cuts,
            (base - i128::from(first.elapsed_end)).div_euclid(period_raw) + 1,
        );
    }
    cuts.sort_unstable();
    cuts.dedup();
    if reversed {
        cuts.reverse();
    }
    let mut roots = Vec::new();
    let mut frames = 0u64;
    let mut work = 0u64;
    let mut budget = read_map::FilterBudget::default();
    for pair in cuts.windows(2) {
        let index = if reversed { pair[0] - 1 } else { pair[0] };
        let n = pair[0].abs_diff(pair[1]);
        let occurrence = full.occurrence(index)?;
        let Some(span) = read_map::prepare(&full, edit, occurrence)? else {
            continue;
        };
        let size = span.last - span.first;
        work = work
            .checked_add(occurrence.root_frame_length)
            .filter(|n| *n <= MAX_AUDIO_DOMAIN_FRAMES)
            .ok_or(Invalid("directed repeat exceeds distinct processing work"))?;
        budget.admit(&span)?;
        let mut run = Run {
            index,
            count: n,
            start: span.first,
            end: span.last,
            origin: occurrence.root_origin,
            frames: size,
            offset: frames,
            first: 0,
            cycle: 0,
            length: size,
            clock: Clock::Once,
        };
        if n > 1 {
            let elapsed = if reversed {
                length - occurrence.elapsed_start
            } else {
                occurrence.elapsed_end
            };
            let next = full.placement_reference() + i128::from(elapsed);
            let at = tempo
                .points()
                .partition_point(|p| i128::from(p.beat().raw()) <= next)
                .saturating_sub(1);
            let point = Point::new(
                tempo,
                at,
                i128::from(span.last) - hex_project::audio_projection_frame(tempo, next)?,
            )?;
            let factor = i128::from(tempo.sample_rate()) * 60_000_000;
            let last = full.occurrence(if reversed { pair[1] } else { pair[1] - 1 })?;
            let end = if reversed {
                length - last.elapsed_start
            } else {
                last.elapsed_end
            };
            run.end = full.frame_at_elapsed(end)?;
            if point.frame(next + i128::from(n - 1) * period_raw, factor) != i128::from(run.end) {
                return Err(Invalid("directed repeat differs from tempo projection"));
            }
            run.clock = Clock::Beats {
                point,
                next,
                period: period_raw,
                factor,
            };
        }
        frames = frames
            .checked_add(size)
            .filter(|n| *n <= MAX_AUDIO_DOMAIN_FRAMES)
            .ok_or(Invalid("directed repeat exceeds prepared root storage"))?;
        roots
            .try_reserve(1)
            .map_err(|_| Invalid("directed repeat allocation failed"))?;
        roots.push(run);
    }
    if frames == 0 {
        return Err(Invalid("empty directed repeat"));
    }
    let fade = clip
        .projected_outer_fade(project_tempo)?
        .filter(|fade| !fade.is_neutral() && fade.repeat_playback_envelope().is_none())
        .map(|_| RetimedFade::new(edit, projection))
        .transpose()?;
    let read_origin = full
        .outer_frame_bounds()
        .0
        .checked_add(crop.start)
        .ok_or(Invalid("directed crop overflow"))?;
    let program = Program {
        roots: roots.into_boxed_slice(),
        read_origin,
        frames,
        fade,
    };
    let mut plan =
        loops::SharedLoopPlan::scheduled(frames, RepeatSchedule::Runs(Arc::new(program)));
    // Budget the processed inputs as well as the resampled output.
    plan.work_frames = frames + work + 2 * hex_warp::V2_MAX_TAPS as u64;
    Ok(Some(plan))
}

impl AudioTransformPreparation {
    pub(in crate::audio_transform) fn prepare_directed_repeat(
        &self,
        target: ViewCompileTarget<'_>,
        source: &Audio,
        window_offset: u64,
        projection: &AudioViewProjection,
        plan: &loops::SharedLoopPlan,
    ) -> Result<Audio, Invalid> {
        let ViewCompileTarget {
            edit,
            asset,
            tempo_map,
            ..
        } = target;
        let mut processing = std::borrow::Cow::Borrowed(edit);
        if legacy(edit) {
            Arc::make_mut(&mut processing.to_mut().domain).fade =
                hex_project::ClipFade::neutral(edit.domain.fade.span())?;
        }
        let root_at = |origin| {
            let root = occurrence_edit(&processing, origin, self, tempo_map)?;
            self.prepare_audio_at_tempo_with_window(tempo_map, &root, asset, source, window_offset)
        };
        let Some(RepeatSchedule::Runs(program)) = plan.schedule() else {
            return root_at(projection.root_origin());
        };
        let view = edit
            .content_view
            .ok_or(Invalid("missing directed repeat"))?;
        let (full, crop) = projection.full_content_projection()?;
        let (base_start, base_end) = read_map::base_bounds(&full, edit)?;
        let reversed = view.window.reversed;
        let count = full.occurrence_count();
        let tempo = self.shared_tempo(tempo_map)?;
        if let Some(audio) = self.lookup_key(source, asset, |key| {
            key.matches_view(
                edit,
                tempo_map,
                target.clip.start(),
                target.clip.duration(),
                true,
            )
        })? {
            return Ok(audio);
        }
        let len = program.frames as usize;
        let bytes = len * std::mem::size_of::<crate::Frame>();
        let budget = crate::audio_transform::preview_peaks::event_source_budget();
        let mut events =
            if count <= MAX_VIEW_OCCURRENCES && self.entry_limit > 0 && bytes <= self.cache_limit {
                PreparedEventOccurrences::admit(count, budget).and_then(|mut table| {
                    table.directed = Some(PreparedDirectedEventRead::admit(
                        base_start..base_end,
                        crop,
                        target.clip.start(),
                        reversed,
                        view.read_resampler,
                        count,
                        budget,
                    )?);
                    Some(table)
                })
            } else {
                None
            };
        let mut envelope = if legacy(edit) {
            Some(
                crate::audio_transform::DirectedMusicalDestinationFade::with_processing_tempo(
                    target.clip,
                    tempo_map,
                    self.shared_tempo(edit.processing_tempo(tempo_map))?,
                )?,
            )
        } else {
            None
        };
        let output_start = full.outer_frame_bounds().0;
        let reservation = self.reserve_with_eviction(bytes)?;
        let mut output = Vec::new();
        output
            .try_reserve_exact(len)
            .map_err(|_| Invalid("directed repeat allocation failed"))?;
        output.resize(len, [0.0; 2]);
        // Collect optional editor metadata in source order. The audio itself
        // is written at each run's assigned destination offset.
        for i in 0..program.roots.len() {
            let run = &program.roots[if reversed {
                program.roots.len() - 1 - i
            } else {
                i
            }];
            if self.cancelled() {
                return Err(Invalid("audio preparation cancelled"));
            }
            let occurrence = full.occurrence(run.index)?;
            let span = read_map::prepare(&full, edit, occurrence)?
                .ok_or(Invalid("directed repeat lost its source"))?;
            let halo = hex_warp::V2_MAX_TAPS as u64;
            let first = occurrence
                .destination_start
                .saturating_sub(halo)
                .max(base_start);
            let last = occurrence
                .destination_end
                .saturating_add(halo)
                .min(base_end);
            let mut index = run.index;
            while index > 0 && full.occurrence(index)?.destination_start > first {
                index -= 1;
            }
            let size = (last - first) as usize;
            let charge = self.reserve_with_eviction(size * std::mem::size_of::<crate::Frame>())?;
            let mut pcm = Vec::new();
            pcm.try_reserve_exact(size)
                .map_err(|_| Invalid("directed filter context allocation failed"))?;
            while index < count {
                let read = full.occurrence(index)?;
                if read.destination_start >= last {
                    break;
                }
                validate_copy_lengths(read)?;
                let root = root_at(read.root_origin)?;
                if index == run.index && events.is_some() {
                    let first_index = if reversed {
                        run.index + 1 - run.count
                    } else {
                        run.index
                    };
                    let peaks = self
                        .event_source_peaks(&root)
                        .filter(|p| p.musical_clock().is_some());
                    if let (Some(table), Some(peaks)) = (&mut events, peaks) {
                        for j in first_index..first_index + run.count {
                            let placement = full.occurrence(j)?;
                            if placement.root_frame_length != read.root_frame_length {
                                events = None;
                                break;
                            }
                            table.push_at(placement, Arc::clone(&peaks), run.origin);
                        }
                    } else {
                        events = None;
                    }
                }
                let a = read.root_start + first.saturating_sub(read.destination_start);
                let b = read.root_end - read.destination_end.saturating_sub(last);
                let input = root
                    .frames()
                    .get(a as usize..b as usize)
                    .ok_or(Invalid("directed context exceeds source"))?;
                pcm.extend_from_slice(input);
                index += 1;
            }
            if pcm.len() != size {
                return Err(Invalid("directed context does not tile its window"));
            }
            if reversed {
                pcm.reverse();
            }
            let audio = crate::audio_from_derived(source.sample_rate(), pcm, charge)?;
            let shift = i128::from(if reversed {
                base_end - last
            } else {
                first - base_start
            }) * ONE;
            let segments = span
                .map
                .segments()
                .iter()
                .map(|s| hex_warp::MapSegment {
                    output_start: s.output_start,
                    output_end: s.output_end,
                    source_start_q32: s.source_start_q32 - shift,
                    source_end_q32: s.source_end_q32 - shift,
                })
                .collect();
            let map = hex_warp::TimeMap::new(segments, run.frames as usize).map_err(warp_error)?;
            let out = output
                .get_mut(run.offset as usize..(run.offset + run.frames) as usize)
                .ok_or(Invalid("directed repeat exceeds output"))?;
            self.render_content_span(
                &audio,
                &map,
                crate::audio_transform::warp_law(view.read_resampler),
                out,
            )?;
            if let Some(envelope) = &mut envelope {
                for (i, sample) in out.iter_mut().enumerate() {
                    if let Some(age) = (span.first + i as u64)
                        .checked_sub(program.read_origin)
                        .filter(|age| *age < target.clip.duration())
                    {
                        let gain = envelope.gain_at(target.clip.start() + age)?;
                        *sample = sample.map(|v| v * gain);
                    }
                }
            }
        }
        if let Some(directed) = events.as_mut().and_then(|table| table.directed.as_mut()) {
            for i in 0..count {
                if let Some(span) = read_map::prepare(&full, edit, full.occurrence(i)?)?
                    && directed
                        .record(
                            span.first - output_start..span.last - output_start,
                            span.map,
                            budget,
                        )
                        .is_none()
                {
                    events = None;
                    break;
                }
            }
        }
        if let Some(directed) = events.as_mut().and_then(|table| table.directed.as_mut()) {
            directed.finish();
        }
        let audio = crate::audio_from_derived(source.sample_rate(), output, reservation)?;
        self.retain(Entry {
            source: source.clone(),
            key: EntryKey::View {
                packed_roots: true,
                edit: edit.clone(),
                tempo,
                start: target.clip.start(),
                duration: target.clip.duration(),
            },
            algorithm_version: hex_warp::ALGORITHM_VERSION,
            conversion: asset.conversion_version(),
            source_rate: asset.source_sample_rate(),
            prepared: audio.clone(),
            event_source_peaks: None,
            event_source_occurrences: events.map(Arc::new),
            event_sources: None,
            musical_outer_peaks: None,
            bytes,
        })?;
        Ok(audio)
    }
}
