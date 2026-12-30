//! Control-side captured song section metadata (no PCM or runtime DSP) and
//! atomic beat-domain paste at an arbitrary cursor position.
//!
//! Pasting inserts the captured section at `at` and ripples later song content
//! right by its beat/frame length:
//! - Inside an existing section (`start < at < end`): splits that section at
//!   `at` (left retains identity; right gets a fresh ID with matching name/color)
//!   and inserts the pasted section between them.
//! - On a boundary or in an interior gap (`at <= last.end`): shifts sections at
//!   or after `at` right and inserts the pasted section at `[at, at + length)`.
//! - Past the last section (or with no sections when `at > 0`): marks the
//!   intervening `[last_end, at)` gap with `(gap_name, gap_color)` and places
//!   the pasted section at `[at, at + length)`.
use super::*;
use crate::{
    Asset, AssetId, Clip, ClipId, GainInterpolation, GainLane, GainPoint, GainTouchSpan, Meter,
    MeterMap, MidiClip, Tempo, TempoMap, TempoPoint, TrackId,
};
use std::{collections::BTreeMap, sync::Arc};

#[derive(Clone, Debug)]
struct CapturedAudio {
    clip: Clip,
    frame_offset: u64,
    musical_beat_offset: Option<BeatTime>,
}

#[derive(Clone, Debug)]
struct CapturedMidi {
    clip: MidiClip,
    // Only a cut through the middle of a clip materializes note tails. Keep
    // its shared source until the destination tells us how those tails round.
    cut_source: Option<Box<MidiClip>>,
    beat_offset: BeatTime,
}

#[derive(Clone, Debug)]
struct CapturedTrack {
    track: TrackId,
    audio: Vec<CapturedAudio>,
    midi: Vec<CapturedMidi>,
    focal_ranges: Vec<crate::FocalRange>,
    gain_base_present: bool,
    gain_start: (f32, GainInterpolation),
    gain_end_incoming: f32,
    gain_points: Vec<GainPoint>,
    gain_spans: Vec<GainTouchSpan>,
    mixer_and_mutes: super::mixer_and_mutes::CapturedTrackMixerAndMutes,
}

/// Finite, project-local song section metadata captured for Cut/Copy/Paste.
/// Never stores PCM, runtime DSP instances or UI state.
#[derive(Clone, Debug)]
pub struct SectionClipboard {
    sample_rate: u32,
    name: String,
    color: ElementColor,
    /// Scenes that a duplicate repeats, placed from the start of the interval.
    /// While empty, the whole interval becomes one new scene.
    scenes: Vec<ArrangementSection>,
    length: BeatTime,
    frame_length: u64,
    tempo_start: Tempo,
    tempo_points: Vec<TempoPoint>,
    meter_start: Meter,
    meter_points: Vec<(BeatTime, Meter, bool)>,
    assets: Vec<(AssetId, Asset)>,
    tracks: Vec<CapturedTrack>,
    locators: Vec<(u64, crate::ArrangementLocator)>,
    device_automation: crate::device_automation::arrangement::CapturedDeviceAutomation,
}

impl SectionClipboard {
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn color(&self) -> ElementColor {
        self.color
    }

    pub fn length(&self) -> BeatTime {
        self.length
    }

    /// True when any captured track in this section carries at least one MIDI clip.
    pub fn contains_midi(&self) -> bool {
        self.tracks.iter().any(|track| !track.midi.is_empty())
    }

    pub fn preview_paste(
        &self,
        project: &Project,
        at: BeatTime,
        gap_name: &str,
        gap_color: ElementColor,
    ) -> Result<SectionSplicePreview, Invalid> {
        preview(project, self, at, gap_name, gap_color)
    }
}

impl Project {
    /// Capture a complete song section's authored metadata (clips, MIDI, tempo,
    /// meter, gain lanes, locators and device automation) for Cut/Copy/Paste.
    pub fn capture_arrangement_section(
        &self,
        section: SectionId,
    ) -> Result<SectionClipboard, Invalid> {
        capture(self, section)
    }

