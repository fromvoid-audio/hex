//! Bridge live Arrangement gain and fade changes on the original sample clock.
//! Only the clip under the playhead needs a ramp. No PCM or predecessor is
//! retained, and a new edit can retarget the ramp between any two blocks.
use super::*;
use crate::{Clip, MediaPages, PreparedTrackMix, Track};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FadeRamp {
    cut: u64,
    performance: u64,
    frames: u32,
    from_bits: u32,
}

fn gain(clip: &Clip, frame: u64) -> f32 {
    clip.metadata.as_deref().map_or(1.0, |m| {
        m.gain
            * m.fade
                .as_ref()
                .map_or(1.0, |fade| fade.gain_at(frame - clip.start))
    })
}

// A track can contain overlapping clips or virtual section reads. Only
// isolate a single unambiguous placement, stopping before its next neighbour.
fn active_clip(track: &Track, frame: u64) -> Option<&Clip> {
    let mut found = None;
    let mut ambiguous = false;
    crate::clip_index::visit_audio(
        &track.clip_index,
        &track.clips,
        frame,
        frame.saturating_add(1),
        false,
        |clip, local, _, _| {
            if clip.active {
                ambiguous |= local != frame || found.is_some();
                found = Some(clip);
            }
        },
    );
    if ambiguous { None } else { found }
}

impl TrackRoute {
    pub(super) fn active_clip_fade(&self, frame: u64, performance: u64) -> Option<FadeRamp> {
        self.clip_fade
            .filter(|ramp| ramp.active(frame, performance))
    }
}

impl FadeRamp {
    pub(super) fn handoff(
        old: &Track,
        new: &Track,
        prior: Option<Self>,
        cut: u64,
        performance: u64,
        rate: u32,
    ) -> Option<Self> {
        if old.clips.is_empty() || new.clips.is_empty() {
            return None;
        }
        let a = active_clip(old, cut)?;
        let b = active_clip(new, cut)?;
        let left = a.metadata.as_deref();
        let right = b.metadata.as_deref();
        let prior = prior.filter(|r| r.active(cut, performance) && r.cut >= a.start);
        let unchanged = left.and_then(|m| m.fade) == right.and_then(|m| m.fade)
            && left.map_or(1.0, |m| m.gain) == right.map_or(1.0, |m| m.gain);
        if unchanged && prior.is_none() {
            return None;
        }
        let same_audio = match (&a.audio, &b.audio) {
            (Some(x), Some(y)) => x.shares_pcm_with(y),
            (None, None) => left?.streamed == right?.streamed,
            _ => false,
        };
        if !same_audio
            || a.start != b.start
            || a.end != b.end
            || a.source_offset != b.source_offset
            || a.source_length != b.source_length
            || a.looping != b.looping
            || left.map_or(0, |m| m.source_phase) != right.map_or(0, |m| m.source_phase)
            || left.and_then(|m| m.frame_view) != right.and_then(|m| m.frame_view)
            || left.is_some_and(|m| m.reversed) != right.is_some_and(|m| m.reversed)
        {
            return None;
        }
        let frames = crate::playback::transport_fade::audition_frames(rate);
        let stop = b.end.min(cut.saturating_add(u64::from(frames)));
        let mut overlaps = false;
        crate::clip_index::visit_audio(
            &new.clip_index,
            &new.clips,
            cut,
            stop,
            false,
            |other, _, _, _| overlaps |= other.active && !std::ptr::eq(b, other),
        );
        if overlaps {
            return None;
        }
        if unchanged {
            return prior;
        }
        let from = prior.map_or_else(|| gain(a, cut), |r| r.gain_at(a, cut));
        (from != gain(b, cut)).then_some(Self {
            cut,
            performance,
            frames,
            from_bits: from.to_bits(),
        })
    }

    fn active(self, frame: u64, performance: u64) -> bool {
        performance
            .checked_sub(self.performance)
            .is_some_and(|elapsed| {
                elapsed < u64::from(self.frames) && frame.checked_sub(self.cut) == Some(elapsed)
            })
    }

    fn gain_at(self, clip: &Clip, frame: u64) -> f32 {
        let t = (frame - self.cut) as f32 / self.frames as f32;
        let from = f32::from_bits(self.from_bits);
        from + (gain(clip, frame) - from) * t
    }

