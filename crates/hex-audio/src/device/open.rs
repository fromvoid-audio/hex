//! CPAL output stream opening, device selection, and bridge callback buffer sizing.
use super::{
    PreparedOutput, PreparedOutputKind, WorkerPreparedOutput, build, negotiate_output_buffer_plan,
};
use crate::open_outcome::{BACKEND_CONVERTS_OUTPUT_RATE, OutputOpenError, negotiate_stream_rate};
use crate::spectrum_worker::{
    SpectrumReader, SpectrumStamp, SpectrumTargetId, spawn_spectrum_worker,
};
use crate::{lifecycle, prepared};
use cpal::traits::DeviceTrait;
use std::sync::Arc;

pub(crate) struct Opened {
    stream: lifecycle::StreamOwner,
    legacy: Option<prepared::Control>,
    publication: Option<prepared::WorkerControl>,
    client: Option<prepared::Client>,
    action_outcomes: Option<prepared::ActionOutcomeReader>,
    sample_rate: u32,
    buffer_size_frames: Option<u32>,
    label: String,
    spectrum: Option<SpectrumReader>,
    spectrum_error: Option<String>,
    route: Option<crate::OutputRoute>,
}
impl Opened {
    pub(crate) fn into_legacy(self) -> Result<PreparedOutput, String> {
        Ok(PreparedOutput {
            _stream: self.stream,
            control: self.legacy.ok_or("legacy audio endpoint unavailable")?,
            sample_rate: self.sample_rate,
            label: self.label,
            spectrum: self.spectrum,
            spectrum_error: self.spectrum_error,
        })
    }
    pub(crate) fn into_worker(self) -> Result<WorkerPreparedOutput, String> {
        Ok(WorkerPreparedOutput {
            _stream: self.stream,
            publication: self
                .publication
                .ok_or("worker publication endpoint unavailable")?,
            client: Some(self.client.ok_or("worker command endpoint unavailable")?),
            action_outcomes: self.action_outcomes,
            sample_rate: self.sample_rate,
            buffer_size_frames: self.buffer_size_frames,
            label: self.label,
            spectrum_error: self.spectrum_error,
            route: self.route,
        })
    }
}
pub(crate) fn open_prepared(
    expected_sample_rate: Option<u32>,
    lease: lifecycle::Lease,
    kind: PreparedOutputKind,
) -> Result<Opened, OutputOpenError> {
    open_prepared_with_selection(
        expected_sample_rate,
        &crate::output_devices::OutputDeviceSelection::default(),
        lease,
        kind,
    )
}

