//! Map waveform display intervals to source frames and cached peak ranges.
use hex_project::{Clip, ClipFade};
use hex_session::CachedOverrange as Overrange;
use hex_session::{CachedPeak, CachedWaveform};
use std::ops::Range;

/// A display column can touch at most two source intervals at a loop wrap.
/// Keep these intervals on the stack rather than allocating a vector per column.
#[derive(Default)]
pub(super) struct SourceRanges {
    ranges: [Range<usize>; 2],
    len: usize,
}
impl SourceRanges {
    pub(super) fn as_slice(&self) -> &[Range<usize>] {
        &self.ranges[..self.len]
    }
    #[cfg(all(test, feature = "ui-unit-tier"))]
    fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// Iterate ordered active timeline intervals and their corresponding source
/// intervals. Unlike peak summaries, repeated source cycles are not collapsed:
/// each occurrence retains the timeline coordinates needed by a changing fade.
/// Rejects transformed/invalid clips and active spans beyond `max_frames` before
/// iteration. Empty or silent intersections produce an empty iterator.
pub(super) fn timeline_source_runs_at(
    clip: &Clip,
    timeline_origin: u64,
    visible: Range<u64>,
    available_frames: usize,
    max_frames: usize,
) -> Option<impl Iterator<Item = (Range<u64>, Range<usize>)>> {
    let source_length = clip.source_length();
    let source_end = clip.source_offset().checked_add(source_length)?;
    let clip_end = timeline_origin.checked_add(clip.duration())?;
    if clip.audio_edit().is_some()
        || source_length == 0
        || source_end > u64::try_from(available_frames).ok()?
        || visible.start > visible.end
    {
        return None;
    }
    let start = visible.start.max(timeline_origin).min(clip_end);
    let end = visible.end.min(clip_end).max(start);
    let mut relative_start = start - timeline_origin;
    let mut relative_end = end - timeline_origin;
    if !clip.looping() {
        relative_start = relative_start.min(source_length);
        relative_end = relative_end.min(source_length);
    }
    let mut remaining = relative_end - relative_start;
    if remaining > u64::try_from(max_frames).ok()? {
        return None;
    }
    let mut timeline = timeline_origin.checked_add(relative_start)?;
    let mut phase = if clip.looping() {
        ((u128::from(clip.source_phase() % source_length)
            + u128::from(relative_start % source_length))
            % u128::from(source_length)) as u64
    } else {
        relative_start
    };
    let source_offset = clip.source_offset();
    Some(std::iter::from_fn(move || {
        if remaining == 0 {
            return None;
        }
        let length = remaining.min(source_length - phase);
        let timeline_end = timeline + length;
        // The validated source end is at most available_frames, a usize.
        let source_start = (source_offset + phase) as usize;
        let source_end = source_start + length as usize;
        let run = (timeline..timeline_end, source_start..source_end);
        timeline = timeline_end;
        remaining -= length;
        phase = 0;
        Some(run)
    }))
}

/// Query the actual gained samples of a plain clip, retaining the timeline
/// position of every loop occurrence. `None` means the decision is unavailable,
/// not that the interval is below full scale.
pub(super) fn bounded_clip_overrange(
    waveform: &CachedWaveform,
    clip: &Clip,
    timeline_origin: u64,
    visible: Range<u64>,
    gain_override: Option<f32>,
    fade: Option<(u64, ClipFade)>,
    max_frames: usize,
) -> Option<Overrange> {
    let runs = timeline_source_runs_at(
        clip,
        timeline_origin,
        visible,
        waveform.source_frames(),
        max_frames,
    )?;
    let mut result = Overrange::default();
    let clip_gain = gain_override.unwrap_or_else(|| clip.gain().linear());
    if !clip_gain.is_finite() || clip_gain < 0.0 {
        return None;
    }
    for (timeline, source) in runs {
        let start = source.start;
        let next = waveform.bounded_overrange(source.clone(), source.len(), |frame| {
            let elapsed = u64::try_from(frame.checked_sub(start)?).ok()?;
            let position = timeline.start.checked_add(elapsed)?;
            let gain = match fade {
                Some((fade_start, fade)) => fade.gain_at(position.checked_sub(fade_start)?),
                None => 1.0,
            };
            Some((gain, clip_gain))
        })?;
        for channel in 0..2 {
            result.positive[channel] |= next.positive[channel];
            result.negative[channel] |= next.negative[channel];
        }
    }
    Some(result)
}

pub(super) struct ClipDetailOverrange<'a> {
    pub waveform: &'a CachedWaveform,
    pub clip: &'a Clip,
    pub timeline_origin: u64,
    pub visible: Range<u64>,
    pub gain_override: Option<f32>,
    pub fade: Option<ClipFade>,
    pub window_start: u64,
    pub total_source_frames: usize,
    pub max_frames: usize,
}

