//! Bounded visual projection of accepted processing-root peaks through the
//! canonical placement query. This never prepares audio or owns a DSP clock.
use super::waveform::{WaveformGrid, WaveformPreview, waveform_canvas};
use super::waveform_geometry::{WaveformMapping, WaveformViewCache};
use gpui::Div;
use hex_project::{AudioViewResizeOperation, preview_audio_view_resize};
use std::{rc::Rc, sync::Arc};

mod accepted_root;
mod projection;
use accepted_root::{AcceptedLoopSourceRequest, accepted_loop_source};
pub(super) use projection::LoopProjection;

/// Draw part of a reversed clip from its processing root, beyond the edges of
/// its accepted waveform. The caller has already matched both clips' roots and
/// content windows.
pub(super) fn directed_root_waveform_view(
    request: WaveformPreview<'_>,
    visible: std::ops::Range<u64>,
    cache: Rc<WaveformViewCache>,
    grid: Option<WaveformGrid>,
) -> Option<Div> {
    let root = request.prepared?.preview_root.as_ref()?;
    let projection = Arc::new(LoopProjection {
        original: request.original.clone(),
        preview: request.preview.clone(),
        tempo: request.tempo.clone(),
        prepared: true,
        accepted_origin: root.origin,
        gain_override: None,
        retimed: false,
    });
    Some(waveform_canvas(
        Arc::clone(&root.waveform),
        WaveformMapping::Loop(projection),
        visible.start,
        visible.end,
        Some(cache),
        grid,
        request.ink,
    ))
}

pub(super) fn loop_waveform_view(
    request: WaveformPreview<'_>,
    start: u64,
    end: u64,
    cache: Rc<WaveformViewCache>,
    grid: Option<WaveformGrid>,
) -> Option<Div> {
    request.preview.audio_edit()?.placement?;
    let asset_frames = request.asset.map_or(
        request
            .original
            .source_offset()
            .checked_add(request.original.source_length())?,
        |source| source.source_frames() as u64,
    );
    let same_root = request
        .original
        .audio_edit()
        .zip(request.preview.audio_edit())
        .is_some_and(|(a, b)| super::waveform::shares_audio_preview_root(a, b));
    let captured_markers = request.original.audio_edit().is_none()
        && [
            hex_project::AudioViewProjection::new(request.preview, request.tempo)
                .ok()
                .and_then(|view| view.play_start_position().ok().flatten())
                .map(|position| AudioViewResizeOperation::PlayStart { position }),
            request.preview.audio_edit().map(|edit| {
                let (start, end) = edit.loop_bounds();
                AudioViewResizeOperation::ScopeRange {
                    start,
                    end,
                    looping: edit.is_view_looping(request.preview.looping()),
                }
            }),
            // A first scope edit on a plain clip may pin the first read
            // instead of retaining the introduction before the loop.
            request
                .preview
                .audio_edit()
                .filter(|edit| {
                    edit.is_view_looping(request.preview.looping()) && edit.repeat_lead_in.is_none()
                })
                .map(|edit| {
                    let (start, end) = edit.loop_bounds();
                    AudioViewResizeOperation::FollowScope { start, end }
                }),
            request
                .preview
                .audio_edit()
                .filter(|edit| !edit.is_view_looping(request.preview.looping()))
                .map(|edit| AudioViewResizeOperation::ClipEnd {
                    position: edit.view_end,
                }),
        ]
        .into_iter()
        .flatten()
        .any(|operation| {
            preview_audio_view_resize(request.original, request.tempo, asset_frames, operation)
                .ok()
                .as_ref()
                == Some(request.preview)
        });
    // A one-shot slide can capture a plain root or prepend empty frames.
    // Only borrow the old peaks after reproducing that exact transformation.
    let captured_slide = !same_root && !captured_markers && !request.preview.repeats() && {
        let old = request.original.audio_event_root();
        let new = request.preview.audio_edit()?;
        // A left extension can put the gate before the first read. Include
        // that silence in the signed cursor, just as the slide operation does.
        let cursor = |edit: &hex_project::AudioClipEdit| {
            i128::from(edit.view_start) + i128::from(edit.placement.map_or(0, |p| p.cycle_phase))
                - i128::from(edit.placement.map_or(0, |p| p.mode.leading_ticks()))
                - i128::from(edit.repeat_lead_in.unwrap_or(0))
        };
        let prefix = new
            .domain
            .clock
            .length()
            .saturating_sub(old.domain.clock.length());
        i64::try_from(cursor(new) - cursor(&old) - i128::from(prefix))
            .ok()
            .and_then(|ticks| {
                preview_audio_view_resize(
                    request.original,
                    request.tempo,
                    asset_frames,
                    AudioViewResizeOperation::Slide { ticks },
                )
                .ok()
            })
            .as_ref()
            == Some(request.preview)
    };
    let mut retimed = false;
    if !same_root && !captured_markers && !captured_slide {
        let endpoint = request
            .preview
            .start()
            .checked_add(request.preview.duration())?;
        let repeated = preview_audio_view_resize(
            request.original,
            request.tempo,
            asset_frames,
            AudioViewResizeOperation::RepeatOuterEnd {
                project_frame: endpoint,
            },
        )
        .ok();
        if repeated.as_ref() != Some(request.preview) {
            let edge = if request.original.start() == request.preview.start() {
                hex_project::TrimEdge::Right
            } else {
                hex_project::TrimEdge::Left
            };
            let frame = if edge == hex_project::TrimEdge::Right {
                endpoint
            } else {
                request.preview.start()
            };
            let stretched = hex_project::preview_audio_clip_stretch(
                request.original,
                edge,
                frame,
                request.tempo,
                asset_frames,
            )
            .ok()?;
            if &stretched != request.preview {
                return None;
            }
            retimed = true;
        }
    }
    let source = accepted_loop_source(AcceptedLoopSourceRequest {
        original: request.original,
        preview: request.preview,
        tempo: request.tempo,
        asset: request.asset,
        prepared: request.prepared,
    })?;
    let projection = Arc::new(LoopProjection {
        original: request.original.clone(),
        preview: request.preview.clone(),
        tempo: request.tempo.clone(),
        prepared: source.prepared,
        accepted_origin: source.origin,
        gain_override: None,
        retimed,
    });
    Some(waveform_canvas(
        source.waveform,
        WaveformMapping::Loop(projection),
        start,
        end,
        Some(cache),
        grid,
        request.ink,
    ))
}