    /// Capture an arbitrary song-wide half-open beat interval `[start, end)`
    /// (all tracks, tempo, meter, gain lanes, locators and device automation)
    /// for Copy/Cut/Paste Time.
    pub fn capture_arrangement_time(
        &self,
        start: BeatTime,
        end: BeatTime,
        name: String,
        color: ElementColor,
    ) -> Result<SectionClipboard, Invalid> {
        capture_interval(self, start, end, name, color)
    }
}

fn capture(project: &Project, section: SectionId) -> Result<SectionClipboard, Invalid> {
    let marker = project
        .arrangement_section(section)
        .ok_or(Invalid("arrangement section no longer exists"))?;
    capture_interval(
        project,
        marker.start,
        marker.end,
        marker.name.clone(),
        marker.color,
    )
}

pub(super) fn capture_interval(
    project: &Project,
    start: BeatTime,
    end: BeatTime,
    name: String,
    color: ElementColor,
) -> Result<SectionClipboard, Invalid> {
    crate::edit::name_valid(&name)?;
    let length_raw = end
        .raw()
        .checked_sub(start.raw())
        .filter(|&len| len > 0)
        .ok_or(Invalid("arrangement section range must be positive"))?;
    let length = BeatTime::from_raw(length_raw);
    let old_tempo = Arc::clone(&project.tempo_map);
    let start_frame = old_tempo.beat_to_frame(start)?;
    let end_frame = old_tempo.beat_to_frame(end)?;
    let frame_length = end_frame
        .checked_sub(start_frame)
        .filter(|&len| len > 0)
        .ok_or(Invalid(
            "section interval must contain at least one audio frame",
        ))?;

    let tempo_start = old_tempo.tempo_at(start);
    let mut tempo_points = Vec::new();
    for point in old_tempo.points() {
        if start < point.beat() && point.beat() < end {
            tempo_points
                .try_reserve(1)
                .map_err(|_| Invalid("could not reserve section tempo capture"))?;
            tempo_points.push(TempoPoint::new(
                BeatTime::from_raw(point.beat().raw() - start.raw()),
                point.tempo(),
            ));
        }
    }

    let meter_start = project.meter_map.meter_at(start);
    let mut meter_points = Vec::new();
    for point in project.meter_map.points() {
        if start <= point.beat() && point.beat() < end {
            meter_points
                .try_reserve(1)
                .map_err(|_| Invalid("could not reserve section meter capture"))?;
            meter_points.push((
                BeatTime::from_raw(point.beat().raw() - start.raw()),
                point.meter(),
                point.beat() != BeatTime::ZERO,
            ));
        }
    }

    let mut assets: Vec<(AssetId, Asset)> = Vec::new();
    let mut seen_assets = std::collections::HashSet::new();
    let mut tracks = Vec::new();
    tracks
        .try_reserve_exact(project.tracks.len())
        .map_err(|_| Invalid("could not reserve section track capture"))?;

    let mut remaining_expansion = crate::midi_note_capacity();
    for track in &project.tracks {
        let mut audio = Vec::new();
        for clip in track.clips() {
            let clip_end = clip
                .start()
                .checked_add(clip.duration())
                .ok_or(Invalid("audio section clip end overflow"))?;
            let s_fenced = audio_fence(clip, clip_end, start_frame);
            let e_fenced = audio_fence(clip, clip_end, end_frame);
            let a = clip.start().max(s_fenced);
            let b = clip_end.min(e_fenced);
            if !old_tempo.keep_frame_fragment(a, b, clip.duration())? {
                continue;
            }
            let mut root = clip.clone();
            root.freeze_processing(&old_tempo)?;
            let fragment =
                crate::edit::retained_audio_fragment(&root, a, b, clip.id(), &old_tempo)?;
            let frame_offset = if a == s_fenced {
                0
            } else {
                a.checked_sub(start_frame)
                    .ok_or(Invalid("section audio capture offset underflow"))?
            };
            let musical_beat_offset = fragment
                .audio_edit()
                .and_then(|edit| edit.live_musical_start())
                .map(|musical_start| {
                    let source_beat = if a == s_fenced { start } else { musical_start };
                    source_beat
                        .raw()
                        .checked_sub(start.raw())
                        .map(BeatTime::from_raw)
                        .ok_or(Invalid("section audio beat offset underflow"))
                })
                .transpose()?;
            project.capture_clip_assets(clip, &mut seen_assets, &mut assets)?;
            audio
                .try_reserve(1)
                .map_err(|_| Invalid("could not reserve section audio capture"))?;
            audio.push(CapturedAudio {
                clip: fragment,
                frame_offset,
                musical_beat_offset,
            });
        }

        let mut midi = Vec::new();
        for clip in track.midi_clips() {
            let clip_start = clip.start().raw();
            let clip_end = clip_start
                .checked_add(clip.length().raw())
                .ok_or(Invalid("midi section clip end overflow"))?;
            let a = clip_start.max(start.raw());
            let b = clip_end.min(end.raw());
            if !crate::clip_length::keep_beat_fragment(a, b, clip.length()) {
                continue;
            }
            let fragment = if a == clip_start {
                clip.retained_prefix(BeatTime::from_raw(b - a))?
            } else {
                let fragment =
                    crate::midi::materialize_section_range(clip, a, b, remaining_expansion)?;
                remaining_expansion -= fragment.notes().len();
                fragment
            };
            midi.try_reserve(1)
                .map_err(|_| Invalid("could not reserve section midi capture"))?;
            midi.push(CapturedMidi {
                clip: fragment,
                cut_source: (a != clip_start).then(|| Box::new(clip.clone())),
                beat_offset: BeatTime::from_raw(a - start.raw()),
            });
        }

        let gain_base_present = !track.gain_lane.base().is_empty();
        let gain_start =
            super::reorder::base_value(track.gain_lane.base(), track.gain, start, false);
        let gain_end_incoming =
            super::reorder::base_value(track.gain_lane.base(), track.gain, end, true).0;
        let mut gain_points = Vec::new();
        for point in track.gain_lane.base() {
            if start < point.beat && point.beat < end {
                gain_points
                    .try_reserve(1)
                    .map_err(|_| Invalid("could not reserve section gain capture"))?;
                gain_points.push(GainPoint {
                    beat: BeatTime::from_raw(point.beat.raw() - start.raw()),
                    ..*point
                });
            }
        }
        let mut gain_spans = Vec::new();
        for span in track.gain_lane.spans() {
            let a = span.start.max(start);
            let b = span.end.min(end);
            if a >= b {
                continue;
            }
            let fragment = span
                .fragment(a, b)?
                .placed(BeatTime::from_raw(a.raw() - start.raw()))?;
            gain_spans
                .try_reserve(1)
                .map_err(|_| Invalid("could not reserve section gain touch capture"))?;
            gain_spans.push(fragment);
        }

        let focal_ranges = crate::focal_points::capture_ranges(track.focal_ranges(), start, end);
        let mixer_and_mutes = super::mixer_and_mutes::capture_track_mixer_and_mutes(
            track,
            start,
            end,
            start_frame,
            end_frame,
        );

        tracks.push(CapturedTrack {
            track: track.id(),
            audio,
            midi,
            focal_ranges,
            gain_base_present,
            gain_start,
            gain_end_incoming,
            gain_points,
            gain_spans,
            mixer_and_mutes,
        });
    }

    let mut locators = Vec::new();
    for locator in project.arrangement_locators() {
        if start_frame <= locator.frame() && locator.frame() < end_frame {
            locators
                .try_reserve(1)
                .map_err(|_| Invalid("could not reserve section locator capture"))?;
            locators.push((locator.frame() - start_frame, locator.clone()));
        }
    }

    let device_automation =
        crate::device_automation::arrangement::capture_section(project, start, end)?;

    Ok(SectionClipboard {
        sample_rate: project.sample_rate(),
        name,
        color,
        scenes: Vec::new(),
        length,
        frame_length,
        tempo_start,
        tempo_points,
        meter_start,
        meter_points,
        assets,
        tracks,
        locators,
        device_automation,
    })
}

