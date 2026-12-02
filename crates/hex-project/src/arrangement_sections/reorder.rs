use super::*;
use crate::{GainInterpolation, GainLane, GainPoint, MeterMap, TempoMap, TempoPoint};
use std::collections::BTreeSet;

fn boundaries(preview: &SectionReorderPreview) -> Vec<BeatTime> {
    let mut boundaries = preview.cuts().to_vec();
    boundaries.sort();
    boundaries.dedup();
    boundaries
}
pub(super) fn tempo_map(
    old: &TempoMap,
    preview: &SectionReorderPreview,
) -> Result<TempoMap, Invalid> {
    // A single global tempo has no events to move. Keep its exact Q32 clock
    // instead of introducing synthetic splice seams (and fractional prefixes).
    if preview.is_noop() || old.points().len() == 1 {
        return Ok(old.clone());
    }
    let authored: BTreeSet<_> = old.points().iter().map(|p| p.beat()).collect();
    let mut beats = authored.clone();
    beats.extend(preview.cuts());
    let mut points = Vec::new();
    points
        .try_reserve_exact(beats.len())
        .map_err(|_| Invalid("could not reserve section tempo map"))?;
    for beat in beats {
        let index = old
            .points()
            .partition_point(|p| p.beat() <= beat)
            .saturating_sub(1);
        points.push((
            TempoPoint::new(preview.map_beat(beat)?, old.points()[index].tempo()),
            !authored.contains(&beat),
        ));
    }
    points.sort_by_key(|(p, _)| p.beat());
    // Authored points stay; a cut seam repeating the tempo before it changes
    // no clock and would accumulate with every reorder.
    let mut kept: Vec<TempoPoint> = Vec::with_capacity(points.len());
    for (point, seam) in points {
        if !seam || kept.last().is_none_or(|last| last.tempo() != point.tempo()) {
            kept.push(point);
        }
    }
    TempoMap::new(old.sample_rate(), kept)
}
fn meter_map(old: &MeterMap, preview: &SectionReorderPreview) -> Result<MeterMap, Invalid> {
    let mut result = meter::MeterEdit::default();
    for point in old.points() {
        result.original(preview.map_beat(point.beat())?, *point);
    }
    for beat in preview.cuts() {
        result.seam(preview.map_beat(beat)?, old.meter_at(beat));
    }
    result.finish(old.meter_at(BeatTime::ZERO))
}
pub(super) fn base_value(
    points: &[GainPoint],
    fallback: f32,
    beat: BeatTime,
    left: bool,
) -> (f32, GainInterpolation) {
    if points.is_empty() {
        return (fallback, GainInterpolation::Step);
    }
    let next = points.partition_point(|p| p.beat < beat);
    if let Some(point) = points.get(next)
        && point.beat == beat
    {
        if !left {
            return (point.gain, point.outgoing);
        }
        let gain = if next == 0 {
            point.gain
        } else {
            let prior = points[next - 1];
            if prior.outgoing == GainInterpolation::Step {
                prior.gain
            } else {
                point.incoming_gain.unwrap_or(point.gain)
            }
        };
        return (
            gain,
            if next == 0 {
                GainInterpolation::Step
            } else {
                points[next - 1].outgoing
            },
        );
    }
    if next == 0 {
        return (points[0].gain, GainInterpolation::Step);
    }
    let point = points[next - 1];
    if let Some(end) = points.get(next)
        && point.outgoing == GainInterpolation::Linear
    {
        let fraction =
            (beat.raw() - point.beat.raw()) as f64 / (end.beat.raw() - point.beat.raw()) as f64;
        return (
            (f64::from(point.gain)
                + (f64::from(end.incoming_gain.unwrap_or(end.gain)) - f64::from(point.gain))
                    * fraction) as f32,
            point.outgoing,
        );
    }
    (point.gain, GainInterpolation::Step)
}
fn gain_lane(
    lane: &GainLane,
    fallback: f32,
    preview: &SectionReorderPreview,
) -> Result<GainLane, Invalid> {
    // Each segment carries its right-hand value and the preceding segment's
    // exact left limit. A splice never approximates a jump with a tiny ramp.
    let mut points = Vec::new();
    if !lane.base().is_empty() {
        let mut beats: BTreeSet<_> = lane.base().iter().map(|p| p.beat).collect();
        beats.extend(preview.cuts());
        beats.insert(BeatTime::ZERO);
        points
            .try_reserve_exact(beats.len())
            .map_err(|_| Invalid("could not reserve section gain curve"))?;
        for beat in beats {
            let (gain, outgoing) = base_value(lane.base(), fallback, beat, false);
            let incoming = base_value(lane.base(), fallback, beat, true).0;
            points.push(GainPoint {
                beat: preview.map_beat(beat)?,
                gain,
                outgoing,
                incoming_gain: Some(incoming),
            });
        }
        points.sort_by_key(|p| p.beat);
        // A cut's incoming value belongs to the segment ending there, which
        // may come from a different original boundary after permutation.
        for cut in boundaries(preview) {
            let source_left = base_value(lane.base(), fallback, cut, true).0;
            let cut_raw = cut.raw();
            let mapped_end = if cut_raw == preview.source_end.raw() {
                preview
                    .destination_start
                    .raw()
                    .checked_add(preview.source_end.raw() - preview.source_start.raw())
                    .ok_or(Invalid("gain boundary overflow"))?
            } else if preview.insertion_beat < preview.source_start && cut == preview.source_start {
                preview.source_end.raw()
            } else if preview.insertion_beat > preview.source_end && cut == preview.insertion_beat {
                preview.insertion_beat.raw()
                    - (preview.source_end.raw() - preview.source_start.raw())
            } else {
                cut_raw
            };
            if let Ok(index) =
                points.binary_search_by_key(&BeatTime::from_raw(mapped_end), |p| p.beat)
            {
                points[index].incoming_gain = Some(source_left);
            }
        }
    }
    let mut spans = Vec::new();
    for span in lane.spans() {
        let mut cuts = vec![span.start, span.end];
        cuts.extend(
            preview
                .cuts()
                .into_iter()
                .filter(|b| span.start < *b && *b < span.end),
        );
        cuts.sort();
        cuts.dedup();
        for pair in cuts.windows(2) {
            if spans.len() == crate::MAX_GAIN_TOUCH_SPANS_PER_TRACK {
                return Err(Invalid("gain touch span limit reached"));
            }
            let destination = preview.map_beat(pair[0])?;
            let fragment = span.fragment(pair[0], pair[1])?.placed(destination)?;
            spans.push(fragment);
        }
    }
    spans.sort_by_key(|s| s.start);
    GainLane::new(points, spans, lane.recording_epoch())
}
/// Integer frames are authoritative for PCM. A beat splice and its nearest
/// frame prefix can differ by one sample; retained musical clips persist only
/// that bounded phase residual, never resampling to conceal a mismatch.
struct FramePermutation {
    start: u64,
    end: u64,
    target: u64,
    destination: u64,
}
impl FramePermutation {
    fn new(tempo: &TempoMap, preview: &SectionReorderPreview) -> Result<Self, Invalid> {
        let start = tempo.beat_to_frame(preview.source_start)?;
        let end = tempo.beat_to_frame(preview.source_end)?;
        let target = tempo.beat_to_frame(preview.insertion_beat)?;
        if start >= end {
            return Err(Invalid(
                "section range must contain at least one audio frame",
            ));
        }
        let destination = if target >= end {
            target - (end - start)
        } else {
            target
        };
        Ok(Self {
            start,
            end,
            target,
            destination,
        })
    }
    fn map(&self, frame: u64) -> Result<u64, Invalid> {
        let length = self.end - self.start;
        if self.start <= frame && frame < self.end {
            self.destination
                .checked_add(frame - self.start)
                .ok_or(Invalid("audio section placement overflow"))
        } else if self.target < self.start && self.target <= frame && frame < self.start {
            frame
                .checked_add(length)
                .ok_or(Invalid("audio section placement overflow"))
        } else if self.target > self.end && self.end <= frame && frame < self.target {
            Ok(frame - length)
        } else {
            Ok(frame)
        }
    }
}
/// Three ordered permutation edges split a placement into at most four spans.
fn clip_ranges(
    mut start: u64,
    end: u64,
    edges: [u64; 3],
    ranges: &mut [(u64, u64); 4],
) -> &[(u64, u64)] {
    let mut index = 0;
    for edge in edges {
        if start < edge && edge < end {
            ranges[index] = (start, edge);
            start = edge;
            index += 1;
        }
    }
    ranges[index] = (start, end);
    &ranges[..=index]
}

