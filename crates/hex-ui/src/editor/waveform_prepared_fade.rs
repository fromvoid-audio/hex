//! Arrangement destination envelope over accepted prepared waveforms.
//! Frame playback attaches the Outer fade after source processing. Reuse that
//! same processed signal, including repeats and sparse spans, without preparing
//! or retaining another buffer. The musical bake exposes pre-fade peak bins
//! so the same projected clock drives held and accepted paint.
use super::waveform_source::aggregate_peaks;
use hex_project::{
    AudioClipFadeClock, AudioDomainClock, Clip, ClipFade, ClipGain, Project,
    ProjectedOuterAudioFade, TempoMap,
};
use hex_session::{CachedOverrange, CachedPeak, CachedWaveform, service::AudioClipWaveform};
use std::{ops::Range, sync::Arc};

const ZERO: [CachedPeak; 2] = [CachedPeak { min: 0.0, max: 0.0 }; 2];

/// A peak-only display law. A display column weights the cached extrema at
/// its clipped midpoint and carries no sample-level clipping evidence.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct PreparedMusicalFade {
    clip: Clip,
    tempo: Arc<TempoMap>,
    held: Option<ClipFade>,
    gain: ClipGain,
}

impl PreparedMusicalFade {
    pub(super) fn for_clip(
        project: &Project,
        clip: &Clip,
        prepared: &AudioClipWaveform,
        held: Option<ClipFade>,
        gain: ClipGain,
    ) -> Option<(Arc<CachedWaveform>, Arc<Self>)> {
        let source = prepared.neutral_musical.as_ref()?;
        if project.clip(clip.id())? != clip
            || prepared.length != clip.duration()
            || (held.is_some() && !project.arrangement_fade_edit_uses_outer(clip))
        {
            return None;
        }
        let display = Self {
            clip: clip.clone(),
            tempo: Arc::clone(&source.tempo),
            held,
            gain,
        };
        display.projection()?;
        Some((Arc::clone(&source.waveform), Arc::new(display)))
    }

    pub(super) fn start(&self) -> u64 {
        self.clip.start()
    }

    pub(super) fn projection(&self) -> Option<ProjectedOuterAudioFade<'_>> {
        if let Some(fade) = self.held {
            return self
                .clip
                .projected_outer_fade_preview(&self.tempo, fade)
                .ok();
        }
        if let Some(fade) = self.clip.projected_outer_fade(&self.tempo).ok()? {
            return Some(fade);
        }
        let neutral = ClipFade::neutral(self.clip.duration()).ok()?;
        self.clip
            .projected_outer_fade_preview(&self.tempo, neutral)
            .ok()
    }

    pub(super) fn peaks(
        &self,
        projection: &ProjectedOuterAudioFade<'_>,
        waveform: &CachedWaveform,
        visible: Range<u64>,
    ) -> Option<[CachedPeak; 2]> {
        let origin = self.start();
        let start = visible.start.max(origin);
        let end = visible.end.min(origin.checked_add(self.clip.duration())?);
        if start >= end {
            return Some(ZERO);
        }
        let gain = projection.gain_at(start + (end - start - 1) / 2).ok()?;
        let peaks = aggregate_peaks(
            waveform,
            usize::try_from(start - origin).ok()?,
            usize::try_from(end - origin).ok()?,
        )?;
        let mut values = (start != visible.start || end != visible.end).then_some(ZERO);
        super::waveform_frame::merge(&mut values, scale(peaks, gain, self.gain.linear()));
        values
    }
}

/// Effective rendered shape shared by held, pending and canonical paints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PreparedFade {
    pub(super) timeline_origin: u64,
    pub(super) root_offset: u64,
    end: u64,
    fade: ClipFade,
    gain: ClipGain,
}