pub(crate) fn open_prepared_with_selection(
    expected_sample_rate: Option<u32>,
    selection: &crate::output_devices::OutputDeviceSelection,
    lease: lifecycle::Lease,
    kind: PreparedOutputKind,
) -> Result<Opened, OutputOpenError> {
    let worker = matches!(
        kind,
        PreparedOutputKind::Worker(_) | PreparedOutputKind::WorkerReliable(_)
    );
    let device =
        crate::output_devices::resolve_output_device_on_control(selection.device_uid.as_deref())?;
    let supported = device.default_output_config().map_err(|e| e.to_string())?;
    let route = crate::output_route::route_of(&device);
    let mut config = supported.config();
    let device_rate = config.sample_rate;
    // A converting backend runs the stream at the project rate; the device's
    // nominal rate is left as the user set it (see `open_outcome`).
    config.sample_rate = negotiate_stream_rate(
        expected_sample_rate,
        device_rate,
        BACKEND_CONVERTS_OUTPUT_RATE,
    )?;
    if config.channels == 0 {
        return Err("output device has no channels".into());
    }
    let sample_format = supported.sample_format();
    if !matches!(
        sample_format,
        cpal::SampleFormat::F32
            | cpal::SampleFormat::I16
            | cpal::SampleFormat::I24
            | cpal::SampleFormat::I32
            | cpal::SampleFormat::U16
    ) {
        return Err(format!("unsupported output format: {sample_format:?}").into());
    }

    // CPAL's CoreAudio fixed request changes a device-wide property. Apply it
    // only when explicitly requested by the user's buffer preference or the
    // plugin bridge profile.
    let buffer_plan = negotiate_output_buffer_plan(
        *supported.buffer_size(),
        selection.buffer_size_frames,
        kind,
        device_rate,
        config.sample_rate,
    )?;
    let bridge = buffer_plan.bridge;
    if let Some(frames) = buffer_plan.hardware_buffer {
        config.buffer_size = cpal::BufferSize::Fixed(frames);
    }

    let (capture, mut spectrum, spectrum_reaper, spectrum_error) =
        if hex_lattice_contract::is_supported_device_sample_rate(config.sample_rate) {
            let initial = SpectrumStamp {
                target: SpectrumTargetId(0),
                generation: 0,
                sample_rate_hz: config.sample_rate,
                applied_revision: 0,
            };
            let spawned = if worker {
                crate::spectrum_worker::spawn_native_spectrum_worker(initial)
            } else {
                spawn_spectrum_worker(initial)
            };
            match spawned {
                Ok((capture, reader, reaper)) => (Some(capture), Some(reader), Some(reaper), None),
                Err(error) => (None, None, None, Some(error.to_string())),
            }
        } else {
            (
                None,
                None,
                None,
                Some(format!(
                    "spectrum analysis unavailable at {} hz; supported range is {}..={} hz",
                    config.sample_rate,
                    hex_lattice_contract::MIN_DEVICE_SAMPLE_RATE,
                    hex_lattice_contract::MAX_DEVICE_SAMPLE_RATE,
                )),
            )
        };
    let channel_result = prepared::channel_with_interface_and_buffer(
        config.sample_rate,
        capture,
        Some(device_rate),
        buffer_plan.hardware_buffer,
    );
    let (mut control, mut callback) = match channel_result {
        Ok(channel) => channel,
        Err(error) => {
            // Even pre-channel failure transfers the actual worker/lease to
            // persistent lifecycle custody; no consuming join loses a panic.
            drop(lifecycle::StreamOwner::failed_preparation_custody(
                lease,
                spectrum_reaper,
            ));
            return Err(error.to_string().into());
        }
    };
    if config.sample_rate == device_rate && bridge.is_none() {
        control
            .input_monitor
            .bind_output_on_control(device.id().ok(), buffer_plan.hardware_buffer);
    }
    if let Some(pool) = crate::worker_pool::AudioWorkerPool::for_output(
        config.sample_rate,
        device_rate,
        buffer_plan.hardware_buffer,
        crate::worker_pool::device_workgroup_on_control(&device).as_ref(),
    ) {
        callback.attach_worker_pool_on_control(pool);
    }
    let action_outcomes = if matches!(kind, PreparedOutputKind::WorkerReliable(_)) {
        match control.enable_action_outcomes_on_control(&mut callback) {
            Ok(reader) => Some(reader),
            Err(error) => {
                drop(lifecycle::StreamOwner::failed_preparation_custody(
                    lease,
                    spectrum_reaper,
                ));
                return Err(error.to_owned().into());
            }
        }
    } else {
        None
    };
    if let Some(plan) = bridge
        && let Err(error) =
            control.configure_plugin_callback_quantum(&mut callback, plan.project_quantum)
    {
        drop(lifecycle::StreamOwner::failed_preparation_custody(
            lease,
            spectrum_reaper,
        ));
        return Err(error.to_string().into());
    }
    let root = control.native_candidate_root();
    let (data_guard, error_guard, terminals, mut legacy_control, mut worker_control, client) =
        if worker {
            let (data, errors, terminals, client, publication) =
                crate::native_callback_owner::reserve_native_worker(
                    control,
                    callback,
                    spectrum.take(),
                );
            (
                data,
                errors,
                terminals,
                None,
                Some(publication),
                Some(client),
            )
        } else {
            let (data, errors, terminals) =
                crate::native_callback_owner::reserve_native(callback, Arc::clone(&control.status));
            (data, errors, terminals, Some(control), None, None)
        };
    let native = crate::native_callback_owner::NativeRetirement::new(terminals, root);
    // Anchor both terminal receivers and lease BEFORE CPAL can start or
    // retain a callback. Only mark backend exposure once `build` returns a
    // live `cpal::Stream` handle (`set_stream`); failed construction drops its
    // callback guards cleanly and must not latch permanent Retirement.
    let mut stream_owner = lifecycle::StreamOwner::prepared_custody(lease, spectrum_reaper, native);
    if let Some(control) = legacy_control.as_mut() {
        control.enable_native_custody()?;
    }
    if let Some(worker) = worker_control.as_mut() {
        worker
            .control()
            .ok_or("worker publication endpoint unavailable")?
            .enable_native_custody()?;
    }
    let stream = if sample_format == cpal::SampleFormat::F32 {
        build::<f32>(&device, &config, bridge, data_guard, error_guard)
    } else if sample_format == cpal::SampleFormat::I16 {
        build::<i16>(&device, &config, bridge, data_guard, error_guard)
    } else if sample_format == cpal::SampleFormat::I24 {
        build::<cpal::I24>(&device, &config, bridge, data_guard, error_guard)
    } else if sample_format == cpal::SampleFormat::I32 {
        build::<i32>(&device, &config, bridge, data_guard, error_guard)
    } else {
        build::<u16>(&device, &config, bridge, data_guard, error_guard)
    }
    .map_err(|error| error.to_string())?;
    stream_owner.set_stream(stream);
    stream_owner.play()?;
    let buffer_suffix = buffer_plan
        .hardware_buffer
        .map_or_else(String::new, |frames| format!(" · {frames} frames"));
    let backend = device
        .id()
        .map(|id| id.host())
        .unwrap_or_else(|_| cpal::default_host().id());
    let label = if config.sample_rate == device_rate {
        format!(
            "{backend} · {} hz{buffer_suffix} · {} channels",
            config.sample_rate, config.channels
        )
    } else {
        format!(
            "{backend} · {} hz converted to device {} hz{buffer_suffix} · {} channels",
            config.sample_rate, device_rate, config.channels
        )
    };
    Ok(Opened {
        stream: stream_owner,
        legacy: legacy_control,
        publication: worker_control,
        client,
        action_outcomes,
        sample_rate: config.sample_rate,
        buffer_size_frames: buffer_plan.hardware_buffer,
        label,
        spectrum,
        spectrum_error,
        route,
    })
}

/// Select within the device's reported finite range and the existing bridge
/// cap when possible. Returns `Ok(None)` when the device reports an unknown
/// range or its minimum hardware buffer exceeds `cap` so the callback can
/// sub-slice physical callbacks into bounded `<= project_quantum` quanta.
/// Malformed ranges (`min == 0` or `min > max`) still refuse explicitly.
pub(super) fn bridge_callback_request(
    supported: cpal::SupportedBufferSize,
    cap: u32,
    prefer_power_of_two: bool,
) -> Result<Option<u16>, String> {
    let cpal::SupportedBufferSize::Range { min, max } = supported else {
        return Ok(None);
    };
    if min == 0 || min > max {
        return Err("output device reported an invalid buffer range for plugin processing".into());
    }
    let frames = max.min(cap);
    if min > frames {
        return Ok(None);
    }
    let frames = if prefer_power_of_two {
        let conventional = 1 << frames.ilog2();
        if conventional >= min {
            conventional
        } else {
            frames
        }
    } else {
        frames
    };
    u16::try_from(frames)
        .map(Some)
        .map_err(|_| "plugin callback size exceeds its supported range".into())
}