fn silence_clipboard(
    project: &Project,
    start: BeatTime,
    length: BeatTime,
    name: String,
    color: ElementColor,
) -> Result<SectionClipboard, Invalid> {
    crate::edit::name_valid(&name)?;
    if length == BeatTime::ZERO {
        return Err(Invalid("inserted time length must be positive"));
    }
    let end = BeatTime::from_raw(
        start
            .raw()
            .checked_add(length.raw())
            .ok_or(Invalid("inserted time end overflow"))?,
    );
    let tempo_start = project.tempo_map.tempo_at(start);
    let meter_start = project.meter_map.meter_at(start);
    let start_frame = project.tempo_map.beat_to_frame(start)?;
    let mut dummy = SectionClipboard {
        sample_rate: project.sample_rate(),
        name,
        color,
        scenes: Vec::new(),
        length,
        frame_length: 1,
        tempo_start,
        tempo_points: Vec::new(),
        meter_start,
        meter_points: Vec::new(),
        assets: Vec::new(),
        tracks: Vec::new(),
        locators: Vec::new(),
        device_automation: crate::device_automation::arrangement::CapturedDeviceAutomation::default(
        ),
    };
    let new_tempo = pasted_tempo(&project.tempo_map, &dummy, start, end)?;
    let frame_length = new_tempo
        .beat_to_frame(end)?
        .checked_sub(start_frame)
        .filter(|&len| len > 0)
        .ok_or(Invalid(
            "inserted time must contain at least one audio frame",
        ))?;
    dummy.frame_length = frame_length;
    Ok(dummy)
}