impl PreparedFade {
    pub(super) fn for_clip(
        project: &Project,
        clip: &Clip,
        prepared: &AudioClipWaveform,
        held: Option<ClipFade>,
        gain: ClipGain,
    ) -> Option<Self> {
        let accepted = project.clip(clip.id())?;
        let root = &accepted.audio_edit()?.domain;
        if prepared.length != accepted.duration()
            || !matches!(root.clock, AudioDomainClock::Frames(_))
            || (root.fade_clock == AudioClipFadeClock::LegacyRoot && !root.fade.is_neutral())
        {
            return None;
        }
        let timeline_origin = clip.start();
        let end = timeline_origin.checked_add(clip.duration())?;
        // A visible edge trim can translate within the retained waveform.
        // The original summary's offset belongs to the accepted placement.
        let root_offset = u64::try_from(
            i128::from(prepared.offset) + i128::from(timeline_origin)
                - i128::from(accepted.start()),
        )
        .ok()?;
        if root_offset.checked_add(clip.duration())?
            > u64::try_from(prepared.waveform.source_frames()).ok()?
        {
            return None;
        }
        let at = usize::try_from(root_offset).ok()?;
        prepared
            .waveform
            .bounded_exact_peaks_for_frames(at, at.checked_add(1)?, 1)?;
        let tempo = project.tempo_map();
        let fade = match held {
            Some(fade) if project.arrangement_fade_edit_uses_outer(clip) => clip
                .projected_outer_fade_preview(tempo, fade)
                .ok()?
                .frame_playback_envelope()
                .ok()?,
            Some(_) => return None,
            None => match clip.projected_outer_fade(tempo).ok()? {
                Some(fade) => fade.frame_playback_envelope().ok()?,
                None => ClipFade::neutral(clip.duration()).ok()?,
            },
        };
        Some(Self {
            timeline_origin,
            root_offset,
            end,
            fade,
            gain,
        })
    }

    fn active(&self, visible: Range<u64>) -> Option<Range<u64>> {
        if visible.start >= visible.end {
            return None;
        }
        Some(
            visible.start.clamp(self.timeline_origin, self.end) - self.timeline_origin
                ..visible.end.clamp(self.timeline_origin, self.end) - self.timeline_origin,
        )
    }

    fn source(&self, active: &Range<u64>) -> Option<Range<usize>> {
        Some(
            usize::try_from(self.root_offset.checked_add(active.start)?).ok()?
                ..usize::try_from(self.root_offset.checked_add(active.end)?).ok()?,
        )
    }

    pub(super) fn peaks(
        &self,
        waveform: &CachedWaveform,
        visible: Range<u64>,
        frame_detail_budget: usize,
        detail_budget: usize,
    ) -> Option<[CachedPeak; 2]> {
        let active = self.active(visible.clone())?;
        if active.is_empty() {
            return Some(ZERO);
        }
        let source = self.source(&active)?;
        let mut values = (active.end - active.start < visible.end - visible.start).then_some(ZERO);
        let gain = self.gain.linear();
        if visible.end - visible.start <= frame_detail_budget as u64 {
            for (frame, position) in source.zip(active) {
                let peak =
                    waveform.bounded_exact_peaks_for_frames(frame, frame.checked_add(1)?, 1)?;
                super::waveform_frame::merge(
                    &mut values,
                    scale(peak, self.fade.gain_at(position), gain),
                );
            }
        } else {
            let midpoint = active.start + (active.end - active.start - 1) / 2;
            let peak = waveform
                .bounded_exact_peaks_for_frames(source.start, source.end, detail_budget)
                .or_else(|| aggregate_peaks(waveform, source.start, source.end))?;
            super::waveform_frame::merge(
                &mut values,
                scale(peak, self.fade.gain_at(midpoint), gain),
            );
        }
        values
    }

    pub(super) fn clip_range(&self) -> Range<u64> {
        self.timeline_origin..self.end
    }

    pub(super) fn fade(&self) -> ClipFade {
        self.fade
    }

    pub(super) fn gain(&self) -> ClipGain {
        self.gain
    }

