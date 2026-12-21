//! Host sample conversion, transport delivery validation, callback timing, and headless output.
#[cfg(feature = "worker-test-support")]
use super::WorkerPreparedOutput;
#[cfg(feature = "worker-test-support")]
use crate::lifecycle;
use crate::prepared;
use cpal::{FromSample, Sample, SizedSample};
use hex_engine::Frame;
use std::{sync::atomic::Ordering::Relaxed, time::Instant};

pub(crate) fn valid_transport_buffer(
    callback: &prepared::Callback,
    samples: usize,
    channels: usize,
) -> bool {
    callback
        .output_transport_quantum()
        .into_iter()
        .chain(callback.native_effect_quantum())
        .min()
        .is_none_or(|quantum| {
            channels != 0 && samples.is_multiple_of(channels) && samples / channels <= quantum
        })
}

pub(crate) fn finish_host_chunk<T: SizedSample + FromSample<f32>>(
    callback: &mut prepared::Callback,
    output: &mut [T],
    source: &mut [Frame],
    channels: usize,
    rendered: &Result<(), hex_engine::Invalid>,
    block_start_frame: u64,
    capture_start: Instant,
) -> bool
where
    f32: FromSample<T>,
{
    let valid = if callback.output_transport_quantum().is_some() {
        let staged = rendered.is_ok() && callback.stage_output_transport(source);
        let converted = staged && copy_host_chunk(output, source, channels);
        let delivery = callback.finish_output_transport(converted);
        finish_transport_copy(
            delivery,
            converted,
            rendered.is_ok(),
            output,
            source,
            channels,
        )
    } else {
        // Keep ordinary output on its existing direct conversion path.
        rendered.is_ok() && copy_host_chunk(output, source, channels)
    };
    let delivery = callback.finish_native_effect_callback(valid);
    let valid = finish_transport_copy(delivery, valid, rendered.is_ok(), output, source, channels);
    let _ = callback.finish_spectrum_block(capture_start, valid);
    callback.finish_sample_recording(valid);
    callback.finish_rolling_recorder(valid);
    callback.finish_midi_recording_quantum(valid);
    if !valid {
        output.fill(T::from_sample(0.0));
        source.fill([0.0; 2]);
        let transport_error = callback.output_transport_error();
        callback.report_render_fault(
            rendered.as_ref().err().or(transport_error.as_ref()),
            block_start_frame,
        );
    }
    callback.finish_gain_recording_quantum(valid);
    callback.finish_native_parameter_quantum(valid);
    callback.finish_foreign_parameter_delivery(valid);
    valid
}

/// Final host ownership boundary: a clean terminal cancellation after copying
/// still replaces that output with silence. It never accepts worker input.
pub(super) fn finish_transport_copy<T: SizedSample + FromSample<f32>>(
    delivery: prepared::OutputTransportDelivery,
    converted: bool,
    rendered: bool,
    output: &mut [T],
    source: &mut [Frame],
    channels: usize,
) -> bool
where
    f32: FromSample<T>,
{
    let valid = match delivery {
        prepared::OutputTransportDelivery::Accepted => converted,
        prepared::OutputTransportDelivery::Refused => false,
        prepared::OutputTransportDelivery::Cancelled => {
            source.fill([0.0; 2]);
            rendered && copy_host_chunk(output, source, channels)
        }
    };
    if !valid {
        output.fill(T::from_sample(0.0));
        source.fill([0.0; 2]);
    }
    valid
}

// Preserve the existing rounding (including subnormals) when the sum fits.
// A same-sign overflowing sum still has a representable mean: halving each
// operand first cannot overflow. Source finiteness is checked by the caller.
pub(super) fn mono_mean(left: f32, right: f32) -> f32 {
    let sum = left + right;
    if sum.is_finite() {
        sum * 0.5
    } else {
        left * 0.5 + right * 0.5
    }
}

fn host_value(stereo: &Frame, channels: usize, channel: usize) -> f32 {
    if channels == 1 {
        mono_mean(stereo[0], stereo[1])
    } else if channel < 2 {
        stereo[channel]
    } else {
        0.0
    }
}

// Validate the complete final channel/sample-format conversion before writing
// any host sample or publishing successful output evidence. The second pass
// copies the same deterministic conversions without temporary allocation.
// Supported i16/u16 retain CPAL's existing saturating conversion semantics;
// the f32 path retains finite values without clipping.
pub(super) fn copy_host_chunk<T: SizedSample + FromSample<f32>>(
    output: &mut [T],
    source: &[Frame],
    channels: usize,
) -> bool
where
    f32: FromSample<T>,
{
    // Stereo f32 is already in host order. Validate the whole block before
    // touching output, then let the identity conversion become a slice copy.
    if channels == 2 && T::FORMAT == cpal::SampleFormat::F32 {
        let samples = source.as_flattened();
        if samples.len() != output.len() || !hex_engine::all_finite_frames(source) {
            output.fill(T::from_sample(0.0));
            return false;
        }
        for (out, &sample) in output.iter_mut().zip(samples) {
            *out = T::from_sample(sample);
        }
        return true;
    }
    let valid = source.len().checked_mul(channels) == Some(output.len())
        && host_samples_are_finite::<T>(source, channels);
    if !valid {
        output.fill(T::from_sample(0.0));
        return false;
    }
    for (frame, stereo) in output.chunks_mut(channels).zip(source) {
        for (channel, sample) in frame.iter_mut().enumerate() {
            *sample = T::from_sample(host_value(stereo, channels, channel));
        }
    }
    true
}