fn reorder_audio(
    originals: &[crate::Clip],
    preview: &SectionReorderPreview,
    frames: &FramePermutation,
    old: &std::sync::Arc<TempoMap>,
    new: &TempoMap,
    next_id: &mut u64,
    count: &mut usize,
) -> Result<Vec<crate::Clip>, Invalid> {
    let mut edges = [frames.start, frames.end, frames.target];
    edges.sort_unstable();
    let mut fragments = Vec::new();
    let capacity = originals.len() + edges.len() * originals.len().min(2);
    fragments
        .try_reserve_exact(capacity.min(crate::MAX_CLIPS))
        .map_err(|_| Invalid("could not reserve section audio plan"))?;
    let mut spans = [(0, 0); 4];
    for original in originals {
        let end = original
            .start()
            .checked_add(original.duration())
            .ok_or(Invalid("audio section end overflow"))?;
        let adjusted = edges.map(|frame| super::audio_fence(original, end, frame));
        let ranges = clip_ranges(original.start(), end, adjusted, &mut spans);
        *count = count
            .checked_add(ranges.len())
            .filter(|n| *n <= crate::MAX_CLIPS)
            .ok_or(Invalid("clip limit reached"))?;
        let mut root = original.clone();
        root.freeze_processing(old)?;
        for (index, &(from, to)) in ranges.iter().enumerate() {
            let id = if index == 0 {
                original.id()
            } else {
                crate::ClipId(take_id(next_id)?)
            };
            let mut fragment = crate::edit::retained_audio_fragment(&root, from, to, id, old)?;
            let mut destination = frames.map(from)?;
            if let Some(edit) = &mut fragment.edit
                && let Some(start) = edit.live_musical_start()
            {
                // The checked frame inverse may lie one raw beat unit before a
                // structural fence. Retain its exact authored fence identity so
                // half-open permutation never chooses the neighboring interval.
                let boundary = edges
                    .into_iter()
                    .zip(adjusted)
                    .find(|(_, actual)| *actual == from)
                    .map_or(from, |(nominal, _)| nominal);
                if boundary != from {
                    let mapped = frames.map(boundary)?;
                    destination = if from < boundary {
                        mapped.saturating_sub(boundary - from)
                    } else {
                        mapped.saturating_add(from - boundary)
                    };
                }
                let start = if boundary == frames.start {
                    preview.source_start
                } else if boundary == frames.end {
                    preview.source_end
                } else if boundary == frames.target {
                    preview.insertion_beat
                } else {
                    start
                };
                let edit = std::sync::Arc::make_mut(edit);
                edit.timing = crate::AudioClipTiming::Musical(preview.map_beat(start)?);
                destination = edit.retain_moved_frame_span(destination, to - from, new)?;
            }
            fragment.start = destination;
            crate::audio_edit::project_clip(&mut fragment, new)?;
            if fragment.start() != destination || fragment.duration() != to - from {
                return Err(Invalid(
                    "audio section permutation changed retained sample span",
                ));
            }
            fragments.push(fragment);
        }
    }
    fragments.sort_by_key(|c| c.start());
    fit_rounded_edges(&mut fragments, new)?;
    Ok(fragments)
}

