use super::{
    SourceEdge, SourceWindow, adjusted_source_range, source_step, source_window_is_current,
};
use hex_project::{Command, Created, Editor, Project, SessionCellContent};
use hex_session::{CachedPeak, CachedWaveform};

// Inspect the same source mapping, detailed peaks and geometry used on screen.
fn outline(waveform: &CachedWaveform, start: u64, end: u64) -> Option<Vec<gpui::Pixels>> {
    use crate::editor::waveform_geometry::prepare_waveform_geometry;
    use gpui::{Bounds, point, px, size};
    let geometry = prepare_waveform_geometry(
        waveform,
        &crate::editor::waveform_geometry::WaveformMapping::GainedSource {
            timeline_origin: 0,
            gain: hex_project::ClipGain::UNITY.linear(),
            detail: true,
        },
        start,
        end,
        Bounds::new(point(px(0.), px(0.)), size(px(48.), px(100.))),
        48,
        None,
    )?;
    Some(
        geometry.channels[0]
            .outline
            .iter()
            .map(|point| point.y)
            .collect(),
    )
}

#[test]
fn source_waveform_is_cropped_to_the_half_open_one_shot_window() {
    let waveform = CachedWaveform::from_peaks(
        9,
        (0..9)
            .map(|index| {
                let value = if (3..7).contains(&index) { 0.75 } else { 0.0 };
                [
                    CachedPeak {
                        min: -value,
                        max: value,
                    },
                    CachedPeak { min: 0.0, max: 0.0 },
                ]
            })
            .collect(),
    )
    .expect("valid waveform fixture");
    let signal = outline(&waveform, 3, 7).unwrap();
    let silence = outline(&waveform, 0, 3).unwrap();
    // At this zoom, exact samples give two outline points per frame.
    // The two silent windows contain three and two samples respectively.
    assert_eq!(silence, [gpui::px(25.); 6]);
    assert_eq!(outline(&waveform, 7, 9).unwrap(), [gpui::px(25.); 4]);
    assert_eq!(signal.len(), 96);
    let (top, bottom) = signal.split_at(48);
    // Each stereo lane has 50 px, with 47% available on either side of zero.
    let extent = 50. * 0.47 * 0.75;
    assert!(top.iter().all(|y| *y == gpui::px(25. - extent)));
    assert!(bottom.iter().all(|y| *y == gpui::px(25. + extent)));
    assert!(outline(&waveform, 7, 7).is_none());
}

#[test]
fn source_nudges_keep_the_half_open_window_inside_the_asset() {
    assert_eq!(
        adjusted_source_range(1, 10, 10, SourceEdge::StartEarlier, 1),
        (0, 10)
    );
    assert_eq!(
        adjusted_source_range(1, 10, 10, SourceEdge::StartLater, 1),
        (2, 10)
    );
    assert_eq!(
        adjusted_source_range(1, 10, 10, SourceEdge::EndEarlier, 1),
        (1, 9)
    );
    assert_eq!(
        adjusted_source_range(1, 10, 10, SourceEdge::EndLater, 1),
        (1, 10)
    );
    assert_eq!(source_step(48_000, false), 48);
    assert_eq!(source_step(44_100, false), 44);
    assert_eq!(source_step(192_000, true), 1);
    assert_eq!(source_step(1, false), 1);
    assert_eq!(
        adjusted_source_range(10, 20, 100, SourceEdge::StartLater, 48),
        (19, 20)
    );
    assert_eq!(
        adjusted_source_range(10, 20, 100, SourceEdge::EndEarlier, 48),
        (10, 11)
    );
    assert_eq!(
        adjusted_source_range(10, 20, 100, SourceEdge::EndLater, u64::MAX),
        (10, 100)
    );
}

#[test]
fn source_controls_reject_stale_generation_revision_or_selection() {
    let mut editor = Editor::new(Project::new(48_000).expect("project"), 8).expect("editor");
    let track = match editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "audio".into(),
        }))
        .expect("audio track")
    {
        Created::Track(id) => id,
        _ => panic!("track"),
    };
    let scene = match editor
        .execute(Command::from(hex_project::ClipCommand::AddScene {
            name: "scene".into(),
        }))
        .expect("scene")
    {
        Created::Scene(id) => id,
        _ => panic!("scene"),
    };
    let asset = match editor
        .execute(Command::from(hex_project::ClipCommand::AddAsset {
            path: "source.wav".into(),
            sample_rate: 48_000,
            frames: 32,
        }))
        .expect("asset")
    {
        Created::Asset(id) => id,
        _ => panic!("asset"),
    };
    let clip = match editor
        .execute(Command::from(
            hex_project::ClipCommand::CreateSessionAudioClip {
                track,
                scene,
                name: "audio".into(),
                asset,
                source_start: 4,
                source_end: 20,
            },
        ))
        .expect("Session audio clip")
    {
        Created::SessionClip(id) => id,
        _ => panic!("Session clip"),
    };
    let window = SourceWindow {
        clip,
        asset,
        track,
        scene,
        start: 4,
        end: 20,
        asset_frames: 32,
        revision: 7,
        project_generation: 3,
    };
    let project = editor.project();
    assert!(source_window_is_current(
        window,
        3,
        Some((track, scene)),
        7,
        project
    ));
    assert!(!source_window_is_current(
        window,
        4,
        Some((track, scene)),
        7,
        project
    ));
    assert!(!source_window_is_current(
        window,
        3,
        Some((track, scene)),
        8,
        project
    ));
    assert!(!source_window_is_current(window, 3, None, 7, project));
    assert!(matches!(
        project.session_cell(track, scene),
        Some(SessionCellContent::Audio(item)) if item.id() == clip
    ));
}

#[test]
fn trimmed_panel_does_not_display_a_transient_outside_the_window() {
    let mut samples = vec![[0.0; 2]; 96];
    samples[7] = [1.0; 2];
    let audio = hex_engine::Audio::new(48_000, samples).unwrap();
    let waveform = hex_media::waveform::summarize(&audio, 1).unwrap();
    let muted = outline(&waveform, 8, 96).unwrap();
    assert!(!muted.is_empty());
    // Identical channels use one lane over the full 100 px canvas.
    assert!(muted.iter().all(|y| *y == gpui::px(50.)));
    assert!(
        outline(&waveform, 0, 96)
            .unwrap()
            .iter()
            .any(|y| *y == gpui::px(3.))
    );
}
