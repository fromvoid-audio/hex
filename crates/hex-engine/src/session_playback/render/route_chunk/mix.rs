//! Shared track mix/fader/send/capture accumulation and sorted release-cursor traversal
//! used by both parallel-wave and inline route-chunk rendering paths.

use super::super::*;

#[derive(Clone, Copy)]
pub(super) struct TrackMixOptions {
    pub(super) live_target: bool,
    pub(super) already_mixed: bool,
    pub(super) smoothing: bool,
}

#[derive(Clone, Copy)]
pub(super) struct TrackMixChunk<'a> {
    pub(super) index: usize,
    pub(super) track: &'a crate::Track,
    pub(super) sample_rate: u32,
    pub(super) arrangement_frame: u64,
    pub(super) frame_offset: usize,
    pub(super) options: TrackMixOptions,
    pub(super) daw: Option<&'a crate::daw_modulation::DawModulationRuntime>,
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

/// Run `f` with a zero-initialized stack frame buffer tightly sized to `len`
/// (up to 256 frames) so 64/128-frame callbacks avoid zeroing unused tail frames.
#[inline]
pub(super) fn with_zeroed_track_buffer<R>(len: usize, f: impl FnOnce(&mut [Frame]) -> R) -> R {
    if len <= 64 {
        let mut buffer = [[0.0; 2]; 64];
        f(&mut buffer[..len])
    } else if len <= 128 {
        let mut buffer = [[0.0; 2]; 128];
        f(&mut buffer[..len])
    } else {
        let mut buffer = [[0.0; 2]; 256];
        f(&mut buffer[..len])
    }
}

#[inline]
fn accumulate_frames(output: &mut [Frame], source: &[Frame]) {
    for (out, src) in output.iter_mut().zip(source.iter()) {
        out[0] += src[0];
        out[1] += src[1];
    }
}

#[inline]
fn accumulate_scaled_frames(
    output: &mut [Frame],
    source: &mut [Frame],
    gain: [f32; 2],
    write_back: bool,
) {
    let [gl, gr] = gain;
    if gl == 1.0 && gr == 1.0 {
        accumulate_frames(output, source);
    } else if write_back {
        for (out, src) in output.iter_mut().zip(source.iter_mut()) {
            let c0 = src[0] * gl;
            let c1 = src[1] * gr;
            out[0] += c0;
            out[1] += c1;
            *src = [c0, c1];
        }
    } else {
        for (out, src) in output.iter_mut().zip(source.iter()) {
            out[0] += src[0] * gl;
            out[1] += src[1] * gr;
        }
    }
}