/// Same as [`bounded_clip_overrange`], translated into a bounded detail window
/// covering `[window_start .. window_start + waveform.source_frames())` of the
/// full `total_source_frames` source.
pub(super) fn bounded_clip_detail_overrange(query: ClipDetailOverrange<'_>) -> Option<Overrange> {
    let ClipDetailOverrange {
        waveform,
        clip,
        timeline_origin,
        visible,
        gain_override,
        fade,
        window_start,
        total_source_frames,
        max_frames,
    } = query;
    let window_start = usize::try_from(window_start).ok()?;
    let runs = timeline_source_runs_at(
        clip,
        timeline_origin,
        visible,
        total_source_frames,
        max_frames,
    )?;
    let mut result = Overrange::default();
    let clip_gain = gain_override.unwrap_or_else(|| clip.gain().linear());
    if !clip_gain.is_finite() || clip_gain < 0.0 {
        return None;
    }
    for (timeline, source) in runs {
        let local_start = source.start.checked_sub(window_start)?;
        let local_end = source.end.checked_sub(window_start)?;
        if local_end > waveform.source_frames() {
            return None;
        }
        let next = waveform.bounded_overrange(
            local_start..local_end,
            local_end - local_start,
            |frame| {
                let elapsed = u64::try_from(frame.checked_sub(local_start)?).ok()?;
                let position = timeline.start.checked_add(elapsed)?;
                let gain = match fade {
                    Some(fade) => fade.gain_at(position.checked_sub(clip.start())?),
                    None => 1.0,
                };
                Some((gain, clip_gain))
            },
        )?;
        for channel in 0..2 {
            result.positive[channel] |= next.positive[channel];
            result.negative[channel] |= next.negative[channel];
        }
    }
    Some(result)
}

/// Map a visible timeline interval to its active source region, splitting at a loop wrap.
#[cfg(all(test, feature = "ui-unit-tier"))]
fn timeline_source_ranges(
    clip: &Clip,
    visible: Range<u64>,
    available_frames: usize,
) -> SourceRanges {
    timeline_source_ranges_at(clip, clip.start(), visible, available_frames)
}

/// Compute the bounding source range `[min_start..max_end)` touched by `clip`
/// inside `visible`, or `None` if empty or wider than the detail window budget.
pub(super) fn visible_clip_source_span(
    clip: &Clip,
    timeline_origin: u64,
    visible: Range<u64>,
    available_frames: usize,
) -> Option<(u64, u64)> {
    let ranges = timeline_source_ranges_at(clip, timeline_origin, visible, available_frames);
    let mut min_start = usize::MAX;
    let mut max_end = 0usize;
    for src in ranges.as_slice() {
        min_start = min_start.min(src.start);
        max_end = max_end.max(src.end);
    }
    if min_start >= max_end {
        return None;
    }
    let span = max_end - min_start;
    (span <= hex_session::MAX_WAVEFORM_DETAIL_WINDOW_FRAMES)
        .then_some((min_start as u64, max_end as u64))
}

pub(super) fn timeline_source_ranges_at(
    clip: &Clip,
    timeline_origin: u64,
    visible: Range<u64>,
    available_frames: usize,
) -> SourceRanges {
    // Transformed audio has a prepared root projection. An original asset peak
    // map cannot describe it, including not-yet-prepared drag/trim previews.
    if clip.audio_edit().is_some() {
        return SourceRanges::default();
    }
    let Some(clip_end) = timeline_origin.checked_add(clip.duration()) else {
        return SourceRanges::default();
    };
    let Some(source_end) = clip.source_offset().checked_add(clip.source_length()) else {
        return SourceRanges::default();
    };
    if clip.source_length() == 0
        || source_end > available_frames as u64
        || visible.start >= visible.end
    {
        return SourceRanges::default();
    }
    let start = visible.start.max(timeline_origin);
    let end = visible.end.min(clip_end);
    if start >= end {
        return SourceRanges::default();
    }
    let span = end - start;
    let mut ranges = SourceRanges::default();
    if clip.looping() && span >= clip.source_length() {
        push_source_range(
            &mut ranges,
            clip.source_offset(),
            source_end,
            available_frames,
        );
        return ranges;
    }
    if let Some(runs) = timeline_source_runs_at(
        clip,
        timeline_origin,
        start..end,
        available_frames,
        usize::MAX,
    ) {
        for (_, source) in runs {
            push_source_range(
                &mut ranges,
                source.start as u64,
                source.end as u64,
                available_frames,
            );
        }
    }
    ranges
}