    pub(super) fn overrange(
        &self,
        waveform: &CachedWaveform,
        visible: Range<u64>,
        limit: usize,
    ) -> Option<CachedOverrange> {
        let active = self.active(visible)?;
        if active.is_empty() {
            return Some(CachedOverrange::default());
        }
        let source = self.source(&active)?;
        let first = source.start;
        let gain = self.gain.linear();
        waveform.bounded_overrange(source, limit, |frame| {
            let position = active
                .start
                .checked_add(u64::try_from(frame.checked_sub(first)?).ok()?)?;
            Some((self.fade.gain_at(position), gain))
        })
    }
}

/// Prepared Arrangement audio whose retained PCM already reflects any baked fade
/// and matches the displayed clip extent exactly. Clip gain is applied once; fades
/// are never repeated. Incompatible held/pending previews return `None` from
/// `for_clip`, keeping their over-range state distinct from a known safe result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PreparedExact {
    pub(super) timeline_origin: u64,
    pub(super) root_offset: u64,
    end: u64,
    gain: ClipGain,
}

impl PreparedExact {
    pub(super) fn for_clip(
        project: &Project,
        clip: &Clip,
        prepared: &AudioClipWaveform,
        held_fade: Option<ClipFade>,
        held_trim: Option<&Clip>,
        gain: ClipGain,
    ) -> Option<Self> {
        if held_fade.is_some() || held_trim.is_some() || clip.duration() == 0 {
            return None;
        }
        let accepted = project.clip(clip.id())?;
        if accepted != clip || prepared.length != accepted.duration() {
            return None;
        }
        let timeline_origin = clip.start();
        let end = timeline_origin.checked_add(clip.duration())?;
        let root_offset = prepared.offset;
        if root_offset.checked_add(clip.duration())?
            > u64::try_from(prepared.waveform.source_frames()).ok()?
        {
            return None;
        }
        let at = usize::try_from(root_offset).ok()?;
        prepared
            .waveform
            .bounded_exact_peaks_for_frames(at, at.checked_add(1)?, 1)?;
        Some(Self {
            timeline_origin,
            root_offset,
            end,
            gain,
        })
    }

    fn active(&self, visible: Range<u64>) -> Option<Range<u64>> {
        if visible.start >= visible.end {
            return None;
        }
        Some(
            visible.start.clamp(self.timeline_origin, self.end) - self.timeline_origin
                ..visible.end.clamp(self.timeline_origin, self.end) - self.timeline_origin,
        )
    }

    fn source(&self, active: &Range<u64>) -> Option<Range<usize>> {
        Some(
            usize::try_from(self.root_offset.checked_add(active.start)?).ok()?
                ..usize::try_from(self.root_offset.checked_add(active.end)?).ok()?,
        )
    }

    pub(super) fn peaks(
        &self,
        waveform: &CachedWaveform,
        visible: Range<u64>,
        detail_budget: usize,
    ) -> Option<[CachedPeak; 2]> {
        let active = self.active(visible.clone())?;
        if active.is_empty() {
            return Some(ZERO);
        }
        let source = self.source(&active)?;
        let mut values = (active.end - active.start < visible.end - visible.start).then_some(ZERO);
        let gain = self.gain.linear();
        let peak = waveform
            .bounded_exact_peaks_for_frames(source.start, source.end, detail_budget)
            .or_else(|| aggregate_peaks(waveform, source.start, source.end))?;
        super::waveform_frame::merge(&mut values, scale(peak, 1.0, gain));
        values
    }

    pub(super) fn clip_range(&self) -> Range<u64> {
        self.timeline_origin..self.end
    }

    pub(super) fn gain(&self) -> ClipGain {
        self.gain
    }

    pub(super) fn overrange(
        &self,
        waveform: &CachedWaveform,
        visible: Range<u64>,
        limit: usize,
    ) -> Option<CachedOverrange> {
        let active = self.active(visible)?;
        if active.is_empty() {
            return None;
        }
        let source = self.source(&active)?;
        let gain = self.gain.linear();
        waveform.bounded_overrange(source, limit, |_| Some((1.0, gain)))
    }
}

