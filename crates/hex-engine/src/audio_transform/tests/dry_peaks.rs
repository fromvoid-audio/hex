//! Unchanged repeats must not rescan their samples on every structural edit.
use super::*;
use hex_project::{AudioViewResizeOperation, ClipCommand, ContentWindow, TrackCommand};

const BINS: usize = 64;

/// A warped loop whose repeats cross a tempo change.
fn tempo_crossing_repeat(bpm: u32) -> Clip {
    let (mut editor, clip, _) = fixture_at(16_000, 8_000, 0, 0, false);
    let settings = default_audio_warp(
        editor.project().clip(clip).unwrap(),
        editor.project().tempo_map(),
        WarpMode::RePitch,
    )
    .unwrap();
    for command in [
        Command::from(ClipCommand::SetAudioClipWarp {
            clip,
            settings: Some(settings),
        }),
        Command::from(ClipCommand::ResizeAudioClipView {
            clip,
            operation: AudioViewResizeOperation::RepeatOuterEnd {
                project_frame: 64_000,
            },
        }),
        Command::from(TrackCommand::SetTempoPoint {
            beat: BeatTime::from_raw(BeatTime::ONE.raw() * 7 / 2),
            tempo: Tempo::new(bpm * 1_000_000).unwrap(),
        }),
    ] {
        editor.execute(command).unwrap();
    }
    let project = editor.project();
    let placed = project.clip(clip).unwrap();
    let schedule = shared_loop_plan(placed, project.tempo_map())
        .unwrap()
        .and_then(|plan| plan.into_schedule())
        .unwrap();
    assert!(matches!(schedule, RepeatSchedule::Runs(_)));
    let frames = crate::audio_preparation::transformed::prepared_pcm_frames(project).unwrap();
    scheduled(ramp(frames), placed.start(), placed.duration(), schedule)
}

fn directed_repeat(phase: u64) -> Clip {
    let schedule = RepeatSchedule::DirectedFrames {
        window: ContentWindow::new(0, 40_000, true).unwrap(),
        source: 0,
        period: 7_000,
        phase,
        fade: None,
    };
    scheduled(ramp(8_000), 0, 40_000, schedule)
}

fn ramp(frames: u64) -> Audio {
    let samples = (0..frames).map(|i| [i as f32 / frames as f32; 2]).collect();
    Audio::new(16_000, samples).unwrap()
}

fn scheduled(audio: Audio, start: u64, length: u64, schedule: RepeatSchedule) -> Clip {
    Clip::new(audio, start, length, true)
        .unwrap()
        .with_musical_repeat(schedule)
        .unwrap()
}

/// Capture while permitting the entry check but interrupting any sample scan.
fn reuse(context: &AudioTransformPreparation, clip: &Clip, bins: usize) -> PeakSummary {
    context.cancel_after_polls.set(Some(1));
    let summary = context.capture_unbaked_musical_peaks(clip, bins, &mut { u64::MAX });
    context.cancel_after_polls.set(None);
    summary
}

fn scan(context: &AudioTransformPreparation, clip: &Clip, bins: usize) -> PeakSummary {
    context.capture_unbaked_musical_peaks(clip, bins, &mut { u64::MAX })
}

#[test]
fn unchanged_scheduled_repeats_skip_peak_scan() {
    for (clip, changed) in [
        (tempo_crossing_repeat(145), tempo_crossing_repeat(90)),
        (directed_repeat(0), directed_repeat(500)),
    ] {
        let context = AudioTransformPreparation::default();
        let first = scan(&context, &clip, BINS);
        assert_eq!(first.peaks.len(), BINS);
        // A recompile rebuilds an equal schedule instead of sharing its storage.
        let mut rebuilt = clip.clone();
        if let Some(RepeatSchedule::Runs(program)) =
            &mut rebuilt.metadata.as_mut().unwrap().musical_repeat
        {
            *program = Arc::new((**program).clone());
        }
        let reused = reuse(&context, &rebuilt, BINS);
        assert_eq!(reused.peaks.len(), BINS, "unchanged repeat was rescanned");
        assert_eq!(reused.peaks, first.peaks);
        assert_eq!(reused.mean_squares, first.mean_squares);

        let mut rescheduled = changed;
        rescheduled.audio = clip.audio.clone();
        assert!(reuse(&context, &rescheduled, BINS).peaks.is_empty());

        let pcm = clip.audio.as_ref().unwrap().downgrade_data();
        let mut replaced = clip.clone();
        replaced.audio = Some(ramp(clip.audio.as_ref().unwrap().frames().len() as u64));
        drop((clip, rebuilt, rescheduled));
        assert!(pcm.upgrade().is_none(), "peak cache pinned samples");
        assert!(reuse(&context, &replaced, BINS).peaks.is_empty());
    }
}

#[test]
fn full_arrangement_keeps_unchanged_peaks_through_repeated_edits() {
    const LENGTH: usize = 65_536;
    let context = AudioTransformPreparation::default();
    let audio = ramp(LENGTH as u64);
    let clip = |phase| {
        let mut clip =
            Clip::region(audio.clone(), 0, LENGTH as u64, 0, LENGTH as u64, true).unwrap();
        clip.metadata
            .get_or_insert_with(Default::default)
            .source_phase = phase;
        clip
    };
    // Four clips fill one arrangement's complete bin budget.
    let mut clips = [clip(0), clip(1), clip(2), clip(3)];
    for clip in &clips {
        scan(&context, clip, LENGTH);
    }
    // The oldest retained peaks belong to clips that never change here.
    for edit in 0..5 {
        let edited = clips.len() - 1;
        clips[edited] = clip(10 + edit as u64);
        for (index, clip) in clips.iter().enumerate() {
            if index == edited {
                scan(&context, clip, LENGTH);
            } else {
                assert_eq!(
                    reuse(&context, clip, LENGTH).peaks.len(),
                    LENGTH,
                    "edit {edit} rescanned unchanged clip {index}"
                );
            }
        }
    }
}

#[test]
fn retained_schedules_and_peaks_stay_bounded() {
    let mut cache = super::super::dry_peaks::DryPeaks::default();
    let clip = tempo_crossing_repeat(145);
    let summary = scan(&AudioTransformPreparation::default(), &clip, BINS);
    for phase in 0..8 {
        cache.insert(&clip, phase, &summary, 2);
    }
    let (entries, bins, schedule_bytes) = cache.storage();
    let repeat = clip.metadata.as_ref().unwrap().musical_repeat.as_ref();
    assert_eq!((entries, bins), (2, 2 * BINS));
    assert_eq!(schedule_bytes, 2 * repeat.unwrap().retained_bytes());
    assert!(cache.get(&clip, 5, BINS).is_none());
    assert!(cache.get(&clip, 7, BINS).is_some());
}