pub(super) fn push_source_range(
    ranges: &mut SourceRanges,
    start: u64,
    end: u64,
    available_frames: usize,
) {
    let (Ok(start), Ok(end)) = (usize::try_from(start), usize::try_from(end)) else {
        return;
    };
    if start < end
        && end <= available_frames
        && let Some(slot) = ranges.ranges.get_mut(ranges.len)
    {
        *slot = start..end;
        ranges.len += 1;
    }
}

pub(super) fn aggregate_peaks(
    waveform: &CachedWaveform,
    start: usize,
    end: usize,
) -> Option<[CachedPeak; 2]> {
    waveform.peaks_for_frames(start, end)
}

pub(super) fn aggregate_ranges(
    waveform: &CachedWaveform,
    ranges: &[Range<usize>],
) -> Option<[CachedPeak; 2]> {
    aggregate_ranges_with_detail(waveform, ranges, 0)
}

/// Refine resident ranges using O(log N) interior bins plus bounded exact PCM
/// on the two partial boundary edges, preventing neighboring-bin transient bleed.
pub(super) fn aggregate_ranges_with_detail(
    waveform: &CachedWaveform,
    ranges: &[Range<usize>],
    budget: usize,
) -> Option<[CachedPeak; 2]> {
    let mut merged = None;
    let per_range_budget = budget / ranges.len().max(1);
    for range in ranges {
        let span = range.end.saturating_sub(range.start);
        let peaks = if budget > 0 && span > 64 {
            waveform
                .bounded_exact_peaks_for_frames(range.start, range.end, per_range_budget)
                .or_else(|| aggregate_peaks(waveform, range.start, range.end))?
        } else {
            aggregate_peaks(waveform, range.start, range.end)?
        };
        if let Some(current) = merged.as_mut() {
            let current: &mut [CachedPeak; 2] = current;
            for channel in 0..2 {
                current[channel].min = current[channel].min.min(peaks[channel].min);
                current[channel].max = current[channel].max.max(peaks[channel].max);
            }
        } else {
            merged = Some(peaks);
        }
    }
    merged
}

#[cfg(all(test, feature = "ui-unit-tier"))]
mod tests {
    use super::*;
    use hex_project::{Command, Created, Editor, Project};

    fn peak(value: f32) -> CachedPeak {
        CachedPeak {
            min: value,
            max: value,
        }
    }

