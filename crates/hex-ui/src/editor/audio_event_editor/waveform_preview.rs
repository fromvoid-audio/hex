//! Clipboard display snapshots contain bounded peaks, never retained PCM. Project
//! edits still use canonical event coordinates; this only projects cached peaks
//! into a pending paste's destination using the owning root-clock APIs.
use super::*;
use crate::editor::waveform::{aggregate_peaks, aggregate_ranges, timeline_source_ranges_at};
use hex_project::TempoMap;
use hex_session::{CachedWaveform, service::ViewState};
use std::sync::Arc;

const MAX_BINS: usize = 4_096;

/// Match the peak cache, which puts the remainder in the first bins.
fn bin_boundaries(frames: u64, count: usize) -> impl Fn(usize) -> u64 {
    let width = frames / count as u64;
    let extra = frames % count as u64;
    move |i| width * i as u64 + extra.min(i as u64)
}

pub(super) struct Source {
    waveform: Arc<CachedWaveform>,
    root: AudioClipEdit,
    project_tempo: Arc<TempoMap>,
    first: u64,
    frame_origin: u64,
}
pub(super) struct Preview {
    pub(super) waveform: Arc<CachedWaveform>,
    pub(super) frame_start: u64,
    pub(super) start: u64,
    pub(super) end: u64,
}
impl Source {
    pub(super) fn capture(
        clip: ClipId,
        root: &AudioClipEdit,
        state: &ViewState,
        first: u64,
        end: u64,
    ) -> Option<Self> {
        let tempo = state.project.tempo_map();
        let frame_origin = root.root_frame_at(first, tempo).ok()?;
        let frames = root
            .root_frame_at(end, tempo)
            .ok()?
            .checked_sub(frame_origin)?;
        let frame_count = usize::try_from(frames).ok()?;
        let count = frame_count.min(MAX_BINS);
        if count == 0 {
            return None;
        }
        let clip_data = state.project.clip(clip)?;
        let prepared = state.audio_clip_waveforms.get(&clip);
        let original = state.waveforms.get(&clip_data.asset());
        if prepared.is_none() && (clip_data.audio_edit().is_some() || original.is_none()) {
            return None;
        }
        // Clipboard coordinates are relative to the event root. A cropped,
        // phased, repeated, or directed Arrangement window can contain
        // different samples at the same offset.
        let prepared = match prepared {
            Some(view) => Some(prepared_event_root_waveform(clip_data, view)?),
            None => None,
        };
        let boundary = bin_boundaries(frames, count);
        let mut bins = Vec::with_capacity(count);
        for i in 0..count {
            let a = frame_origin.checked_add(boundary(i))?;
            let b = frame_origin.checked_add(boundary(i + 1))?;
            let peaks = if let Some(prepared) = prepared {
                aggregate_peaks(prepared, usize::try_from(a).ok()?, usize::try_from(b).ok()?)
            } else {
                let original = original?;
                let a = clip_data.start().checked_add(a)?;
                let b = clip_data.start().checked_add(b)?;
                let ranges = timeline_source_ranges_at(
                    clip_data,
                    clip_data.start(),
                    a..b,
                    original.source_frames(),
                );
                aggregate_ranges(original, ranges.as_slice())
            };
            bins.push(peaks.unwrap_or([hex_session::CachedPeak { min: 0.0, max: 0.0 }; 2]));
        }
        Some(Self {
            waveform: Arc::new(CachedWaveform::from_peaks(frame_count, bins).ok()?),
            root: root.clone(),
            project_tempo: state.project.shared_tempo_map(),
            first,
            frame_origin,
        })
    }
    pub(super) fn preview(
        &self,
        root: &AudioClipEdit,
        tempo: &TempoMap,
        start: u64,
        length: u64,
    ) -> Option<Preview> {
        // Changed processing must wait for its own worker summary. Old peaks
        // cannot stand in for a newly warped or retimed processing root.
        if self.root.domain.clock != root.domain.clock {
            return None;
        }
        if matches!(root.domain.clock, hex_project::AudioDomainClock::Beats(_)) {
            let captured = self.root.processing_tempo(&self.project_tempo);
            let destination = root.processing_tempo(tempo);
            if (!std::ptr::eq(captured, destination) && captured != destination)
                || self.root.processing_origin().ok()? != root.processing_origin().ok()?
            {
                return None;
            }
        }
        let end = start.checked_add(length)?;
        let first = root.root_frame_at(start, tempo).ok()?;
        let last = root.root_frame_at(end, tempo).ok()?;
        let frames = last.checked_sub(first)?;
        let frame_count = usize::try_from(frames).ok()?;
        let count = frame_count.min(MAX_BINS);
        if count == 0 {
            return None;
        }
        // A frame-clock translation preserves every source-relative bin.
        if matches!(root.domain.clock, hex_project::AudioDomainClock::Frames(_))
            && frame_count == self.waveform.source_frames()
        {
            return Some(Preview {
                waveform: Arc::clone(&self.waveform),
                frame_start: first,
                start,
                end,
            });
        }
        let boundary = bin_boundaries(frames, count);
        let mut bins = Vec::with_capacity(count);
        for i in 0..count {
            let frame = |index: usize| first.checked_add(boundary(index));
            let source_frame = |frame| {
                let position = root.root_position_at(frame, tempo).ok()?;
                let source = self
                    .first
                    .checked_add(position.saturating_sub(start).min(length))?;
                usize::try_from(
                    self.root
                        .root_frame_at(source, &self.project_tempo)
                        .ok()?
                        .saturating_sub(self.frame_origin),
                )
                .ok()
            };
            let a = source_frame(frame(i)?)?;
            let b = source_frame(frame(i + 1)?)?
                .max(a.checked_add(1)?)
                .min(self.waveform.source_frames());
            bins.push(self.waveform.peaks_for_frames(a, b)?);
        }
        Some(Preview {
            waveform: Arc::new(CachedWaveform::from_peaks(frame_count, bins).ok()?),
            frame_start: first,
            start,
            end,
        })
    }
}