fn scale(mut peaks: [CachedPeak; 2], fade: f32, gain: f32) -> [CachedPeak; 2] {
    for peak in &mut peaks {
        peak.min = (peak.min * fade) * gain;
        peak.max = (peak.max * fade) * gain;
    }
    peaks
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_devices::SineTable;
    use hex_engine::{Audio, PreparedRevision, audio_transform::AudioTransformPreparation};
    use hex_media::waveform::{self, Repeat};
    use hex_project::{AudioEventEdit, Command, Created, Editor};
    use std::{collections::BTreeMap, sync::Arc};

    #[test]
    fn repeated_source_applies_one_outer_fade_before_clip_gain() {
        let audio = Audio::new(
            48_000,
            vec![[9.0, -9.0], [2.0, -2.0], [3.0, -3.0], [4.0, -4.0]],
        )
        .unwrap();
        let repeated = waveform::summarize_repeated(
            &audio,
            Repeat {
                offset: 1,
                period: 3,
                phase: 2,
            },
            12,
            6,
        )
        .unwrap();
        let projection = PreparedFade {
            timeline_origin: 10,
            root_offset: 1,
            end: 14,
            fade: ClipFade::new(4, 0, 3, 0).unwrap(),
            gain: ClipGain::new(-6_000).unwrap(),
        };
        let gain = projection.gain.linear();
        assert_eq!(projection.peaks(&repeated, 9..11, 2, 2), Some(ZERO));
        let expected = (3.0 * projection.fade.gain_at(1)) * gain;
        assert_eq!(
            projection.peaks(&repeated, 11..12, 1, 1).unwrap()[0].max,
            expected
        );
        let wide = projection.peaks(&repeated, 11..14, 1, 4).unwrap();
        assert_eq!(wide[0].max, 4.0 * gain);
        let exact = projection.overrange(&repeated, 10..14, 4).unwrap();
        assert_eq!(exact.positive, [true, false]);
        assert_eq!(exact.negative, [false, true]);
        assert!(projection.overrange(&repeated, 10..14, 3).is_none());
    }

    #[test]
    fn prepared_group_preserves_sparse_silence_and_refuses_its_baked_legacy_fade() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Imported { clip, asset, .. } = editor
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: "sparse".into(),
                path: "sparse.wav".into(),
                sample_rate: 48_000,
                frames: 24,
            }))
            .unwrap()
        else {
            panic!("import source");
        };
        for operation in [
            AudioEventEdit::Split { at: 8 },
            AudioEventEdit::Place {
                event: 1,
                start: 16_384,
            },
        ] {
            editor
                .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
                    clip,
                    operation,
                }))
                .unwrap();
        }
        editor
            .execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
                clip,
                edge: hex_project::TrimEdge::Right,
                frame: 16_392,
            }))
            .unwrap();
        let audio = Audio::new(48_000, vec![[2.0, -2.0]; 24]).unwrap();
        let media = BTreeMap::from([(asset, audio)]);
        let prepare = |project: &Project| {
            let playback = PreparedRevision::prepare_with_audio_transforms(
                project,
                &media,
                Arc::new(SineTable::new()),
                None,
                &AudioTransformPreparation::default(),
            )
            .unwrap();
            let view = &playback.arrangement().audio_clip_views()[0];
            let sparse = Arc::clone(view.sparse.as_ref().expect("real packed group"));
            AudioClipWaveform {
                event_source: None,
                event_sources: None,
                neutral_musical: None,
                waveform: Arc::new(waveform::summarize_sparse(&view.audio, sparse, 64).unwrap()),
                offset: view.offset,
                length: view.length,
                preview_root: None,
            }
        };
        let length = editor.project().clip(clip).unwrap().duration();
        let held = ClipFade::new(length, 0, 2, 0).unwrap();
        let project = editor.project();
        let neutral = prepare(project);
        let initial = PreparedFade::for_clip(
            project,
            project.clip(clip).unwrap(),
            &neutral,
            Some(held),
            ClipGain::UNITY,
        )
        .unwrap();
        editor
            .execute(Command::from(hex_project::ClipCommand::SetClipFades {
                clip,
                fade_in: 3,
                fade_out: 0,
            }))
            .unwrap();
        let project = editor.project();
        let baked = prepare(project);
        assert!(
            PreparedFade::for_clip(
                project,
                project.clip(clip).unwrap(),
                &baked,
                Some(held),
                ClipGain::UNITY
            )
            .is_none()
        );
        editor
            .execute(Command::from(
                hex_project::ClipCommand::SetClipFadeEnvelope { clip, fade: held },
            ))
            .unwrap();
        let project = editor.project();
        let prepared = prepare(project);
        let canonical = PreparedFade::for_clip(
            project,
            project.clip(clip).unwrap(),
            &prepared,
            None,
            ClipGain::UNITY,
        )
        .unwrap();
        assert_eq!(initial, canonical);
        assert_eq!(
            canonical.peaks(&prepared.waveform, 8192..8196, 4, 4),
            Some(ZERO)
        );
        let around_event = canonical
            .peaks(&prepared.waveform, 16_383..16_385, 2, 2)
            .unwrap();
        assert_eq!(around_event[0], CachedPeak { min: 0.0, max: 2.0 });
        assert_eq!(
            around_event[1],
            CachedPeak {
                min: -2.0,
                max: 0.0
            }
        );
        let clipped = canonical
            .overrange(&prepared.waveform, 16_383..16_385, 2)
            .unwrap();
        assert_eq!(clipped.positive, [true, false]);
        assert_eq!(clipped.negative, [false, true]);
    }

    #[test]
    fn prepared_exact_classifies_baked_fade_crop_repeat_and_rejects_unavailable_or_incompatible() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
        let Created::Imported { clip, .. } = editor
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: "prepared".into(),
                path: "prepared.wav".into(),
                sample_rate: 48_000,
                frames: 8,
            }))
            .unwrap()
        else {
            panic!("import")
        };
        let canonical = editor.project().clip(clip).unwrap().clone();
        // Simulated prepared PCM with pre-applied fade (sample 0 faded to 0.0,
        // sample 1 at exact +/-1.0 full scale, sample 2 over-range on L+ and R-,
        // sample 3 over-range on L- only when boosted by +6 dB).
        let audio = Audio::new(
            48_000,
            vec![
                [0.0, 0.0],
                [1.0, -1.0],
                [1.2, -1.2],
                [-0.6, 0.5],
                [0.0, 0.0],
                [0.0, 0.0],
                [0.0, 0.0],
                [0.0, 0.0],
                [0.0, 0.0],
                [0.0, 0.0],
            ],
        )
        .unwrap();
        let repeated = waveform::summarize_repeated(
            &audio,
            Repeat {
                offset: 0,
                period: 4,
                phase: 0,
            },
            10,
            10,
        )
        .unwrap();
        let prepared = AudioClipWaveform {
            waveform: Arc::new(repeated),
            offset: 2,
            length: 8,
            event_source: None,
            event_sources: None,
            preview_root: None,
            neutral_musical: None,
        };
        // Incompatible held fade or trim previews must refuse classification.
        let held_fade = ClipFade::new(8, 0, 4, 0).unwrap();
        assert!(
            PreparedExact::for_clip(
                editor.project(),
                &canonical,
                &prepared,
                Some(held_fade),
                None,
                ClipGain::UNITY,
            )
            .is_none()
        );
        assert!(
            PreparedExact::for_clip(
                editor.project(),
                &canonical,
                &prepared,
                None,
                Some(&canonical),
                ClipGain::UNITY,
            )
            .is_none()
        );

        // Unity gain: offset 2 maps timeline 0 -> sample 2 ([1.2, -1.2], over-range L+ and R-),
        // timeline 3 -> sample 1 ([1.0, -1.0], exact full scale = NOT over-range),
        // timeline 4 -> sample 2 again via repeat!
        let exact = PreparedExact::for_clip(
            editor.project(),
            &canonical,
            &prepared,
            None,
            None,
            ClipGain::UNITY,
        )
        .expect("matching prepared exact");
        assert_eq!(
            exact.overrange(&prepared.waveform, 0..1, 4),
            Some(CachedOverrange {
                positive: [true, false],
                negative: [false, true],
            })
        );
        assert_eq!(
            exact.overrange(&prepared.waveform, 3..4, 4),
            Some(CachedOverrange::default()),
            "exact full scale must remain unmarked"
        );
        assert_eq!(
            exact.overrange(&prepared.waveform, 4..5, 4),
            Some(CachedOverrange {
                positive: [true, false],
                negative: [false, true],
            }),
            "repeated cycle preserves over-range at repeat boundary"
        );
        // Out-of-range interval is distinct from safe (None).
        assert_eq!(exact.overrange(&prepared.waveform, 8..10, 4), None);
        // Budget exceeded returns None.
        assert_eq!(exact.overrange(&prepared.waveform, 0..4, 2), None);
        // Peak-only (missing PCM) refuses PreparedExact construction.
        let peak_only = AudioClipWaveform {
            waveform: Arc::new(
                CachedWaveform::from_peaks(10, prepared.waveform.bins().to_vec()).unwrap(),
            ),
            offset: 2,
            length: 8,
            event_source: None,
            event_sources: None,
            preview_root: None,
            neutral_musical: None,
        };
        assert!(
            PreparedExact::for_clip(
                editor.project(),
                &canonical,
                &peak_only,
                None,
                None,
                ClipGain::UNITY,
            )
            .is_none()
        );
        // +6 dB clip gain applied ONCE pushes sample 3 ([-0.6, 0.5] at timeline 1) over L- only!
        let boosted = PreparedExact::for_clip(
            editor.project(),
            &canonical,
            &prepared,
            None,
            None,
            ClipGain::new(6_000).unwrap(),
        )
        .expect("boosted prepared exact");
        assert_eq!(
            boosted.overrange(&prepared.waveform, 1..2, 4),
            Some(CachedOverrange {
                positive: [false, false],
                negative: [true, false],
            })
        );
    }

    #[test]
    fn prepared_exact_and_prepared_fade_refine_wide_columns_beyond_frame_detail_budget() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
        let Created::Imported { clip, .. } = editor
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: "wide-prepared".into(),
                path: "wide-prepared.wav".into(),
                sample_rate: 48_000,
                frames: 4_096,
            }))
            .unwrap()
        else {
            panic!("import")
        };
        let mut samples = vec![[0.0, 0.0]; 4_096];
        // Place a full-scale spike inside leaf bin 0 (0..1024), outside the queried 200-frame column.
        samples[900] = [1.0, -1.0];
        let audio = Audio::new(48_000, samples).unwrap();
        let waveform = Arc::new(waveform::summarize(&audio, 4).unwrap());
        let prepared = AudioClipWaveform {
            waveform,
            offset: 0,
            length: 4_096,
            event_source: None,
            event_sources: None,
            preview_root: None,
            neutral_musical: None,
        };
        let canonical = editor.project().clip(clip).unwrap();
        let exact = PreparedExact::for_clip(
            editor.project(),
            canonical,
            &prepared,
            None,
            None,
            ClipGain::UNITY,
        )
        .expect("prepared exact");
        // Querying 200 frames (> 64-frame exact-fade budget) must still use exact PCM
        // refinement instead of bleeding the distant spike at frame 900 from leaf bin 0.
        let exact_peaks = exact.peaks(&prepared.waveform, 100..300, 1_024).unwrap();
        assert_eq!(exact_peaks, ZERO);

        let fade = PreparedFade {
            timeline_origin: 0,
            root_offset: 0,
            end: 4_096,
            fade: ClipFade::neutral(4_096).unwrap(),
            gain: ClipGain::UNITY,
        };
        let fade_peaks = fade.peaks(&prepared.waveform, 100..300, 64, 1_024).unwrap();
        assert_eq!(fade_peaks, ZERO);
    }
}