#[cfg(all(test, feature = "ui-test-support"))]
mod marker_tests {
    use super::*;
    use hex_project::{Command, Created, Editor, Project};
    use hex_session::{CachedPeak, CachedWaveform};

    #[gpui::test]
    fn fresh_audio_marker_preview_draws_shifted_root_peaks(_cx: &mut gpui::TestAppContext) {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Imported { clip, .. } = editor
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: "marker peaks".into(),
                path: "never-opened.wav".into(),
                sample_rate: 48_000,
                frames: 8,
            }))
            .unwrap()
        else {
            panic!("audio fixture")
        };
        let original = editor.project().clip(clip).unwrap();
        let tempo = editor.project().tempo_map();
        let waveform = Arc::new(
            CachedWaveform::from_peaks(
                8,
                (0..8)
                    .map(|frame| {
                        [CachedPeak {
                            min: frame as f32 / 10.0,
                            max: frame as f32 / 10.0,
                        }; 2]
                    })
                    .collect(),
            )
            .unwrap(),
        );
        for operation in [
            AudioViewResizeOperation::Slide { ticks: -2 },
            AudioViewResizeOperation::Slide { ticks: 2 },
            AudioViewResizeOperation::PlayStart { position: 2 },
            AudioViewResizeOperation::ClipEnd { position: 6 },
            AudioViewResizeOperation::FollowScope { start: 2, end: 6 },
            AudioViewResizeOperation::ScopeRange {
                start: 2,
                end: 6,
                looping: true,
            },
        ] {
            let preview = preview_audio_view_resize(original, tempo, 8, operation).unwrap();
            assert!(
                loop_waveform_view(
                    WaveformPreview {
                        original,
                        preview: &preview,
                        tempo,
                        asset: Some(&waveform),
                        prepared: None,
                        ink: 0xffffff,
                    },
                    preview.start(),
                    preview.start() + preview.duration(),
                    Default::default(),
                    None
                )
                .is_some(),
                "first marker edit must draw a waveform without a prior prepared root"
            );
            let projection = LoopProjection {
                original: original.clone(),
                preview: preview.clone(),
                tempo: tempo.clone(),
                prepared: false,
                accepted_origin: 0,
                gain_override: None,
                retimed: false,
            };
            match operation {
                AudioViewResizeOperation::Slide { ticks } => {
                    assert_eq!(preview.duration(), 8);
                    let peaks = |frame| {
                        projection
                            .peaks_with_detail(&waveform, frame..frame + 1, 0)
                            .map(|p| p[0].max)
                    };
                    if ticks < 0 {
                        assert_eq!(peaks(1), None);
                        assert_eq!(peaks(3), Some(0.1));
                    } else {
                        assert_eq!(peaks(0), Some(0.2));
                        assert_eq!(peaks(6), None);
                    }
                }
                AudioViewResizeOperation::PlayStart { .. } => {
                    assert_eq!(preview.duration(), 6);
                    assert_eq!(
                        projection
                            .peaks_with_detail(&waveform, preview.start()..preview.start() + 1, 0)
                            .unwrap()[0]
                            .max,
                        0.2
                    );
                }
                AudioViewResizeOperation::ClipEnd { .. } => {
                    assert_eq!(preview.duration(), 6);
                    assert_eq!(
                        projection
                            .peaks_with_detail(&waveform, preview.start()..preview.start() + 1, 0)
                            .unwrap()[0]
                            .max,
                        0.0
                    );
                }
                AudioViewResizeOperation::FollowScope { .. } => {
                    assert_eq!(preview.duration(), 8);
                    for offset in [0, 4] {
                        let frame = preview.start() + offset;
                        assert_eq!(
                            projection
                                .peaks_with_detail(&waveform, frame..frame + 1, 0)
                                .unwrap()[0]
                                .max,
                            0.2
                        );
                    }
                }
                AudioViewResizeOperation::ScopeRange { .. } => {
                    // ScopeRange preserves play_start = 0 via repeat_lead_in = 2, so
                    // pass 0 plays source[0..6] and wraps to source[2..4] at frames 6..8.
                    assert_eq!(preview.duration(), 8);
                    assert_eq!(
                        projection
                            .peaks_with_detail(&waveform, preview.start()..preview.start() + 1, 0)
                            .unwrap()[0]
                            .max,
                        0.0
                    );
                    assert_eq!(
                        projection
                            .peaks_with_detail(
                                &waveform,
                                preview.start() + 6..preview.start() + 7,
                                0
                            )
                            .unwrap()[0]
                            .max,
                        0.2
                    );
                }
                _ => unreachable!(),
            }
        }
    }
}