/// A permutation can leave touching beat spans one or two samples apart
/// in the wrong direction. Move within the existing residual allowance only.
/// A reverse pass handles a right neighbor already at its latest legal start.
fn fit_rounded_edges(clips: &mut [crate::Clip], tempo: &TempoMap) -> Result<(), Invalid> {
    for forward in [true, false] {
        for offset in 1..clips.len() {
            let index = if forward {
                offset
            } else {
                clips.len() - offset
            };
            let (left, right) = clips.split_at_mut(index);
            let left = &mut left[index - 1];
            let right = &mut right[0];
            let end = left.start() + left.duration();
            if end <= right.start() || end - right.start() > 2 {
                continue;
            }
            let nominal_end = i128::from(end)
                - i128::from(left.audio_edit().map_or(0, |e| e.placement_end_offset));
            let nominal_start = i128::from(right.start())
                - i128::from(right.audio_edit().map_or(0, |e| e.placement_start_offset));
            if nominal_end > nominal_start
                || crate::arrangement_occupancy::crossfade_covers(left, right, tempo)?
            {
                continue;
            }
            let (clip, candidate) = if forward {
                (right, end)
            } else {
                let start = right.start().saturating_sub(left.duration());
                (left, start)
            };
            if let Some(edit) = clip
                .edit
                .as_mut()
                .filter(|edit| edit.live_musical_start().is_some())
            {
                let duration = clip.duration;
                clip.start = std::sync::Arc::make_mut(edit)
                    .retain_moved_frame_span(candidate, duration, tempo)?;
                crate::audio_edit::project_clip(clip, tempo)?;
                if clip.duration != duration {
                    return Err(Invalid("rounded section placement changed sample length"));
                }
            }
        }
    }
    Ok(())
}

