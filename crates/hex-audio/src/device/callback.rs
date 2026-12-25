//! Real-time host audio callback rendering, CPAL stream building, and output clock sampling.
use super::{
    BridgeStreamPlan, finish_host_chunk, record_callback_timing_optional, valid_transport_buffer,
};
use crate::audio_diagnostics::{AudioDiagnosticsFlags, CallbackPhases};
use crate::prepared;
use crate::sample_recording::OutputClockOrigin;
use cpal::{FromSample, SizedSample, traits::DeviceTrait};
use hex_engine::Frame;
use std::{
    sync::atomic::Ordering::{Acquire, Relaxed},
    time::Instant,
};

#[inline]
fn measure_phase<T>(
    clock: crate::callback_clock::CallbackClock,
    total: &mut Option<u64>,
    run: impl FnOnce() -> T,
) -> T {
    let Some(prior) = *total else {
        return run();
    };
    let start = clock.try_now_ns();
    let result = run();
    *total = clock
        .try_elapsed_ns(start)
        .and_then(|ns| prior.checked_add(ns));
    result
}

fn callback_quantum_frames(
    callback: &prepared::Callback,
    bridge_quantum: Option<u16>,
    max_block_frames: usize,
) -> usize {
    bridge_quantum
        .map(usize::from)
        .into_iter()
        .chain(callback.output_transport_quantum())
        .chain(callback.native_effect_quantum())
        .filter(|&quantum| quantum > 0)
        .min()
        .unwrap_or(max_block_frames)
        .min(max_block_frames)
}

#[derive(Clone, Copy)]
pub(super) struct HostCallbackConfig {
    pub(super) origin: OutputClockOrigin,
    pub(super) channels: usize,
    pub(super) rate: u32,
    pub(super) bridge_quantum: Option<u16>,
    pub(super) callback_clock: crate::callback_clock::CallbackClock,
}