pub(super) fn duplicate_time(
    project: &mut Project,
    start: BeatTime,
    end: BeatTime,
    name: String,
    color: ElementColor,
    gap_name: String,
    gap_color: ElementColor,
) -> Result<Created, Invalid> {
    let mut captured = capture_interval(project, start, end, name, color)?;
    captured.scenes = super::scene_time::captured(project, start, end)?;
    paste(project, &captured, end, gap_name, gap_color)
}

pub(super) fn preview_duplicate_time(
    project: &Project,
    start: BeatTime,
    end: BeatTime,
    name: &str,
    color: ElementColor,
    gap_name: &str,
    gap_color: ElementColor,
) -> Result<SectionSplicePreview, Invalid> {
    crate::edit::name_valid(name)?;
    let length = BeatTime::from_raw(
        end.raw()
            .checked_sub(start.raw())
            .filter(|&len| len > 0)
            .ok_or(Invalid("arrangement section range must be positive"))?,
    );
    let captured = silence_clipboard(project, start, length, name.into(), color)?;
    // Preserve interior tempo points of [start, end) in the metadata preview.
    let mut preview_clip = captured;
    preview_clip.scenes = super::scene_time::captured(project, start, end)?;
    preview_clip.tempo_start = project.tempo_map.tempo_at(start);
    for point in project.tempo_map.points() {
        if start < point.beat() && point.beat() < end {
            preview_clip
                .tempo_points
                .try_reserve(1)
                .map_err(|_| Invalid("could not reserve duplicate time tempo preview"))?;
            preview_clip.tempo_points.push(TempoPoint::new(
                BeatTime::from_raw(point.beat().raw() - start.raw()),
                point.tempo(),
            ));
        }
    }
    preview(project, &preview_clip, end, gap_name, gap_color)
}

pub(super) fn insert_time(
    project: &mut Project,
    start: BeatTime,
    length: BeatTime,
    name: String,
    color: ElementColor,
    gap_name: String,
    gap_color: ElementColor,
) -> Result<Created, Invalid> {
    let empty = silence_clipboard(project, start, length, name, color)?;
    paste(project, &empty, start, gap_name, gap_color)
}

pub(super) fn preview_insert_time(
    project: &Project,
    start: BeatTime,
    length: BeatTime,
    name: &str,
    color: ElementColor,
    gap_name: &str,
    gap_color: ElementColor,
) -> Result<SectionSplicePreview, Invalid> {
    let empty = silence_clipboard(project, start, length, name.into(), color)?;
    preview(project, &empty, start, gap_name, gap_color)
}

mod paste;
use paste::pasted_tempo;
pub(super) use paste::{paste, preview};
#[cfg(test)]
mod tests;
