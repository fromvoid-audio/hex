//! Shared track mix/fader/send/capture accumulation and sorted release-cursor traversal
//! used by both parallel-wave and inline route-chunk rendering paths.

use super::super::*;

#[derive(Clone, Copy)]
pub(super) struct TrackMixOptions {
    pub(super) live_target: bool,
    pub(super) already_mixed: bool,
    pub(super) smoothing: bool,
}

pub(super) fn advance_track_index_range<T>(
    entries: &[T],
    cursor: &mut usize,
    track_index: usize,
    entry_track: impl Fn(&T) -> usize,
) -> std::ops::Range<usize> {
    while entries
        .get(*cursor)
        .is_some_and(|entry| entry_track(entry) < track_index)
    {
        *cursor += 1;
    }
    let first = *cursor;
    while entries
        .get(*cursor)
        .is_some_and(|entry| entry_track(entry) == track_index)
    {
        *cursor += 1;
    }
    first..*cursor
}

pub(super) fn advance_release_range(
    entries: &[ReleaseEntry],
    cursor: &mut usize,
    track_index: usize,
) -> std::ops::Range<usize> {
    advance_track_index_range(entries, cursor, track_index, |entry| {
        entry.location.track_index()
    })
}

impl SessionPlayback {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn mix_rendered_track_chunk(
        &mut self,
        index: usize,
        track: &crate::Track,
        sample_rate: u32,
        arrangement_frame: u64,
        frame_offset: usize,
        render_output: &mut [Frame],
        output: &mut [Frame],
        capture: &mut Option<&mut dyn CaptureSink>,
        options: TrackMixOptions,
    ) -> Result<(), SessionPlaybackError> {
        let capture_id = OutputCaptureId::Track(self.route_scratch[index].id);
        let recording_track =
            self.revision.gain_recording_track() == Some(self.route_scratch[index].id);
        let recording_override = self.gain_recording_override.filter(|_| recording_track);
        for (frame_index, source) in render_output.iter_mut().enumerate() {
            let content_frame = arrangement_frame
                .checked_add(frame_index as u64)
                .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
            let live_gain = if recording_track {
                self.live_gain_scratch
                    .next(track, content_frame, recording_override, sample_rate)
            } else {
                None
            };
            let mix = if let Some(gain) = live_gain {
                track.recording_mix(gain)
            } else if track.has_gain_automation() {
                track.mix_at(content_frame)
            } else {
                track.mix()
            };
            let mix = if track.has_gain_automation() || recording_override.is_some() {
                self.track_fader_scratch[index].follow(mix.channel_gain());
                if self.track_fader_scratch[index].mute_active() {
                    let scale = self.track_fader_scratch[index].next_mute_scale();
                    let gain = mix.channel_gain();
                    mix.with_channel_gain([gain[0] * scale, gain[1] * scale])
                } else {
                    mix
                }
            } else if options.smoothing {
                mix.with_channel_gain(self.track_fader_scratch[index].next())
            } else {
                mix
            };
            let mix = if options.live_target {
                mix.without_effects()
            } else {
                mix
            };
            let contribution = if options.already_mixed {
                let scaled = if self.track_fader_scratch[index].mute_active() {
                    let scale = self.track_fader_scratch[index].next_mute_scale();
                    [source[0] * scale, source[1] * scale]
                } else {
                    *source
                };
                // Preserve the analytic per-voice fader summation order.
                output[frame_index][0] += scaled[0];
                output[frame_index][1] += scaled[1];
                scaled
            } else if track.sends().is_empty() {
                mix.add_frame(&mut output[frame_index], *source);
                mix.apply_frame(*source)
            } else {
                let contribution = mix.apply_frame(*source);
                output[frame_index][0] += contribution[0];
                output[frame_index][1] += contribution[1];
                for (send_index, send) in track.sends().iter().enumerate() {
                    let send_gain = track.send_gain_at(send_index, content_frame);
                    let target = self
                        .return_scratch
                        .get_mut(send.return_index)
                        .ok_or(SessionPlaybackError::DeviceRuntime)?;
                    target[frame_index][0] += contribution[0] * send_gain;
                    target[frame_index][1] += contribution[1] * send_gain;
                }
                contribution
            };
            if capture.is_some() || self.device_metering {
                *source = contribution;
            }
        }
        if let Some(capture) = capture.as_mut() {
            capture.add(capture_id, frame_offset, render_output)?;
        }
        Ok(())
    }
}