pub(super) fn render_host_callback<T: SizedSample + FromSample<f32>>(
    callback: &mut prepared::Callback,
    status: &prepared::Status,
    data: &mut [T],
    info: &cpal::OutputCallbackInfo,
    config: HostCallbackConfig,
    previous_callback_start: &mut Option<Instant>,
) where
    f32: FromSample<T>,
{
    let HostCallbackConfig {
        origin,
        channels,
        rate,
        bridge_quantum,
        callback_clock,
    } = config;
    let start_ns = callback_clock.try_now_ns();
    let start = callback_clock.now_instant().unwrap_or_else(Instant::now);
    callback.with_host_callback_entry(start, |callback| {
        // Miss-only tracing needs the preceding entry and all phases even
        // though the deadline result is known only after the final chunk.
        let timing = status
            .audio_diagnostics_flags()
            .contains(AudioDiagnosticsFlags::TIMING_OR_MISSES);
        callback.begin_worker_timing(timing.then_some(callback_clock));
        let start_interval_ns = callback_start_interval(
            previous_callback_start,
            (timing && start_ns.is_some()).then_some(start),
        );
        let cpu_start = timing.then(crate::callback_clock::thread_cpu_ns).flatten();
        let playing_at_entry = timing && status.playing.load(Relaxed);
        let mut begin_block_ns = timing.then_some(0);
        let mut render_ns = timing.then_some(0);
        let mut post_render_ns = timing.then_some(0);
        measure_phase(callback_clock, &mut begin_block_ns, || {
            callback.begin_block()
        });
        if status.device_fault.load(Acquire) {
            callback.fence_device_fault();
            data.fill(T::from_sample(0.0));
            status.peak_left.store(0, Relaxed);
            status.peak_right.store(0, Relaxed);
            return;
        }
        if channels == 0 {
            callback.revoke_output_transport();
            data.fill(T::from_sample(0.0));
            callback.report_render_fault(
                Some(&hex_engine::Invalid("output host buffer has zero channels")),
                status.position.load(Relaxed),
            );
            return;
        }
        let mut block: [Frame; 256] = [[0.0; 2]; 256];
        let mut peaks = [0.0_f32; 2];
        let complete = data.len() / channels * channels;
        data[complete..].fill(T::from_sample(0.0));
        let has_plugin_quantum = bridge_quantum.is_some()
            || callback.output_transport_quantum().is_some()
            || callback.native_effect_quantum().is_some();
        if has_plugin_quantum && complete != data.len() {
            callback.revoke_output_transport();
            data.fill(T::from_sample(0.0));
            callback.report_render_fault(
                Some(&hex_engine::Invalid(
                    "plugin physical callback buffer is not channel-aligned",
                )),
                status.position.load(Relaxed),
            );
            return;
        }
        let total_frames = complete / channels;
        let mut offset_frames = 0;
        while offset_frames < total_frames {
            if offset_frames > 0 {
                measure_phase(callback_clock, &mut begin_block_ns, || {
                    callback.begin_block()
                });
                if status.device_fault.load(Acquire) {
                    callback.fence_device_fault();
                    data[offset_frames * channels..complete].fill(T::from_sample(0.0));
                    break;
                }
            }
            let chunk_frames = callback_quantum_frames(callback, bridge_quantum, block.len())
                .min(total_frames - offset_frames);
            let start_sample = offset_frames * channels;
            let end_sample = (offset_frames + chunk_frames) * channels;
            let chunk = &mut data[start_sample..end_sample];
            let frames = chunk_frames;
            if !valid_transport_buffer(callback, chunk.len(), channels) {
                callback.revoke_output_transport();
                data[start_sample..complete].fill(T::from_sample(0.0));
                callback.report_render_fault(
                    Some(&hex_engine::Invalid(
                        "plugin callback sub-slice exceeds its fixed quantum",
                    )),
                    status.position.load(Relaxed),
                );
                break;
            }
            if let Err(error) = callback.begin_native_effect_callback(frames) {
                data[start_sample..complete].fill(T::from_sample(0.0));
                callback.report_render_fault(Some(&error), status.position.load(Relaxed));
                break;
            }
            let block_start_frame = status.position.load(Relaxed);
            let rendered = measure_phase(callback_clock, &mut render_ns, || {
                callback.render(&mut block[..frames])
            });
            let delivered = measure_phase(callback_clock, &mut post_render_ns, || {
                let clock = sample_output_clock(info, offset_frames, origin);
                callback.set_sample_recording_output_clock(clock);
                if !finish_host_chunk(
                    callback,
                    chunk,
                    &mut block[..frames],
                    channels,
                    &rendered,
                    block_start_frame,
                    start,
                ) {
                    return false;
                }
                for stereo in &block[..frames] {
                    for channel in 0..2 {
                        peaks[channel] = peaks[channel].max(stereo[channel].abs());
                    }
                }
                true
            });
            callback.trace_publication_output(
                &block[..frames],
                delivered,
                info.timestamp().playback,
                offset_frames,
            );
            if !delivered {
                data[end_sample..complete].fill(T::from_sample(0.0));
                break;
            }
            offset_frames += frames;
        }
        status.record_output_peaks(peaks);
        let frames = data.len() / channels;
        let elapsed = callback_clock.try_elapsed_ns(start_ns);
        let deadline = record_callback_timing_optional(status, elapsed, frames, rate);
        if timing && let Some(elapsed) = elapsed {
            callback.trace_callback_timing(
                elapsed,
                deadline.unwrap_or(0),
                frames,
                start_interval_ns,
                Some(CallbackPhases {
                    playing_at_entry,
                    playing_at_exit: status.playing.load(Relaxed),
                    cpu_ns: crate::callback_clock::checked_elapsed_ns(
                        cpu_start,
                        crate::callback_clock::thread_cpu_ns(),
                    ),
                    begin_block_ns,
                    render_ns,
                    post_render_ns,
                    workers: callback.worker_timing(),
                }),
            );
        }
    });
}