impl SessionPlayback {
    pub(super) fn mix_rendered_track_chunk(
        &mut self,
        chunk: TrackMixChunk<'_>,
        render_output: &mut [Frame],
        output: &mut [Frame],
        capture: &mut Option<&mut dyn CaptureSink>,
    ) -> Result<(), SessionPlaybackError> {
        let TrackMixChunk {
            index,
            track,
            sample_rate,
            arrangement_frame,
            frame_offset,
            options,
            daw,
        } = chunk;
        let len = render_output.len();
        if len > 0 && arrangement_frame.checked_add((len - 1) as u64).is_none() {
            return Err(SessionPlaybackError::ArithmeticOverflow);
        }
        let Some(output) = output.get_mut(..len) else {
            return Err(SessionPlaybackError::DeviceRuntime);
        };
        let capture_id = OutputCaptureId::Track(self.scratch.routes[index].id);
        let track_id = self.scratch.routes[index].id;
        let recording_track = self.revision.gain_recording_track() == Some(track_id);
        let mixer_recording_track = self.scratch.mixer_recording.affects_track(track_id);
        let recording_override = self
            .capture_gain
            .gain_recording_override
            .filter(|_| recording_track);
        let daw_modulated_track = daw.is_some_and(|d| d.affects_track(track_id));
        let write_back = capture.is_some() || self.telemetry.device_metering;
        let static_mix = !recording_track
            && !mixer_recording_track
            && !daw_modulated_track
            && !track.has_gain_automation()
            && !options.smoothing
            && !self.scratch.track_faders[index].mute_active()
            && track.sends().is_empty();

        if static_mix {
            if options.already_mixed {
                accumulate_frames(output, render_output);
            } else {
                let mix = if options.live_target {
                    track.mix().without_effects()
                } else {
                    track.mix()
                };
                if mix.muted() {
                    for out in output.iter_mut() {
                        out[0] += 0.0;
                        out[1] += 0.0;
                    }
                    if write_back {
                        render_output.fill([0.0; 2]);
                    }
                } else if let Some(gain) = mix.direct_channel_gains() {
                    accumulate_scaled_frames(output, render_output, gain, write_back);
                } else {
                    for (out, src) in output.iter_mut().zip(render_output.iter_mut()) {
                        let contribution = mix.apply_frame(*src);
                        out[0] += contribution[0];
                        out[1] += contribution[1];
                        if write_back {
                            *src = contribution;
                        }
                    }
                }
            }
            if let Some(capture) = capture.as_mut() {
                capture.add(capture_id, frame_offset, render_output)?;
            }
            return Ok(());
        }

        let return_buses = self.revision.arrangement().return_buses();
        for (frame_index, source) in render_output.iter_mut().enumerate() {
            let content_frame = arrangement_frame
                .checked_add(frame_index as u64)
                .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
            let live_gain = if recording_track {
                self.scratch
                    .live_gain
                    .next(track, content_frame, recording_override, sample_rate)
            } else {
                None
            };
            let live_mixer = if mixer_recording_track {
                self.scratch.mixer_recording.next_for_track(
                    track,
                    return_buses,
                    content_frame,
                    sample_rate,
                )
            } else {
                Default::default()
            };
            let daw_gain = daw.and_then(|d| d.track_gain_at(track_id, frame_index));
            let daw_pan = daw.and_then(|d| d.track_pan_at(track_id, frame_index));
            let has_daw_mix = daw_gain.is_some() || daw_pan.is_some();
            let mix = if live_mixer.has_mix_override() || has_daw_mix {
                track.mix_with_live_override(
                    content_frame,
                    live_mixer.gain.or(live_gain).or(daw_gain),
                    live_mixer.balance.or(daw_pan),
                    live_mixer.muted,
                )
            } else if let Some(gain) = live_gain {
                track.recording_mix(content_frame, gain)
            } else if track.has_gain_automation() {
                track.mix_at(content_frame)
            } else {
                track.mix()
            };
            let tap_fader = self.scratch.track_faders[index];
            let mix = if live_gain.is_some() || live_mixer.has_mix_override() || has_daw_mix {
                self.scratch.track_faders[index].follow(mix.channel_gain());
                if self.scratch.track_faders[index].mute_active() {
                    let scale = self.scratch.track_faders[index].next_mute_scale();
                    let gain = mix.channel_gain();
                    mix.with_channel_gain([gain[0] * scale, gain[1] * scale])
                } else {
                    mix
                }
            } else if track.has_gain_automation() || recording_override.is_some() {
                let gain = self.scratch.track_faders[index].next_automated(mix.channel_gain());
                mix.with_channel_gain(gain)
            } else if options.smoothing {
                mix.with_channel_gain(self.scratch.track_faders[index].next())
            } else {
                mix
            };
            let mix = if options.live_target {
                mix.without_effects()
            } else {
                mix
            };
            let contribution = if options.already_mixed {
                let scaled = if self.scratch.track_faders[index].mute_active() {
                    let scale = self.scratch.track_faders[index].next_mute_scale();
                    [source[0] * scale, source[1] * scale]
                } else {
                    *source
                };
                // Preserve the analytic per-voice fader summation order.
                output[frame_index][0] += scaled[0];
                output[frame_index][1] += scaled[1];
                scaled
            } else if track.sends().is_empty() && !live_mixer.has_extra_sends() {
                let contribution = mix.apply_frame(*source);
                output[frame_index][0] += contribution[0];
                output[frame_index][1] += contribution[1];
                contribution
            } else {
                let contribution = mix.apply_frame(*source);
                output[frame_index][0] += contribution[0];
                output[frame_index][1] += contribution[1];
                for (send_index, send) in track.sends().iter().enumerate() {
                    let return_index = send.return_index;
                    let send_gain = live_mixer
                        .send_override(send_index)
                        .or_else(|| {
                            daw.and_then(|d| {
                                d.track_send_at(
                                    track_id,
                                    return_buses[return_index].id,
                                    frame_index,
                                )
                            })
                        })
                        .unwrap_or_else(|| track.send_gain_at(send_index, content_frame));
                    let contribution = if return_buses[return_index].pre_fader {
                        tap_fader.pre_fader(mix, *source)
                    } else {
                        contribution
                    };
                    let target = self
                        .scratch
                        .returns
                        .get_mut(send.return_index)
                        .ok_or(SessionPlaybackError::DeviceRuntime)?;
                    target[frame_index][0] += contribution[0] * send_gain;
                    target[frame_index][1] += contribution[1] * send_gain;
                }
                for &(return_index, send_gain) in live_mixer.extra_sends() {
                    let contribution = if return_buses[return_index].pre_fader {
                        tap_fader.pre_fader(mix, *source)
                    } else {
                        contribution
                    };
                    let target = self
                        .scratch
                        .returns
                        .get_mut(return_index)
                        .ok_or(SessionPlaybackError::DeviceRuntime)?;
                    target[frame_index][0] += contribution[0] * send_gain;
                    target[frame_index][1] += contribution[1] * send_gain;
                }
                contribution
            };
            if write_back {
                *source = contribution;
            }
        }
        if let Some(capture) = capture.as_mut() {
            capture.add(capture_id, frame_offset, render_output)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PreparedTrackMix;

    #[test]
    fn static_mix_helpers_match_scalar_oracle_bit_for_bit() {
        let input: Vec<Frame> = (0..128)
            .map(|i| {
                let x = (i as f32 - 64.0) * 0.013_7;
                [x, -x * 0.75]
            })
            .collect();
        let base_out: Vec<Frame> = (0..128)
            .map(|i| [(i as f32) * 0.001, -(i as f32) * 0.002])
            .collect();

        for gain in [[1.0, 1.0], [0.5, 0.25], [0.0, 0.0], [1.25, 0.8]] {
            let mix = PreparedTrackMix::identity().with_channel_gain(gain);
            for write_back in [false, true] {
                let mut fast_out = base_out.clone();
                let mut fast_src = input.clone();
                accumulate_scaled_frames(&mut fast_out, &mut fast_src, gain, write_back);

                let mut oracle_out = base_out.clone();
                let mut oracle_src = input.clone();
                for (out, src) in oracle_out.iter_mut().zip(oracle_src.iter_mut()) {
                    let c = mix.apply_frame(*src);
                    out[0] += c[0];
                    out[1] += c[1];
                    if write_back {
                        *src = c;
                    }
                }
                for i in 0..128 {
                    assert_eq!(fast_out[i][0].to_bits(), oracle_out[i][0].to_bits());
                    assert_eq!(fast_out[i][1].to_bits(), oracle_out[i][1].to_bits());
                    assert_eq!(fast_src[i][0].to_bits(), oracle_src[i][0].to_bits());
                    assert_eq!(fast_src[i][1].to_bits(), oracle_src[i][1].to_bits());
                }
            }
        }
    }

    #[test]
    fn with_zeroed_track_buffer_provides_exact_zeroed_slice_across_block_sizes() {
        for len in [0, 1, 63, 64, 65, 128, 129, 256] {
            let observed = with_zeroed_track_buffer(len, |buf| {
                assert_eq!(buf.len(), len);
                assert!(buf.iter().all(|f| *f == [0.0, 0.0]));
                buf.len()
            });
            assert_eq!(observed, len);
        }
    }
}
