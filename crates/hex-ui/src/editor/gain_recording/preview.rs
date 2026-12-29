//! Display-only projection of sink-confirmed volume values. Recorder receipt
//! and commit custody stay with the existing gain take.
use super::*;
use hex_project::LoopRegion;

impl EditorView {
    pub(in crate::editor) fn visit_gain_recording_preview(
        &self,
        track: TrackId,
        revision: u64,
        loop_region: Option<LoopRegion>,
        mut segment: impl FnMut((u64, f32), (u64, f32)),
    ) -> Option<(u64, f32)> {
        let recorder = &self.recording.gain;
        let mut tip = None;
        for take in &recorder.deferred_takes {
            if let Some(end) = take
                .take
                .gain_preview_end(self.project_generation, revision, track)
            {
                tip = trace(&take.events, Some(end), loop_region, &mut segment);
            }
        }
        if let Some(target) = recorder.target.filter(|target| {
            !recorder.cancelled
                && target.control == hex_engine::MixerRecordingControl::Gain
                && target.track_id == track.value()
                && target.project_generation == self.project_generation
                && recorder.revision == revision
                && matches!(recorder.mode, Mode::Touching | Mode::Finishing)
        }) && let Some(last) = recorder.events.last()
        {
            let end = self.audio_status().and_then(|status| {
                let performance_frame = status.performance_frame.load(Acquire);
                let content_frame = status.position.load(Acquire);
                // Extend the current hold only when both clocks agree on the
                // same pass. Receipts delimit wraps and transport changes.
                ((status.applied_revision.load(Acquire) == target.audio_revision
                    || status.recording_source().is_some_and(|source| {
                        Some(source.output_identity) == recorder.output_identity
                            && source.context.project_generation == target.project_generation
                            && source.context.editor_revision == revision
                    }))
                    && status.transport_epoch.load(Acquire) == target.transport_epoch
                    && content_frame >= last.content_frame
                    && performance_frame.checked_sub(last.performance_frame)
                        == content_frame.checked_sub(last.content_frame))
                .then_some(GainTakeEnd {
                    performance_frame,
                    content_frame,
                    loop_pass: last.loop_pass,
                })
            });
            return trace(&recorder.events, end, loop_region, segment);
        }
        if let Some(end) = recorder
            .sealed
            .as_ref()
            .and_then(|take| take.gain_preview_end(self.project_generation, revision, track))
        {
            return trace(&recorder.events, Some(end), loop_region, segment);
        }
        tip
    }
}

fn trace(
    events: &[AppliedGain],
    end: Option<GainTakeEnd>,
    loop_region: Option<LoopRegion>,
    mut segment: impl FnMut((u64, f32), (u64, f32)),
) -> Option<(u64, f32)> {
    let last = events.last()?;
    // Delivered passes describe earlier wraps even after Loop is switched off.
    let mut hold = |previous: &AppliedGain, frame: u64, pass: u64, next_gain: f32| {
        let start = previous.content_frame;
        let gain = previous.gain;
        if pass == previous.loop_pass && start <= frame {
            segment((start, gain), (frame, next_gain));
            return;
        } else if let Some(region) = loop_region.filter(|_| pass > previous.loop_pass) {
            segment((start, gain), (region.end(), gain));
            if pass - previous.loop_pass > 1 {
                segment((region.start(), gain), (region.end(), gain));
            }
            segment((region.start(), gain), (frame, gain));
        } else {
            return;
        }
        if gain != next_gain {
            segment((frame, gain), (frame, next_gain));
        }
    };
    for pair in events.windows(2) {
        hold(
            &pair[0],
            pair[1].content_frame,
            pair[1].loop_pass,
            pair[1].gain,
        );
    }
    if let Some(end) = end {
        hold(last, end.content_frame, end.loop_pass, last.gain);
        Some((end.content_frame, last.gain))
    } else {
        Some((last.content_frame, last.gain))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loop_release_keeps_the_wrap_and_the_tail_visible() {
        let start = AppliedGain {
            sequence: 1,
            performance_frame: 0,
            content_frame: 18,
            loop_pass: 0,
            gain: 0.6,
        };
        let end = GainTakeEnd {
            performance_frame: 15,
            content_frame: 23,
            loop_pass: 1,
        };
        let mut segments = Vec::new();
        trace(
            &[start],
            Some(end),
            Some(LoopRegion::new(10, 20, false).unwrap()),
            |from, to| segments.push((from.0, to.0)),
        );
        assert_eq!(segments, [(18, 20), (10, 23)]);
    }

    #[test]
    fn wraps_hold_the_delivered_value_without_joining_loop_edges() {
        let sample = |content_frame, loop_pass, gain| AppliedGain {
            sequence: 1,
            performance_frame: 0,
            content_frame,
            loop_pass,
            gain,
        };
        let mut segments = Vec::new();
        let end = trace(
            &[sample(15, 0, 0.2), sample(18, 0, 0.5), sample(13, 1, 0.8)],
            None,
            Some(LoopRegion::new(10, 20, true).unwrap()),
            |from, to| segments.push((from, to)),
        );
        assert_eq!(
            segments,
            [
                ((15, 0.2), (18, 0.5)),
                ((18, 0.5), (20, 0.5)),
                ((10, 0.5), (13, 0.5)),
                ((13, 0.5), (13, 0.8)),
            ]
        );
        assert_eq!(end, Some((13, 0.8)));
    }
}