pub(super) fn build<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    bridge: Option<BridgeStreamPlan>,
    mut data_guard: crate::native_callback_owner::Guard<
        crate::native_callback_owner::NativeCallbackOwner,
    >,
    mut error_guard: crate::native_callback_owner::Guard<
        crate::native_callback_owner::ErrorCallbackOwner,
    >,
) -> Result<cpal::Stream, cpal::Error>
where
    f32: FromSample<T>,
{
    let origin = device.id().map_or(OutputClockOrigin::Unknown, |id| {
        OutputClockOrigin::for_backend(id.host().name())
    });
    let channels = usize::from(config.channels);
    let rate = config.sample_rate;
    let bridge_quantum = bridge.map(|plan| plan.project_quantum);
    #[cfg(target_os = "macos")]
    let bounded_bridge =
        bridge.and_then(|plan| Some((plan.converting_device_rate?, plan.project_quantum)));
    // Prewarm the monotonic clock once on control before any callback executes.
    let callback_clock = crate::callback_clock::CallbackClock::prewarm_monotonic();
    let mut previous_callback_start = None;
    let data_callback = move |data: &mut [T], info: &cpal::OutputCallbackInfo| {
        let _rt_guard = hex_lattice_contract::enter_realtime_callback();
        let Some(owner) = data_guard.owner_mut() else {
            data.fill(T::from_sample(0.0));
            return;
        };
        owner.run(|callback, status| {
            render_host_callback(
                callback,
                status,
                data,
                info,
                HostCallbackConfig {
                    origin,
                    channels,
                    rate,
                    bridge_quantum,
                    callback_clock,
                },
                &mut previous_callback_start,
            );
        });
    };
    let error_callback = move |error: cpal::Error| {
        if let Some(owner) = error_guard.owner_mut() {
            if error.kind() == cpal::ErrorKind::Xrun {
                owner.report_xrun();
            } else {
                owner.report();
            }
        }
    };
    #[cfg(target_os = "macos")]
    if let Some((device_rate, limit)) = bounded_bridge {
        let cpal::platform::DeviceInner::CoreAudio(device) = device.as_inner();
        let stream = device.build_bounded_output_stream(
            *config,
            device_rate,
            limit,
            data_callback,
            error_callback,
        )?;
        return Ok(cpal::platform::StreamInner::CoreAudio(stream).into());
    }
    device.build_output_stream(*config, data_callback, error_callback, None)
}

pub(super) fn callback_start_interval(
    previous: &mut Option<Instant>,
    observed: Option<Instant>,
) -> Option<u64> {
    let before = std::mem::replace(previous, observed);
    let elapsed = observed?.checked_duration_since(before?)?;
    u64::try_from(elapsed.as_nanos()).ok()
}

fn sample_output_clock(
    info: &cpal::OutputCallbackInfo,
    offset_frames: usize,
    origin: OutputClockOrigin,
) -> Option<crate::sample_recording::OutputClock> {
    Some(crate::sample_recording::OutputClock {
        playback: info.timestamp().playback,
        offset_frames: u32::try_from(offset_frames).ok()?,
        graph_latency_frames: None,
        origin,
    })
}

#[cfg(test)]
mod output_clock_tests {
    use super::*;

    #[test]
    fn preserves_native_playback_instant_and_checked_chunk_offsets() {
        let playback = cpal::StreamInstant::new(25, 123);
        let info = cpal::OutputCallbackInfo::new(cpal::OutputStreamTimestamp {
            callback: cpal::StreamInstant::new(25, 100),
            playback,
        });
        let origin = OutputClockOrigin::AsioSystemTime;
        let clock = |offset| sample_output_clock(&info, offset, origin);
        assert_eq!(clock(0).unwrap().offset_frames, 0);
        let second = clock(256).unwrap();
        assert_eq!((second.playback, second.offset_frames), (playback, 256));
        let narrowed = clock(384).unwrap();
        assert_eq!((narrowed.playback, narrowed.offset_frames), (playback, 384));
        assert_eq!(second.origin, origin);
        assert!(clock(usize::MAX).is_none());
        assert!(clock((u32::MAX as usize) + 1).is_none());
        #[cfg(feature = "allocation-probe")]
        {
            let measured = allocation_counter::measure(|| {
                assert!(clock(256).is_some());
            });
            assert_eq!(
                (
                    measured.count_total,
                    measured.bytes_total,
                    measured.count_current,
                    measured.bytes_current
                ),
                (0, 0, 0, 0)
            );
        }
    }
}
