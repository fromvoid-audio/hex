//! Background reads from decoded Arrangement sources.
use super::{EditorView, playback_pages, refresh::AudioFrame};
use gpui::Context;
use hex_project::{AssetId, AudioViewProjection, Clip, Project};
use hex_session::AudioSourceBinding;
use std::{
    collections::BTreeMap,
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

// Up to 16 MiB of contiguous stereo audio at a 4 KiB stride, shared by
// all tracks. Fragmented clips spend the same budget on their endpoints.
const MAX_READS: usize = 4096;

#[derive(Default)]
pub(super) struct ReadAhead {
    checked: Option<Instant>,
    last: Option<Window>,
    busy: Arc<AtomicBool>,
}

struct Window {
    generation: u64,
    revision: u64,
    position: u64,
    playing: bool,
    at: Instant,
}

impl EditorView {
    pub(super) fn warm_arrangement(&mut self, frame: AudioFrame, now: Instant, cx: &Context<Self>) {
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let ahead = &self.audio_pub.read_ahead;
        if frame.shutdown_complete
            || frame.device_fault
            || state
                .canonical_audio_source
                .as_ref()
                .is_none_or(|s| s.sources().is_empty())
            || ahead.busy.load(Ordering::Relaxed)
            || ahead
                .checked
                .is_some_and(|at| now.saturating_duration_since(at) < Duration::from_millis(100))
        {
            return;
        }
        // While stopped the reported position may be far from the next Play.
        // Resolve its marker only on this slower cadence, never per repaint.
        let position = if frame.playing {
            frame.position
        } else {
            self.playback_start_frame()
        };
        let horizon = u64::from(state.project.sample_rate().min(192_000)) / 2;
        let ahead = &mut self.audio_pub.read_ahead;
        ahead.checked = Some(now);
        if ahead.last.as_ref().is_some_and(|last| {
            last.generation == self.project_generation
                && last.revision == state.revision
                && last.playing == frame.playing
                && now.saturating_duration_since(last.at) < Duration::from_secs(2)
                && (last.position == position
                    || (frame.playing
                        && position > last.position
                        && position - last.position < horizon / 2))
        }) {
            return;
        }
        ahead.last = Some(Window {
            generation: self.project_generation,
            revision: state.revision,
            position,
            playing: frame.playing,
            at: now,
        });
        // Only this editor schedules work. A queued job must not keep an old
        // document alive or hold up a transport command.
        let state = Arc::downgrade(state);
        let busy = Arc::clone(&ahead.busy);
        busy.store(true, Ordering::Relaxed);
        cx.background_executor()
            .spawn(async move {
                if let Some(state) = state.upgrade()
                    && let Some(source) = &state.canonical_audio_source
                {
                    visit(
                        &state.project,
                        source.sources(),
                        position,
                        horizon,
                        |sample| {
                            std::hint::black_box(sample);
                        },
                    );
                }
                busy.store(false, Ordering::Relaxed);
            })
            .detach();
    }
}

fn visit(
    project: &Project,
    sources: &BTreeMap<AssetId, AudioSourceBinding>,
    position: u64,
    horizon: u64,
    mut touch: impl FnMut([f32; 2]),
) {
    // An absolute start at or beyond the loop end continues linearly.
    let region = project
        .loop_region()
        .filter(|r| r.enabled() && position < r.end())
        .map(|r| r.start()..r.end());
    let mut remaining = MAX_READS;
    for window in playback_pages::spans(u64::MAX, position, horizon, region) {
        if window.is_empty() {
            continue;
        }
        for clip in project.tracks().iter().flat_map(|track| track.clips()) {
            let start = window.start.max(clip.start());
            let stop = window.end.min(clip.start().saturating_add(clip.duration()));
            if start >= stop || !clip.active() {
                continue;
            }
            let Some(AudioSourceBinding::Resident(audio)) = sources.get(&clip.asset()) else {
                continue;
            };
            let offset = clip.source_offset();
            let length = clip.source_length();
            let frames = audio.frames();
            if length == 0 || offset.saturating_add(length) > frames.len() as u64 {
                continue;
            }
            let frames = &frames[offset as usize..(offset + length) as usize];
            for span in source_spans(project, clip, start..stop) {
                for sample in playback_pages::page_samples(frames, span).take(remaining) {
                    touch(sample);
                    remaining -= 1;
                }
                if remaining == 0 {
                    return;
                }
            }
        }
    }
}

fn source_spans(project: &Project, clip: &Clip, window: Range<u64>) -> [Range<u64>; 2] {
    if let Some(edit) = clip.audio_edit() {
        if edit.is_direct_frame_view() {
            return AudioViewProjection::new(clip, project.tempo_map())
                .and_then(|view| view.root_ranges_for_frames(window))
                .unwrap_or_default()
                .map(Option::unwrap_or_default);
        }
        // Prepared transforms have their own backing. Only direct raw
        // playback can benefit from reading the original source.
        if edit.direct_frame_event_gain(clip).is_none()
            && !edit.is_long_inactive_warp_root(clip.duration())
        {
            return Default::default();
        }
    }
    let length = clip.source_length();
    let mut cursor = window.start - clip.start();
    if clip.looping() {
        cursor = (cursor % length + clip.source_phase()) % length;
    }
    playback_pages::spans(
        length,
        cursor,
        window.end - window.start,
        clip.looping().then_some(0..length),
    )
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::*;
    use hex_project::{ClipCommand, Editor, TrackCommand};

    fn fixture() -> (
        Editor,
        BTreeMap<AssetId, AudioSourceBinding>,
        hex_project::ClipId,
    ) {
        let (project, _, _, id) = super::super::rendered_test_fixture::audio_project();
        let audio = hex_engine::Audio::new(
            project.sample_rate(),
            (0..96_000).map(|i| [i as f32; 2]).collect(),
        )
        .unwrap();
        let sources = BTreeMap::from([(
            project.clip(id).unwrap().asset(),
            AudioSourceBinding::Resident(audio),
        )]);
        (Editor::new(project, 8).unwrap(), sources, id)
    }

    #[test]
    fn follows_the_clip_loop_after_its_first_pass() {
        let (mut editor, sources, clip) = fixture();
        editor
            .execute(
                ClipCommand::ResizeAudioClipView {
                    clip,
                    operation: hex_project::AudioViewResizeOperation::ScopeRange {
                        start: 12_000,
                        end: 24_000,
                        looping: true,
                    },
                }
                .into(),
            )
            .unwrap();
        let mut reads = Vec::new();
        visit(editor.project(), &sources, 35_990, 100, |sample| {
            reads.push(sample[0] as u64)
        });
        reads.sort_unstable();
        assert_eq!(reads, [12_000, 12_089, 23_990, 23_999]);
    }

    #[test]
    fn trims_use_the_media_offset_and_source_phase() {
        let (mut editor, sources, clip) = fixture();
        for edit in [
            ClipCommand::TrimClip {
                clip,
                start: 1_000,
                duration: 4_000,
                source_offset: 2_000,
                source_length: 4_000,
            },
            ClipCommand::SetClipLooping {
                clip,
                looping: true,
            },
            ClipCommand::SetClipSourcePhase { clip, phase: 3_990 },
        ] {
            editor.execute(edit.into()).unwrap();
        }
        let mut reads = Vec::new();
        visit(editor.project(), &sources, 950, 100, |sample| {
            reads.push(sample[0] as u64)
        });
        assert_eq!(reads, [5_990, 5_999, 2_000, 2_039]);
    }

    #[test]
    fn all_tracks_share_one_read_budget() {
        let (mut editor, sources, clip) = fixture();
        for _ in 0..24 {
            editor
                .execute(
                    ClipCommand::CopyClipToNewTrack {
                        clip,
                        name: "layer".into(),
                        before_track: None,
                        start: 0,
                        initial_gain: None,
                    }
                    .into(),
                )
                .unwrap();
        }
        let mut reads = 0;
        visit(editor.project(), &sources, 0, 96_000, |_| reads += 1);
        assert_eq!(reads, MAX_READS);
    }

    #[gpui::test]
    fn refresh_tracks_the_stopped_start_then_the_playhead_without_queueing(
        cx: &mut gpui::TestAppContext,
    ) {
        let (_files, _, editor, _) = crate::editor::drag::group_drag_ui_test::fixture(cx);
        let mut frame =
            super::super::refresh::capture_audio_frame(&hex_audio::prepared::Status::default());
        let now = Instant::now();
        editor.update(cx, |view, cx| {
            view.place_locator_play_start(49_000);
            view.observe_audio_frame_for_tick(Some(frame), false, false, now, cx);
            let ahead = &view.audio_pub.read_ahead;
            assert_eq!(ahead.last.as_ref().unwrap().position, 49_000);
            assert!(ahead.busy.load(Ordering::Relaxed));
            frame.playing = true;
            frame.position = 98_000;
            view.observe_audio_frame_for_tick(
                Some(frame),
                false,
                false,
                now + Duration::from_secs(1),
                cx,
            );
            assert_eq!(
                view.audio_pub.read_ahead.last.as_ref().unwrap().position,
                49_000
            );
        });
        cx.run_until_parked();
        editor.update(cx, |view, cx| {
            view.observe_audio_frame_for_tick(
                Some(frame),
                false,
                false,
                now + Duration::from_secs(1),
                cx,
            );
            assert_eq!(
                view.audio_pub.read_ahead.last.as_ref().unwrap().position,
                98_000
            );
        });
        cx.run_until_parked();
        editor.read_with(cx, |view, _| {
            assert!(!view.audio_pub.read_ahead.busy.load(Ordering::Relaxed))
        });
    }

    #[test]
    fn reads_only_the_upcoming_pcm_and_follows_the_transport_loop() {
        let (mut editor, sources, id) = fixture();
        let reads = |project: &Project, position| {
            let mut frames = Vec::new();
            visit(project, &sources, position, 100, |sample| {
                frames.push(sample[0] as u64)
            });
            frames
        };
        assert_eq!(reads(editor.project(), 95_990), [95_990, 95_999]);
        assert!(reads(editor.project(), 96_000).is_empty());
        editor
            .execute(
                TrackCommand::SetLoopRegion {
                    start: 5_000,
                    end: 6_000,
                    enabled: true,
                }
                .into(),
            )
            .unwrap();
        assert_eq!(reads(editor.project(), 5_990), [5_990, 5_999, 5_000, 5_089]);
        // Starting beyond a scope's end plays forward.
        assert_eq!(reads(editor.project(), 7_000), [7_000, 7_099]);
        editor
            .execute(
                ClipCommand::SetClipActive {
                    clip: id,
                    active: false,
                }
                .into(),
            )
            .unwrap();
        assert!(reads(editor.project(), 5_990).is_empty());
    }
}