#[test]
fn clipboard_frame_translation_preserves_uneven_peak_bins() {
    use hex_project::{Command, Created, Editor, Project};
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
    let Created::Imported { clip, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "clip".into(),
            path: "clip.wav".into(),
            sample_rate: 48_000,
            frames: 16_384,
        }))
        .unwrap()
    else {
        panic!("expected audio")
    };
    let root =
        AudioClipEdit::reconstruct_plain_pitch(editor.project().clip(clip).unwrap(), 100).unwrap();
    let tempo = editor.project().tempo_map();
    let frames = 6_144;
    let bounds = bin_boundaries(frames, MAX_BINS);
    let bins = (0..MAX_BINS)
        .map(|i| {
            let hit = (bounds(i)..bounds(i + 1)).contains(&3_072);
            [hex_session::CachedPeak {
                min: 0.,
                max: if hit { 1. } else { 0. },
            }; 2]
        })
        .collect();
    let source = Source {
        root: root.clone(),
        project_tempo: editor.project().shared_tempo_map(),
        first: 0,
        frame_origin: 0,
        waveform: Arc::new(CachedWaveform::from_peaks(frames as usize, bins).unwrap()),
    };
    let preview = source.preview(&root, tempo, 2000, frames).unwrap();
    assert!(Arc::ptr_eq(&source.waveform, &preview.waveform));
    assert_eq!(preview.frame_start, 2000);
    assert_eq!(
        preview.waveform.peaks_for_frames(3_072, 3_073).unwrap()[0].max,
        1.
    );
    assert_eq!(
        preview.waveform.peaks_for_frames(4_096, 4_097).unwrap()[0].max,
        0.
    );
}

#[test]
fn musical_clipboard_capture_uses_unshifted_preview_root_after_play_start() {
    use hex_project::{
        AudioViewResizeOperation, Command, Created, Editor, Project, WarpMode, default_audio_warp,
    };
    use hex_session::service::{AudioClipWaveform, AudioPreviewWaveform, ViewState};
    use std::collections::BTreeMap;

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
    let Created::Imported { clip, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "warped".into(),
            path: "warped.wav".into(),
            sample_rate: 48_000,
            frames: 4_096,
        }))
        .unwrap()
    else {
        panic!("expected audio")
    };
    let settings = default_audio_warp(
        editor.project().clip(clip).unwrap(),
        editor.project().tempo_map(),
        WarpMode::RePitch,
    )
    .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
            clip,
            settings: Some(settings),
        }))
        .unwrap();
    let root = editor.project().clip(clip).unwrap().audio_event_root();
    let half = root.view_start + (root.view_end - root.view_start) / 2;
    editor
        .execute(Command::from(
            hex_project::ClipCommand::ResizeAudioClipView {
                clip,
                operation: AudioViewResizeOperation::PlayStart { position: half },
            },
        ))
        .unwrap();
    let root = editor.project().clip(clip).unwrap().audio_event_root();
    let root_frames = root
        .projected_domain(editor.project().tempo_map())
        .unwrap()
        .1 as usize;
    let outer = Arc::new(
        CachedWaveform::from_peaks(
            root_frames,
            vec![[hex_session::CachedPeak { min: 0.0, max: 0.0 }; 2]; root_frames],
        )
        .unwrap(),
    );
    let forward = Arc::new(
        CachedWaveform::from_peaks(
            root_frames,
            vec![
                [hex_session::CachedPeak {
                    min: -0.75,
                    max: 0.75
                }; 2];
                root_frames
            ],
        )
        .unwrap(),
    );
    let mut audio_clip_waveforms = BTreeMap::new();
    audio_clip_waveforms.insert(
        clip,
        AudioClipWaveform {
            waveform: outer,
            offset: 0,
            length: root_frames as u64,
            preview_root: Some(AudioPreviewWaveform {
                waveform: forward,
                origin: 0,
            }),
            neutral_musical: None,
            event_source: None,
            event_sources: None,
        },
    );
    let state = ViewState {
        project: Arc::new(editor.project().clone()),
        canonical_audio_source: None,
        comparison_audio: None,
        waveforms: Arc::new(BTreeMap::new()),
        source_overviews: Default::default(),
        audio_clip_waveforms: Arc::new(audio_clip_waveforms),
        midi_preview: Arc::new(hex_engine::MidiArrangementPreview::default()),
        gain_preview: Ok(Arc::new(hex_engine::GainAutomationPreview::default())),
        timeline_frames: root_frames as u64,
        can_undo: true,
        can_redo: false,
        revision: 1,
        unsaved: false,
        document_path: None,
    };
    let captured = Source::capture(clip, &root, &state, root.view_start, half)
        .expect("clipboard captures forward preview root for musical clip");
    assert!(
        (captured.waveform.peaks_for_frames(0, 16).unwrap()[0].max - 0.75).abs() < 1e-6,
        "clipboard capture must read unshifted preview_root rather than shifted outer waveform"
    );
}