    /// The normal renderer handles the rest of the block, including any
    /// adjacent clip. Leave event gain, the stream page cursor and FX live.
    pub(super) fn render<P: MediaPages + ?Sized>(
        self,
        track: &Track,
        start: u64,
        output: &mut [Frame],
        mut pages: Option<&mut P>,
        mix: PreparedTrackMix,
    ) -> Result<(), crate::Invalid> {
        let end = start
            .checked_add(output.len() as u64)
            .ok_or(crate::Invalid("audio range overflow"))?;
        let mut count = 0;
        if let Some(clip) = active_clip(track, self.cut) {
            let stop = end
                .min(clip.end)
                .min(self.cut.saturating_add(u64::from(self.frames)));
            count = stop.saturating_sub(start) as usize;
            let head = &mut output[..count];
            if clip.is_streamed() {
                if let Some(provider) = pages.as_deref_mut() {
                    let level = |frame| self.gain_at(clip, frame);
                    clip.visit_streamed_spans(start, stop, |source, span| {
                        let span = crate::StreamedPageSpan {
                            // The live envelope already includes clip gain.
                            gain: 1.0,
                            fade: Some(crate::streamed_span::SpanFade::Live(&level)),
                            ..span
                        };
                        crate::render_streamed_page_span(mix, source, span, head, provider)
                    });
                }
            } else {
                let phase = clip.metadata.as_deref().map_or(0, |m| m.source_phase);
                for (i, sample) in head.iter_mut().enumerate() {
                    let frame = start + i as u64;
                    let level = self.gain_at(clip, frame);
                    mix.add_frame(sample, clip.at(frame, phase).map(|x| x * level));
                }
            }
        }
        if count < output.len() {
            track.render_audio_range_captured_with_mix(
                crate::track::AudioRangeMix {
                    start_frame: start + count as u64,
                    end_frame: end,
                    source_mix: mix,
                    excluded: &[],
                },
                &mut output[count..],
                pages,
                None,
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        BorrowedMediaPage, StreamSourceKey, StreamedSourceMetadata, compile::PreparedAudioSource,
    };
    use hex_project::{ClipCommand, ClipFade, Created, Editor, Project};
    use std::collections::BTreeMap;

    struct Pages(bool);
    impl MediaPages for Pages {
        fn page(&mut self, _: StreamSourceKey, index: u64) -> Option<BorrowedMediaPage<'_>> {
            (self.0 && index == 0).then_some(BorrowedMediaPage {
                page_index: 0,
                frames: &[[0.5; 2]; 512],
            })
        }
        fn request_page(&mut self, _: StreamSourceKey, _: u64) {}
    }

    fn streamed_clip() -> (
        Editor,
        hex_project::ClipId,
        impl Fn(&Project) -> SessionPlayback,
    ) {
        let rate = 48_000;
        let mut editor = Editor::new(Project::new(rate).unwrap(), 4).unwrap();
        let Created::Imported { clip, asset, .. } = editor
            .execute(
                ClipCommand::ImportAudioTrack {
                    name: "stream".into(),
                    path: "stream.wav".into(),
                    sample_rate: rate,
                    frames: 512,
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("import")
        };
        let metadata = StreamedSourceMetadata::new(
            StreamSourceKey::new(1, asset),
            rate,
            rate,
            512,
            512,
            hex_project::IDENTITY_CONVERSION,
            [9; 32],
        )
        .unwrap();
        let sources = BTreeMap::from([(asset, PreparedAudioSource::Streamed(Arc::new(metadata)))]);
        let table = Arc::new(crate::SineTable::new());
        let build = move |p: &Project| {
            SessionPlayback::new(Arc::new(
                PreparedRevision::prepare_with_prepared_audio_sources(
                    p,
                    &sources,
                    1,
                    Arc::clone(&table),
                    None,
                )
                .unwrap(),
            ))
            .unwrap()
        };
        (editor, clip, build)
    }

    #[test]
    fn streamed_gain_retargets_from_the_audible_level_inside_a_fade() {
        let (mut editor, clip, build) = streamed_clip();
        let fade = ClipFade::new(512, 0, 0, 512).unwrap();
        editor
            .execute(ClipCommand::SetClipFadeEnvelope { clip, fade }.into())
            .unwrap();
        let mut old = build(editor.project());
        old.apply(SessionPlaybackCommand::Play).unwrap();
        let mut pages = Pages(true);
        old.render_with_pages(&mut [[0.0; 2]; 128], &mut pages)
            .unwrap();
        let mut start = 128;
        let mut from = fade.gain_at(start);
        for (millidb, frames) in [(-12_000, 16), (-6_000, 64)] {
            editor
                .execute(ClipCommand::SetAudioClipGain { clip, millidb }.into())
                .unwrap();
            let mut next = build(editor.project());
            next.try_inherit_state_live_from(&mut old).unwrap();
            let mut block = vec![[0.0; 2]; frames];
            next.render_with_pages(&mut block, &mut pages).unwrap();
            let gain = hex_project::ClipGain::new(millidb).unwrap().linear();
            let level = |offset: usize| {
                let target = fade.gain_at(start + offset as u64) * gain;
                from + (target - from) * (offset as f32 / 48.0).min(1.0)
            };
            for (i, sample) in block.iter().enumerate() {
                assert!((sample[0] - 0.5 * level(i)).abs() < 1e-6, "frame {i}");
            }
            from = level(frames);
            start += frames as u64;
            old = next;
        }
    }

    #[test]
    fn streamed_fade_out_holds_the_actual_level_across_a_page_miss() {
        let (mut editor, clip, build) = streamed_clip();
        let mut old = build(editor.project());
        old.apply(SessionPlaybackCommand::Play).unwrap();
        let mut pages = Pages(true);
        old.render_with_pages(&mut [[0.0; 2]; 384], &mut pages)
            .unwrap();
        let fade = ClipFade::new(512, 0, 0, 512).unwrap();
        editor
            .execute(ClipCommand::SetClipFadeEnvelope { clip, fade }.into())
            .unwrap();
        let mut next = build(editor.project());
        next.try_inherit_state_live_from(&mut old).unwrap();
        let mut block = [[0.0; 2]; 32];
        next.render_with_pages(&mut block, &mut pages).unwrap();
        assert_eq!(block[0], [0.5; 2]);
        assert!(block[31][0] < 0.3);
        pages.0 = false;
        let mut missing = [[0.0; 2]; 1];
        next.render_with_pages(&mut missing, &mut pages).unwrap();
        assert!((block[31][0] - missing[0][0]).abs() < 0.005);
    }
}