fn host_samples_are_finite<T: SizedSample + FromSample<f32>>(
    source: &[Frame],
    channels: usize,
) -> bool
where
    f32: FromSample<T>,
{
    channels != 0
        && source.iter().all(|stereo| {
            stereo.iter().all(|sample| sample.is_finite())
                && (0..channels).all(|channel| {
                    let converted = T::from_sample(host_value(stereo, channels, channel));
                    f32::from_sample(converted).is_finite()
                })
        })
}

#[cfg(feature = "worker-test-support")]
pub(crate) fn headless_worker_output(
    rate: u32,
) -> Result<(WorkerPreparedOutput, crate::worker_fixture::HeadlessBackend), String> {
    headless_worker_output_with_options(rate, false, 0)
}

#[cfg(feature = "worker-test-support")]
pub(crate) fn headless_worker_output_with_outcomes(
    rate: u32,
    reliable: bool,
) -> Result<(WorkerPreparedOutput, crate::worker_fixture::HeadlessBackend), String> {
    headless_worker_output_with_options(rate, reliable, 0)
}

#[cfg(feature = "worker-test-support")]
pub(crate) fn headless_worker_output_with_options(
    rate: u32,
    reliable: bool,
    worker_count: usize,
) -> Result<(WorkerPreparedOutput, crate::worker_fixture::HeadlessBackend), String> {
    let lease = lifecycle::Lease::acquire()?;
    let (mut control, mut callback) = prepared::channel(rate).map_err(|e| e.to_string())?;
    if worker_count > 0 {
        let pool = crate::worker_pool::AudioWorkerPool::new(worker_count, rate)
            .map_err(|e| e.to_string())?;
        callback.attach_worker_pool_on_control(pool);
    }
    let action_outcomes = if reliable {
        Some(
            control
                .enable_action_outcomes_on_control(&mut callback)
                .map_err(str::to_owned)?,
        )
    } else {
        None
    };
    control
        .configure_plugin_callback_quantum(
            &mut callback,
            hex_plugin_host::transport::MAX_FRAMES as u16,
        )
        .map_err(|error| error.to_string())?;
    let root = control.native_candidate_root();
    let (data, errors, terminals, client, mut publication) =
        crate::native_callback_owner::reserve_native_worker(control, callback, None);
    let native = crate::native_callback_owner::NativeRetirement::new(terminals, root);
    let mut stream = lifecycle::StreamOwner::prepared_custody(lease, None, native);
    stream.expose_headless_backend();
    publication
        .control()
        .ok_or("worker publication endpoint unavailable")?
        .enable_native_custody()?;
    Ok((
        WorkerPreparedOutput {
            _stream: stream,
            publication,
            client: Some(client),
            action_outcomes,
            sample_rate: rate,
            buffer_size_frames: None,
            label: "headless constructor fixture".into(),
            spectrum_error: None,
            route: None,
        },
        crate::worker_fixture::HeadlessBackend::new(data, errors),
    ))
}

pub(super) fn record_callback_timing_optional(
    status: &prepared::Status,
    elapsed: Option<u64>,
    frames: usize,
    rate: u32,
) -> Option<u64> {
    let Some(elapsed) = elapsed else {
        status.cpu_meter.record_clock_unavailable();
        return crate::cpu_meter::callback_deadline_ns(frames, rate);
    };
    record_callback_timing(status, elapsed, frames, rate)
}

pub(super) fn record_callback_timing(
    status: &prepared::Status,
    elapsed: u64,
    frames: usize,
    rate: u32,
) -> Option<u64> {
    status.cpu_meter.record(elapsed, frames, rate);
    status.callback_max_ns.fetch_max(elapsed, Relaxed);
    let deadline = crate::cpu_meter::callback_deadline_ns(frames, rate);
    if let Some(deadline) = deadline
        && elapsed > deadline
    {
        // The output callback is the sole writer. Publish the count last.
        let number = status.deadline_misses.load(Relaxed).wrapping_add(1);
        status
            .cpu_meter
            .record_miss(crate::cpu_meter::DeadlineMiss {
                number,
                elapsed_ns: elapsed,
                deadline_ns: deadline,
                frames,
                rate,
                arrangement_frame: status.position.load(Relaxed),
                performance_frame: status.performance_frame.load(Relaxed),
                revision: status.applied_revision.load(Relaxed),
                playing: status.playing.load(Relaxed),
            });
        status
            .deadline_misses
            .store(number, std::sync::atomic::Ordering::Release);
    }
    deadline
}