    fn clip(start: u64, duration: u64, offset: u64, length: u64, looping: bool) -> Clip {
        let mut editor = Editor::new(Project::new(48_000).expect("project"), 2).expect("editor");
        let Created::Imported { track, asset, .. } = editor
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: "track".into(),
                path: "audio.wav".into(),
                sample_rate: 48_000,
                frames: 32,
            }))
            .expect("media import")
        else {
            panic!("unexpected import result");
        };
        let Created::Clip(id) = editor
            .execute(Command::from(hex_project::ClipCommand::PlaceClip {
                track,
                asset,
                start,
                duration,
                source_offset: offset,
                source_length: length,
                looping,
            }))
            .expect("place clip")
        else {
            panic!("unexpected clip result");
        };
        editor.project().clip(id).expect("clip").clone()
    }

    fn trimmed_loop_after_left_trim() -> Clip {
        let mut editor = Editor::new(Project::new(48_000).expect("project"), 4).expect("editor");
        let Created::Imported { track, asset, .. } = editor
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: "track".into(),
                path: "loop.wav".into(),
                sample_rate: 48_000,
                frames: 32,
            }))
            .expect("media import")
        else {
            panic!("unexpected import result");
        };
        let Created::Clip(id) = editor
            .execute(Command::from(hex_project::ClipCommand::PlaceClip {
                track,
                asset,
                start: 100,
                duration: 20,
                source_offset: 10,
                source_length: 4,
                looping: true,
            }))
            .expect("place loop")
        else {
            panic!("unexpected clip result");
        };
        editor
            .execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
                clip: id,
                edge: hex_project::TrimEdge::Left,
                frame: 101,
            }))
            .expect("trim loop");
        editor.project().clip(id).expect("trimmed loop").clone()
    }

    #[test]
    fn cached_queries_preserve_signed_extrema_across_uneven_bins() {
        let waveform = CachedWaveform::from_peaks(
            11,
            vec![
                [peak(0.0), peak(0.0)],
                [peak(0.2), peak(0.2)],
                [peak(0.8), peak(0.8)],
            ],
        )
        .expect("valid cache");
        assert_eq!(aggregate_peaks(&waveform, 0, 4).unwrap()[0].max, 0.0);
        assert_eq!(aggregate_peaks(&waveform, 4, 7).unwrap()[0].max, 0.2);
        assert_eq!(aggregate_peaks(&waveform, 7, 11).unwrap()[0].max, 0.8);
        assert_eq!(waveform.cached_bin_count(), 6);
    }

    #[test]
    fn narrow_loop_ranges_refine_within_budget_and_fall_back_without_pcm() {
        let mut samples = vec![[0.0, 0.0]; 4_096];
        samples[1_200] = [1.0, -1.0];
        let audio = hex_engine::Audio::new(48_000, samples).unwrap();
        let waveform = hex_media::waveform::summarize(&audio, 4).unwrap();
        let ranges = [1_024..1_100, 1_300..1_376];
        let exact = aggregate_ranges_with_detail(&waveform, &ranges, 152).unwrap();
        assert_eq!(exact[0].max, 0.0);
        let fallback = aggregate_ranges_with_detail(&waveform, &ranges, 0).unwrap();
        assert_eq!(fallback[0].max, 1.0);
        let peak_only = CachedWaveform::from_peaks(4_096, waveform.bins().to_vec()).unwrap();
        assert_eq!(
            aggregate_ranges_with_detail(&peak_only, &ranges, 152),
            Some(fallback)
        );
        let invalid = Range { start: 20, end: 10 };
        assert!(
            aggregate_ranges_with_detail(&waveform, std::slice::from_ref(&invalid), 152).is_none()
        );
    }

    #[test]
    fn display_group_merges_all_bins_to_keep_transient_extrema() {
        let waveform = CachedWaveform::from_peaks(
            12,
            vec![
                [peak(0.0), peak(0.0)],
                [
                    CachedPeak {
                        min: -1.0,
                        max: 0.9,
                    },
                    peak(0.7),
                ],
                [peak(0.0), peak(0.0)],
            ],
        )
        .expect("valid cache");
        let peaks = aggregate_peaks(&waveform, 0, 12).expect("nonempty group");
        assert_eq!(peaks[0].min, -1.0);
        assert_eq!(peaks[0].max, 0.9);
        assert_eq!(peaks[1].max, 0.7);
    }

    #[test]
    fn cropped_one_shot_maps_only_its_visible_active_source_frames() {
        assert_eq!(
            timeline_source_ranges(&clip(100, 20, 10, 8, false), 105..118, 32).as_slice(),
            std::slice::from_ref(&(15..18))
        );
        assert!(timeline_source_ranges(&clip(100, 20, 10, 8, false), 108..116, 32).is_empty());
    }

    #[test]
    fn cropped_loop_maps_phase_and_splits_at_wrap() {
        assert_eq!(
            timeline_source_ranges(&clip(100, 20, 10, 4, true), 102..105, 32).as_slice(),
            &[12..14, 10..11]
        );
        assert_eq!(
            timeline_source_ranges(&clip(100, 20, 10, 4, true), 101..106, 32).as_slice(),
            std::slice::from_ref(&(10..14))
        );
    }

    #[test]
    fn waveform_detail_span_covers_partial_and_repeated_source_cycles() {
        let c = clip(100, 262_144, 10, 4, true);
        for (timeline, expected) in [
            (0..99, None),
            (100..101, Some((10, 11))),
            (102..105, Some((10, 14))),
            (100..262_244, Some((10, 14))),
        ] {
            assert_eq!(visible_clip_source_span(&c, 100, timeline, 32), expected);
        }
        assert_eq!(visible_clip_source_span(&c, 100, 100..109, 13), None);
    }

    #[test]
    fn source_runs_keep_each_trimmed_loop_occurrence_and_timeline_position() {
        let clip = trimmed_loop_after_left_trim();
        let runs = timeline_source_runs_at(&clip, clip.start(), 99..113, 32, 12)
            .expect("within budget")
            .collect::<Vec<_>>();
        assert_eq!(
            runs,
            vec![
                (101..104, 11..14),
                (104..108, 10..14),
                (108..112, 10..14),
                (112..113, 10..11)
            ]
        );
        assert!(timeline_source_runs_at(&clip, clip.start(), 99..113, 32, 11).is_none());
        assert!(timeline_source_runs_at(&clip, clip.start(), 101..104, 13, 3).is_none());
    }

    #[test]
    fn source_runs_clip_one_shots_and_skip_the_silent_tail() {
        let clip = clip(100, 20, 10, 8, false);
        let collect = |visible, budget| {
            timeline_source_runs_at(&clip, 100, visible, 32, budget)
                .expect("valid mapping")
                .collect::<Vec<_>>()
        };
        assert_eq!(collect(95..104, 4), vec![(100..104, 10..14)]);
        assert_eq!(collect(105..120, 3), vec![(105..108, 15..18)]);
        assert!(collect(108..120, 0).is_empty());
        assert!(collect(1..2, 0).is_empty());
        assert!(timeline_source_runs_at(&clip, 100, 105..120, 32, 2).is_none());
        assert!(
            timeline_source_runs_at(
                &clip,
                100,
                Range {
                    start: 110,
                    end: 109
                },
                32,
                8
            )
            .is_none()
        );
        assert_eq!(
            timeline_source_runs_at(&clip, 200, 198..203, 32, 3)
                .unwrap()
                .collect::<Vec<_>>(),
            vec![(200..203, 10..13)]
        );
    }

    #[test]
    fn source_runs_refuse_transformed_audio() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
        let Created::Imported { clip, .. } = editor
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: "track".into(),
                path: "audio.wav".into(),
                sample_rate: 48_000,
                frames: 32,
            }))
            .unwrap()
        else {
            panic!("unexpected import result")
        };
        editor
            .execute(Command::from(hex_project::ClipCommand::ReverseClips(vec![
                clip,
            ])))
            .unwrap();
        let clip = editor.project().clip(clip).unwrap();
        assert!(clip.audio_edit().is_some());
        assert!(timeline_source_runs_at(clip, clip.start(), 0..8, 32, 8).is_none());
        assert!(timeline_source_ranges(clip, 0..8, 32).is_empty());
    }

    #[test]
    fn overrange_uses_each_loop_occurrence_and_its_actual_fade() {
        let clip = clip(100, 12, 10, 4, true);
        let mut samples = vec![[0.0; 2]; 32];
        samples[10] = [3.0, -3.0];
        samples[12] = [-1.0, 1.0];
        let audio = hex_engine::Audio::new(48_000, samples).unwrap();
        let waveform = hex_media::waveform::summarize(&audio, 1).unwrap();
        let fade = ClipFade::new(12, 0, 12, 0).unwrap();
        assert_eq!(
            bounded_clip_overrange(&waveform, &clip, 100, 102..103, None, None, 1),
            Some(Overrange::default()),
            "exact positive and negative full scale are not over-range"
        );
        assert_eq!(
            bounded_clip_overrange(&waveform, &clip, 100, 99..101, None, Some((100, fade)), 1),
            Some(Overrange::default()),
            "the first occurrence is silenced at its own timeline position"
        );
        assert_eq!(
            bounded_clip_overrange(&waveform, &clip, 100, 100..104, None, Some((100, fade)), 4),
            Some(Overrange::default())
        );
        assert_eq!(
            bounded_clip_overrange(&waveform, &clip, 100, 104..108, None, Some((100, fade)), 4),
            Some(Overrange {
                positive: [true, false],
                negative: [false, true]
            })
        );
        assert_eq!(
            bounded_clip_overrange(&waveform, &clip, 100, 99..112, None, Some((100, fade)), 12),
            Some(Overrange {
                positive: [true, false],
                negative: [false, true]
            })
        );
        assert_eq!(
            bounded_clip_overrange(&waveform, &clip, 100, 100..112, None, Some((100, fade)), 11),
            None
        );
        let peaks_only = CachedWaveform::from_peaks(32, waveform.bins().to_vec()).unwrap();
        assert_eq!(
            bounded_clip_overrange(
                &peaks_only,
                &clip,
                100,
                100..104,
                None,
                Some((100, fade)),
                4
            ),
            None
        );
    }

    #[test]
    fn overrange_applies_the_clip_gain_after_the_fade() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
        let Created::Imported { clip, .. } = editor
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: "gain".into(),
                path: "gain.wav".into(),
                sample_rate: 48_000,
                frames: 2,
            }))
            .unwrap()
        else {
            panic!("unexpected import result")
        };
        editor
            .execute(Command::from(hex_project::ClipCommand::SetAudioClipGain {
                clip,
                millidb: 6_000,
            }))
            .unwrap();
        let clip = editor.project().clip(clip).unwrap();
        let audio = hex_engine::Audio::new(48_000, vec![[0.75, -0.75]; 2]).unwrap();
        let waveform = hex_media::waveform::summarize(&audio, 1).unwrap();
        let fade = ClipFade::new(2, 0, 2, 0).unwrap();
        assert_eq!(
            bounded_clip_overrange(&waveform, clip, 0, 0..1, None, Some((0, fade)), 1),
            Some(Overrange::default())
        );
        assert_eq!(
            bounded_clip_overrange(&waveform, clip, 0, 1..2, None, Some((0, fade)), 1),
            Some(Overrange {
                positive: [true, false],
                negative: [false, true]
            })
        );
        // Held gain preview below full scale overrides committed clip gain without mutating model.
        assert_eq!(
            bounded_clip_overrange(&waveform, clip, 0, 1..2, Some(1.0), Some((0, fade)), 1),
            Some(Overrange::default())
        );
    }

    #[test]
    fn cropped_loop_waveform_uses_trimmed_source_phase_for_transients() {
        let clip = trimmed_loop_after_left_trim();
        assert_eq!(clip.start(), 101);
        assert_eq!(clip.source_phase(), 1);
        let ranges = timeline_source_ranges(&clip, 103..106, 32);
        assert_eq!(ranges.as_slice(), &[13..14, 10..12]);

        let waveform = CachedWaveform::from_peaks(
            32,
            (0..32)
                .map(|frame| [peak(frame as f32 / 32.0), peak(frame as f32 / 32.0)])
                .collect(),
        )
        .expect("valid cache");
        let peaks = aggregate_ranges(&waveform, ranges.as_slice()).expect("visible loop peaks");
        assert_eq!(peaks[0].max, 13.0 / 32.0);
        assert_eq!(peaks[0].min, 10.0 / 32.0);
    }

    #[test]
    fn loop_waveform_preserves_peaks_across_the_phase_wrap() {
        let waveform = CachedWaveform::from_peaks(
            6,
            vec![
                [peak(0.1), peak(0.1)],
                [peak(0.9), peak(0.2)],
                [peak(0.3), peak(0.3)],
            ],
        )
        .expect("valid cache");
        let ranges = timeline_source_ranges(&clip(0, 8, 1, 4, true), 2..4, 6);
        let peaks = aggregate_ranges(&waveform, ranges.as_slice()).expect("wrapped visible loop");
        assert_eq!(peaks[0].max, 0.9);
        assert_eq!(peaks[1].max, 0.3);
    }
}