fn reorder_midi(
    originals: &[crate::MidiClip],
    preview: &SectionReorderPreview,
    next_id: &mut u64,
    count: &mut usize,
    notes: &mut crate::midi::NoteBudget<'_>,
) -> Result<Vec<crate::MidiClip>, Invalid> {
    let edges = preview.cuts().map(BeatTime::raw);
    let mut result = Vec::new();
    let capacity = originals.len() + edges.len() * originals.len().min(1);
    result
        .try_reserve_exact(capacity.min(crate::MAX_CLIPS))
        .map_err(|_| Invalid("could not reserve section midi plan"))?;
    let mut spans = [(0, 0); 4];
    for original in originals {
        let end = original
            .start()
            .raw()
            .checked_add(original.length().raw())
            .ok_or(Invalid("midi section end overflow"))?;
        let ranges = clip_ranges(original.start().raw(), end, edges, &mut spans);
        *count = count
            .checked_add(ranges.len())
            .filter(|n| *n <= crate::MAX_CLIPS)
            .ok_or(Invalid("clip limit reached"))?;
        let mut first = original.retained_prefix(BeatTime::from_raw(ranges[0].1 - ranges[0].0))?;
        first.start = preview.map_beat(first.start)?;
        notes.retain(first.id(), first.notes().len())?;
        result.push(first);
        if ranges.len() > 1 {
            // Preserve the canonical split law, including carried gates and clip
            // volume. Whole clips retain their original source and loop metadata.
            let fragments =
                crate::midi::materialize_section_ranges(original, &ranges[1..], notes.remaining)?;
            for mut fragment in fragments {
                notes.add(fragment.notes().len())?;
                fragment.id = crate::ClipId(take_id(next_id)?);
                super::splice::assign_note_ids(&mut fragment, next_id)?;
                fragment.start = preview.map_beat(fragment.start)?;
                result.push(fragment);
            }
        }
    }
    result.sort_by_key(|c| c.start());
    Ok(result)
}
pub(super) fn take_id(next: &mut u64) -> Result<u64, Invalid> {
    let id = *next;
    *next = next
        .checked_add(1)
        .ok_or(Invalid("project id space exhausted"))?;
    Ok(id)
}

pub(super) fn reorder(
    project: &mut Project,
    section: SectionId,
    before: SectionId,
) -> Result<Created, Invalid> {
    let preview = project.preview_section_reorder(section, before)?;
    reorder_preview(project, preview, false)
}
pub(super) fn reorder_after(
    project: &mut Project,
    section: SectionId,
    after: SectionId,
) -> Result<Created, Invalid> {
    let preview = project.preview_section_reorder_after(section, after)?;
    reorder_preview(project, preview, false)
}
/// Control-side composition for a validated absolute append destination.
pub(super) fn reorder_at(
    project: &mut Project,
    section: SectionId,
    insertion: BeatTime,
) -> Result<Created, Invalid> {
    reorder_at_with_automation(project, section, insertion, false)
}