#[cfg(test)]
mod detail_tests {
    use super::*;

    #[test]
    fn aggregate_ranges_with_detail_avoids_boundary_bleed_wider_than_leaf() {
        // 4096 frames across 16 summary bins => leaf_width = 256 frames.
        // Place sharp spikes right outside [257, 1023) inside the same boundary
        // bins (bin 1 starts at 256; bin 3 ends at 1024). A query spanning 766
        // frames (> leaf_width) must NOT bleed those neighboring spikes.
        let mut samples = vec![[0.0_f32, 0.0_f32]; 4096];
        samples[256] = [1.0, 0.9];
        samples[1023] = [-0.95, -1.0];
        let audio = hex_engine::Audio::new(48_000, samples).unwrap();
        let waveform = hex_media::waveform::summarize(&audio, 16).unwrap();

        let range = 257..1023;
        // Without detail budget, conservative bin lookup bleeds the adjacent spikes.
        let coarse = aggregate_ranges(&waveform, std::slice::from_ref(&range)).unwrap();
        assert_eq!(coarse[0].max, 1.0);
        assert_eq!(coarse[1].min, -1.0);

        // With detail budget covering the two partial edges (< 512 frames),
        // bounded_exact_peaks_for_frames eliminates the bleed completely.
        let refined =
            aggregate_ranges_with_detail(&waveform, std::slice::from_ref(&range), 1024).unwrap();
        assert_eq!(refined[0].min, 0.0);
        assert_eq!(refined[0].max, 0.0);
        assert_eq!(refined[1].min, 0.0);
        assert_eq!(refined[1].max, 0.0);
    }
}