/// Place an intermediate copy. The copy owner inserts device envelopes at the
/// final destination afterwards.
pub(super) fn place_duplicate_at(
    project: &mut Project,
    section: SectionId,
    insertion: BeatTime,
) -> Result<Created, Invalid> {
    reorder_at_with_automation(project, section, insertion, true)
}

fn reorder_at_with_automation(
    project: &mut Project,
    section: SectionId,
    insertion: BeatTime,
    placing_copy: bool,
) -> Result<Created, Invalid> {
    let source = project
        .arrangement_section(section)
        .ok_or(Invalid("arrangement section no longer exists"))?;
    let preview = project.preview_section_reorder_at(source, insertion)?;
    reorder_preview(project, preview, placing_copy)
}

fn reorder_preview(
    project: &mut Project,
    preview: SectionReorderPreview,
    placing_copy: bool,
) -> Result<Created, Invalid> {
    if preview.is_noop() {
        return Ok(Created::None);
    }
    if !placing_copy && project.has_device_automation() {
        return Err(Invalid(crate::AUTOMATION_EDIT_UNSUPPORTED));
    }
    let old_tempo = std::sync::Arc::new(project.tempo_map.clone());
    let frame_permutation = FramePermutation::new(&old_tempo, &preview)?;
    let new_tempo = preview.tempo_map.clone();
    let new_meter = meter_map(&project.meter_map, &preview)?;
    let loop_region = project
        .loop_region
        .map(|region| -> Result<_, Invalid> {
            crate::LoopRegion::new(
                new_tempo.beat_to_frame(old_tempo.frame_to_beat(region.start())?)?,
                new_tempo.beat_to_frame(old_tempo.frame_to_beat(region.end())?)?,
                region.enabled(),
            )
        })
        .transpose()?;
    // Every owner is planned against the original map before any placement is
    // installed; preparation then validates/publishes this one private candidate.
    let mut next_id = project.next_id;
    let mut clips = project
        .session
        .cells
        .iter()
        .filter(|c| !matches!(c.content, crate::SessionCellContent::Stop))
        .count();
    let mut notes = crate::midi::NoteBudget::with_session(project)?;
    let mut gain_units = 0_usize;
    let mut tracks = Vec::new();
    tracks
        .try_reserve_exact(project.tracks.len())
        .map_err(|_| Invalid("could not reserve section track plan"))?;
    for track in &project.tracks {
        let mut track = track.clone();
        track.focal_ranges = crate::focal_points::transform_for_reorder(
            track.focal_ranges(),
            &preview.cuts(),
            |beat| preview.map_beat(beat),
        )?;
        track.gain_lane = gain_lane(&track.gain_lane, track.gain, &preview)?;
        gain_units = gain_units
            .checked_add(track.gain_lane.units()?)
            .filter(|n| *n <= crate::MAX_GAIN_POINTS)
            .ok_or(Invalid("project gain envelope point limit reached"))?;
        let audio = reorder_audio(
            track.clips(),
            &preview,
            &frame_permutation,
            &old_tempo,
            &new_tempo,
            &mut next_id,
            &mut clips,
        )?;
        let midi = reorder_midi(
            track.midi_clips(),
            &preview,
            &mut next_id,
            &mut clips,
            &mut notes,
        )?;
        track.content = crate::midi::TrackContent {
            audio_clips: audio,
            midi_clips: midi,
        }
        .into();
        tracks.push(track);
    }
    project.arrangement_locators =
        crate::arrangement_locators::remap(project, &new_tempo, &mut next_id, |frame| {
            Ok((Some(frame_permutation.map(frame)?), None))
        })?;
    project.next_id = next_id;
    project.tracks = tracks;
    project.tempo_map = new_tempo;
    project.meter_map = new_meter;
    project.loop_region = loop_region;
    project.arrangement_sections = preview.sections;
    Ok(Created::None)
}
