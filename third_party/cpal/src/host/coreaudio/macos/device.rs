use std::{
    ffi::c_void,
    fmt,
    mem::{self, size_of},
    ptr::{null, NonNull},
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc::{channel, RecvTimeoutError},
        Arc, Mutex, OnceLock,
    },
    time::{Duration, Instant},
};

use coreaudio::audio_unit::{
    audio_format::LinearPcmFlags,
    macos_helpers::{
        audio_unit_from_device_id_uninitialized, find_matching_physical_format, get_device_name,
        set_device_physical_stream_format, RateListener,
    },
    render_callback::{self, data},
    AudioUnit, Element, SampleFormat as CoreAudioSampleFormat, Scope, StreamFormat,
};
use objc2_audio_toolbox::{
    kAudioOutputUnitProperty_CurrentDevice, kAudioOutputUnitProperty_EnableIO,
    kAudioUnitProperty_Latency, kAudioUnitProperty_MaximumFramesPerSlice,
    kAudioUnitProperty_StreamFormat, AudioUnitAddPropertyListener, AudioUnitGetProperty,
    AudioUnitRemovePropertyListenerWithUserData,
};
use objc2_core_audio::{
    kAudioAggregateDeviceClassID, kAudioDevicePropertyAvailableNominalSampleRates,
    kAudioDevicePropertyBufferFrameSize, kAudioDevicePropertyBufferFrameSizeRange,
    kAudioDevicePropertyDeviceIsAlive, kAudioDevicePropertyDeviceUID, kAudioDevicePropertyLatency,
    kAudioDevicePropertyNominalSampleRate, kAudioDevicePropertySafetyOffset,
    kAudioDevicePropertyStreamConfiguration, kAudioDevicePropertyStreamFormat,
    kAudioDevicePropertyStreams, kAudioHardwareBadDeviceError, kAudioHardwareBadObjectError,
    kAudioHardwareBadStreamError, kAudioHardwarePropertyDefaultOutputDevice,
    kAudioObjectPropertyClass, kAudioObjectPropertyElementMain, kAudioObjectPropertyScopeGlobal,
    kAudioObjectPropertyScopeInput, kAudioObjectPropertyScopeOutput, kAudioObjectSystemObject,
    kAudioStreamPropertyLatency, AudioClassID, AudioDeviceID, AudioObjectAddPropertyListener,
    AudioObjectGetPropertyData, AudioObjectGetPropertyDataSize, AudioObjectID,
    AudioObjectPropertyAddress, AudioObjectPropertyScope, AudioObjectRemovePropertyListener,
    AudioObjectSetPropertyData,
};
use objc2_core_audio_types::{
    AudioBuffer, AudioBufferList, AudioStreamBasicDescription, AudioValueRange,
};
use objc2_core_foundation::{CFRetained, CFString};

pub use super::enumerate::{
    default_output_device, SupportedInputConfigs, SupportedOutputConfigs,
};
use super::{
    asbd_from_config, check_os_status, DefaultOutputMonitor, DisconnectManager, HostTimebase,
    Monitor, OSStatus, Stream,
};
use crate::{
    host::{
        coreaudio::macos::{loopback::LoopbackDevice, StreamInner},
        equilibrium::fill_equilibrium,
        frames_to_duration, ErrorCallbackArc,
    },
    traits::DeviceTrait,
    BufferSize, ChannelCount, Data, DeviceDescription, DeviceDescriptionBuilder, DeviceId, Error,
    ErrorKind, FrameCount, InputCallbackInfo, InputStreamTimestamp, InterfaceType,
    OutputCallbackInfo, OutputStreamTimestamp, ResultExt, SampleFormat, SampleRate, StreamConfig,
    SupportedBufferSize, SupportedStreamConfig, SupportedStreamConfigRange,
};

/// Try to find a matching physical stream format on the device and apply it.
///
/// Setting the physical format ensures the hardware runs at the requested bit depth and sample
/// rate without unnecessary conversions.
fn set_physical_format(
    device_id: AudioDeviceID,
    sample_rate: SampleRate,
    channels: ChannelCount,
    sample_format: SampleFormat,
) -> Result<AudioStreamBasicDescription, coreaudio::Error> {
    let core_format = match sample_format {
        SampleFormat::I8 => CoreAudioSampleFormat::I8,
        SampleFormat::I16 => CoreAudioSampleFormat::I16,
        SampleFormat::I24 => CoreAudioSampleFormat::I24,
        SampleFormat::I32 => CoreAudioSampleFormat::I32,
        SampleFormat::F32 => CoreAudioSampleFormat::F32,
        _ => return Err(coreaudio::Error::UnsupportedStreamFormat),
    };
    let stream_format = StreamFormat {
        sample_rate: sample_rate as f64,
        sample_format: core_format,
        flags: LinearPcmFlags::empty(),
        channels: channels as u32,
    };
    let asbd = find_matching_physical_format(device_id, stream_format)
        .ok_or(coreaudio::Error::UnsupportedStreamFormat)?;
    set_device_physical_stream_format(device_id, asbd).map(|_| asbd)
}

/// Set the device's nominal sample rate via `kAudioDevicePropertyNominalSampleRate`.
///
/// Unlike [`set_physical_format`], this only changes the device clock rate. The AudioUnit bridges
/// any remaining format difference to the virtual stream format seen by the callback.
fn set_sample_rate(
    audio_device_id: AudioObjectID,
    target_sample_rate: SampleRate,
    timeout: Option<Duration>,
) -> Result<(), Error> {
    // Get the current sample rate.
    let mut property_address = AudioObjectPropertyAddress {
        mSelector: kAudioDevicePropertyNominalSampleRate,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain,
    };
    let mut sample_rate: f64 = 0.0;
    let mut data_size = mem::size_of::<f64>() as u32;
    let status = unsafe {
        AudioObjectGetPropertyData(
            audio_device_id,
            NonNull::from(&property_address),
            0,
            null(),
            NonNull::from(&mut data_size),
            NonNull::from(&mut sample_rate).cast(),
        )
    };
    coreaudio::Error::from_os_status(status)?;

    // If the requested sample rate is different to the device sample rate, update the device.
    if (sample_rate - target_sample_rate as f64).abs() >= 1.0 {
        // Get available sample rate ranges.
        property_address.mSelector = kAudioDevicePropertyAvailableNominalSampleRates;
        let mut data_size = 0u32;
        let status = unsafe {
            AudioObjectGetPropertyDataSize(
                audio_device_id,
                NonNull::from(&property_address),
                0,
                null(),
                NonNull::from(&mut data_size),
            )
        };
        coreaudio::Error::from_os_status(status)?;
        let n_ranges = data_size as usize / mem::size_of::<AudioValueRange>();
        let mut ranges: Vec<AudioValueRange> = Vec::with_capacity(n_ranges);
        let status = unsafe {
            AudioObjectGetPropertyData(
                audio_device_id,
                NonNull::from(&property_address),
                0,
                null(),
                NonNull::from(&mut data_size),
                NonNull::new(ranges.as_mut_ptr()).unwrap().cast(),
            )
        };
        coreaudio::Error::from_os_status(status)?;
        unsafe {
            ranges.set_len(n_ranges);
        }

        // Now that we have the available ranges, pick the one matching the desired rate.
        let sample_rate = target_sample_rate;
        if !ranges
            .iter()
            .any(|r| sample_rate as f64 >= r.mMinimum && sample_rate as f64 <= r.mMaximum)
        {
            return Err(Error::with_message(
                ErrorKind::UnsupportedConfig,
                format!("Sample rate {sample_rate} Hz is not supported"),
            ));
        }

        // Register the listener before setting the property so we don't miss the notification.
        let (sender, receiver) = channel::<f64>();
        let mut listener = RateListener::new(audio_device_id, Some(sender));
        listener.register()?;

        // Set the nominal sample rate.
        property_address.mSelector = kAudioDevicePropertyNominalSampleRate;
        let rate = sample_rate as f64;
        let data_size = mem::size_of::<f64>() as u32;
        let status = unsafe {
            AudioObjectSetPropertyData(
                audio_device_id,
                NonNull::from(&property_address),
                0,
                null(),
                data_size,
                NonNull::from(&rate).cast(),
            )
        };
        coreaudio::Error::from_os_status(status)?;

        // Wait for the reported_rate to change.
        //
        // This should not take longer than a few ms. Use the caller's timeout if provided,
        // otherwise default to 1 second. We loop over potentially several events from the
        // channel to ensure that we catch the expected change in sample rate.
        let mut remaining = timeout.unwrap_or(Duration::from_secs(1));
        let start = Instant::now();
        loop {
            match receiver.recv_timeout(remaining) {
                Ok(reported_rate) => {
                    if (reported_rate - target_sample_rate as f64).abs() < 1.0 {
                        break;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    return Err(Error::with_message(
                        ErrorKind::DeviceNotAvailable,
                        "Sample rate update timed out",
                    ));
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(Error::with_message(
                        ErrorKind::StreamInvalidated,
                        "Sample rate listener disconnected unexpectedly",
                    ));
                }
            }
            remaining = remaining
                .checked_sub(start.elapsed())
                .unwrap_or(Duration::ZERO);
        }
        // listener dropped here; its Drop impl calls unregister() automatically.
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum AudioUnitMode {
    /// HAL Output AudioUnit with input enabled, pinned to a specific device.
    Input,
    /// HAL Output AudioUnit for output, pinned to a specific device.
    Output,
    /// DefaultOutput AudioUnit; follows the system default output device automatically.
    DefaultOutput,
}

fn audio_unit_from_device(
    device: &Device,
    mode: AudioUnitMode,
) -> Result<AudioUnit, coreaudio::Error> {
    match mode {
        AudioUnitMode::DefaultOutput => {
            AudioUnit::new_uninitialized(coreaudio::audio_unit::IOType::DefaultOutput)
        }
        AudioUnitMode::Input => {
            audio_unit_from_device_id_uninitialized(device.audio_device_id, true)
        }
        AudioUnitMode::Output => {
            // Do not use audio_unit_from_device_id_uninitialized here: that function compares the
            // device ID against the live system default and silently switches to DefaultOutput
            // mode if they match. We explicitly pin HalOutput unit here.
            let mut audio_unit =
                AudioUnit::new_uninitialized(coreaudio::audio_unit::IOType::HalOutput)?;
            // Device selection is a device-level property:
            // always use Scope::Global + Element::Output
            audio_unit.set_property(
                kAudioOutputUnitProperty_CurrentDevice,
                Scope::Global,
                Element::Output,
                Some(&device.audio_device_id),
            )?;
            Ok(audio_unit)
        }
    }
}

fn get_io_buffer_frame_size_range(device_id: AudioDeviceID) -> Result<SupportedBufferSize, Error> {
    let property_address = AudioObjectPropertyAddress {
        mSelector: kAudioDevicePropertyBufferFrameSizeRange,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain,
    };
    // SAFETY: AudioObjectGetPropertyData writes exactly one AudioValueRange into the output
    // pointer when querying kAudioDevicePropertyBufferFrameSizeRange. We verify the status
    // before reading the value.
    let mut range: AudioValueRange = unsafe { mem::zeroed() };
    let mut data_size = mem::size_of::<AudioValueRange>() as u32;
    let status = unsafe {
        AudioObjectGetPropertyData(
            device_id,
            NonNull::from(&property_address),
            0,
            null(),
            NonNull::from(&mut data_size),
            NonNull::from(&mut range).cast(),
        )
    };
    check_os_status(status)?;
    Ok(SupportedBufferSize::Range {
        min: range.mMinimum as u32,
        max: range.mMaximum as u32,
    })
}

impl DeviceTrait for Device {
    type SupportedInputConfigs = SupportedInputConfigs;
    type SupportedOutputConfigs = SupportedOutputConfigs;
    type Stream = Stream;

    fn description(&self) -> Result<DeviceDescription, Error> {
        Device::description(self)
    }

    fn id(&self) -> Result<DeviceId, Error> {
        Device::id(self)
    }

    fn supported_input_configs(&self) -> Result<Self::SupportedInputConfigs, Error> {
        Device::supported_input_configs(self)
    }

    fn supported_output_configs(&self) -> Result<Self::SupportedOutputConfigs, Error> {
        Device::supported_output_configs(self)
    }

    fn default_input_config(&self) -> Result<SupportedStreamConfig, Error> {
        Device::default_input_config(self)
    }

    fn default_output_config(&self) -> Result<SupportedStreamConfig, Error> {
        Device::default_output_config(self)
    }

    fn build_input_stream_raw<D, E>(
        &self,
        config: StreamConfig,
        sample_format: SampleFormat,
        data_callback: D,
        error_callback: E,
        timeout: Option<Duration>,
    ) -> Result<Self::Stream, Error>
    where
        D: FnMut(&Data, &InputCallbackInfo) + Send + 'static,
        E: FnMut(Error) + Send + 'static,
    {
        Device::build_input_stream_raw(
            self,
            config,
            sample_format,
            data_callback,
            error_callback,
            timeout,
        )
    }

    fn build_output_stream_raw<D, E>(
        &self,
        config: StreamConfig,
        sample_format: SampleFormat,
        data_callback: D,
        error_callback: E,
        timeout: Option<Duration>,
    ) -> Result<Self::Stream, Error>
    where
        D: FnMut(&mut Data, &OutputCallbackInfo) + Send + 'static,
        E: FnMut(Error) + Send + 'static,
    {
        Device::build_output_stream_raw(
            self,
            config,
            sample_format,
            data_callback,
            error_callback,
            timeout,
        )
    }
}

#[derive(Clone)]
pub struct Device {
    pub(crate) audio_device_id: AudioDeviceID,
    pub(crate) is_default_output: bool,
}

#[cfg(test)]
mod input_disconnect_regression {
    use super::*;
    use crate::host::emit_error;

    #[test]
    fn device_unavailable_reaches_the_input_error_callback() {
        let observed = Arc::new(AtomicUsize::new(0));
        let target = Arc::clone(&observed);
        let callback: ErrorCallbackArc = Arc::new(Mutex::new(move |error: Error| {
            if error.kind() == ErrorKind::DeviceNotAvailable {
                target.fetch_add(1, Ordering::Relaxed);
            }
        }));
        emit_error(
            &callback,
            Error::with_message(ErrorKind::DeviceNotAvailable, "Device disconnected"),
        );
        assert_eq!(observed.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn default_output_disconnect_forwards_device_not_available() {
        let observed = Arc::new(AtomicUsize::new(0));
        let target = Arc::clone(&observed);
        let callback: ErrorCallbackArc = Arc::new(Mutex::new(move |error: Error| {
            if error.kind() == ErrorKind::DeviceNotAvailable {
                target.fetch_add(1, Ordering::Relaxed);
            }
        }));
        super::super::forward_device_disconnect(&callback);
        assert_eq!(observed.load(Ordering::Relaxed), 1);
    }

    static ROUTE_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn output_route_listener_does_not_leak_semaphore_tokens() {
        let _guard = ROUTE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if super::ROUTE_CHANGE_SEMAPHORE.get().is_none() {
            let sem = super::super::WorkerSemaphore::new().expect("semaphore");
            let _ = super::ROUTE_CHANGE_SEMAPHORE.set(sem);
        }
        let listener = super::OutputRouteListener {
            token: 0,
            system_registered: false,
            watched_device: None,
            device_props: [false; 2],
            seen_wake: AtomicU64::new(super::ROUTE_WAKE_GENERATION.load(Ordering::SeqCst)),
        };
        let mut seen = listener.generation();
        // Simulate repeated HAL notifications and teardowns with no blocked waiter.
        for _ in 0..32 {
            super::ROUTE_CHANGE_GENERATION.fetch_add(1, Ordering::SeqCst);
            super::signal_route_waiters();
            super::OutputRouteListener::wake_waiters();
        }
        assert!(listener.wait_for_change(&mut seen, std::time::Duration::from_millis(1)));
        // Subsequent idle waits must block for the full timeout instead of spinning
        // on leaked Mach semaphore tokens.
        let started = std::time::Instant::now();
        let changed = listener.wait_for_change(&mut seen, std::time::Duration::from_millis(20));
        let elapsed = started.elapsed();
        assert!(
            changed || elapsed >= std::time::Duration::from_millis(12),
            "leaked semaphore token caused immediate zero-wait return after {elapsed:?}"
        );
    }

    #[test]
    fn wake_waiters_before_wait_for_change_returns_promptly_without_mutating_seen() {
        let _guard = ROUTE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if super::ROUTE_CHANGE_SEMAPHORE.get().is_none() {
            let sem = super::super::WorkerSemaphore::new().expect("semaphore");
            let _ = super::ROUTE_CHANGE_SEMAPHORE.set(sem);
        }
        let listener = super::OutputRouteListener {
            token: 0,
            system_registered: false,
            watched_device: None,
            device_props: [false; 2],
            seen_wake: AtomicU64::new(super::ROUTE_WAKE_GENERATION.load(Ordering::SeqCst)),
        };
        let initial_gen = super::ROUTE_CHANGE_GENERATION.load(Ordering::SeqCst);
        let mut seen = initial_gen;
        // Simulate teardown calling `wake_waiters()` before the waiter enters
        // `wait_for_change` (where draining tokens would previously swallow the wakeup).
        super::OutputRouteListener::wake_waiters();
        let started = std::time::Instant::now();
        let changed = listener.wait_for_change(&mut seen, std::time::Duration::from_secs(5));
        assert!(
            started.elapsed() < std::time::Duration::from_millis(200),
            "wait_for_change must not sleep after wake_waiters()"
        );
        assert!(!changed);
        assert_eq!(seen, initial_gen);
    }

    #[test]
    fn concurrent_waiters_both_wake_on_route_change() {
        let _guard = ROUTE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if super::ROUTE_CHANGE_SEMAPHORE.get().is_none() {
            let sem = super::super::WorkerSemaphore::new().expect("semaphore");
            let _ = super::ROUTE_CHANGE_SEMAPHORE.set(sem);
        }
        let initial_gen = super::ROUTE_CHANGE_GENERATION.load(Ordering::SeqCst);
        let initial_wake = super::ROUTE_WAKE_GENERATION.load(Ordering::SeqCst);
        let ready = Arc::new(std::sync::Barrier::new(3));
        let mut handles = Vec::new();
        for _ in 0..2 {
            let barrier = Arc::clone(&ready);
            handles.push(std::thread::spawn(move || {
                let listener = super::OutputRouteListener {
                    token: 0,
                    system_registered: false,
                    watched_device: None,
                    device_props: [false; 2],
                    seen_wake: AtomicU64::new(initial_wake),
                };
                let mut seen = initial_gen;
                barrier.wait();
                let started = std::time::Instant::now();
                let changed = listener.wait_for_change(&mut seen, std::time::Duration::from_secs(5));
                (changed, seen, started.elapsed())
            }));
        }
        ready.wait();
        std::thread::sleep(std::time::Duration::from_millis(10));
        super::ROUTE_CHANGE_GENERATION.fetch_add(1, Ordering::SeqCst);
        super::signal_route_waiters();
        for handle in handles {
            let (changed, seen, elapsed) = handle.join().expect("waiter thread");
            assert!(changed, "concurrent waiter missed route change");
            assert!(seen > initial_gen);
            assert!(
                elapsed < std::time::Duration::from_millis(500),
                "concurrent waiter stalled for {elapsed:?}"
            );
        }
    }
}

impl Device {
    /// Construct a new device given its ID.
    /// Useful for constructing hidden devices.
    pub fn new(audio_device_id: AudioDeviceID) -> Self {
        Self {
            audio_device_id,
            is_default_output: false,
        }
    }

    /// Checks if this device is an aggregate device.
    ///
    /// Aggregate devices combine multiple physical devices into a single logical device.
    fn is_aggregate_device(&self) -> bool {
        let property_address = AudioObjectPropertyAddress {
            mSelector: kAudioObjectPropertyClass,
            mScope: kAudioObjectPropertyScopeGlobal,
            mElement: kAudioObjectPropertyElementMain,
        };

        let mut class_id: AudioClassID = 0;
        let mut data_size = size_of::<AudioClassID>() as u32;

        // SAFETY: AudioObjectGetPropertyData is documented to write an AudioClassID
        // for kAudioObjectPropertyClass. We check the status before using the value.
        let status = unsafe {
            AudioObjectGetPropertyData(
                self.audio_device_id,
                NonNull::from(&property_address),
                0,
                null(),
                NonNull::from(&mut data_size),
                NonNull::from(&mut class_id).cast(),
            )
        };

        // If successful, check if it's an aggregate device
        status == 0 && class_id == kAudioAggregateDeviceClassID
    }

    fn description(&self) -> Result<crate::DeviceDescription, Error> {
        let name = get_device_name(self.audio_device_id).context("Failed to get device name")?;

        let input_configs = self
            .supported_input_configs()
            .map(|configs| configs.count() as ChannelCount)
            .ok();
        let output_configs = self
            .supported_output_configs()
            .map(|configs| configs.count() as ChannelCount)
            .ok();

        let direction =
            crate::device_description::direction_from_counts(input_configs, output_configs);

        let mut builder = DeviceDescriptionBuilder::new(name).direction(direction);

        // Check if this is an aggregate device
        if self.is_aggregate_device() {
            builder = builder.interface_type(InterfaceType::Aggregate);
        }

        Ok(builder.build())
    }

    fn id(&self) -> Result<DeviceId, Error> {
        let property_address = AudioObjectPropertyAddress {
            mSelector: kAudioDevicePropertyDeviceUID,
            mScope: kAudioObjectPropertyScopeGlobal,
            mElement: kAudioObjectPropertyElementMain,
        };

        // CFString is returned under the create rule, so take ownership of the +1 reference.
        let mut uid: *mut CFString = std::ptr::null_mut();
        let mut data_size = size_of::<*mut CFString>() as u32;

        // SAFETY: AudioObjectGetPropertyData is documented to write a CFString pointer
        // for kAudioDevicePropertyDeviceUID. We check the status code before use.
        let status = unsafe {
            AudioObjectGetPropertyData(
                self.audio_device_id,
                NonNull::from(&property_address),
                0,
                null(),
                NonNull::from(&mut data_size),
                NonNull::from(&mut uid).cast(),
            )
        };
        check_os_status(status)?;

        // SAFETY: Status was successful, meaning the API call succeeded.
        // We now check if the returned uid is non-null before use.
        if !uid.is_null() {
            let uid_string =
                unsafe { CFRetained::from_raw(NonNull::new(uid).unwrap()).to_string() };
            Ok(DeviceId::new(
                crate::platform::HostId::CoreAudio,
                uid_string,
            ))
        } else {
            Err(ErrorKind::DeviceNotAvailable.into())
        }
    }

    // Logic re-used between `supported_input_configs` and `supported_output_configs`.
    #[allow(clippy::cast_ptr_alignment)]
    fn supported_configs(
        &self,
        scope: AudioObjectPropertyScope,
    ) -> Result<SupportedOutputConfigs, Error> {
        let mut property_address = AudioObjectPropertyAddress {
            mSelector: kAudioDevicePropertyStreamConfiguration,
            mScope: scope,
            mElement: kAudioObjectPropertyElementMain,
        };

        unsafe {
            // Retrieve the devices audio buffer list.
            let mut data_size = 0u32;
            let status = AudioObjectGetPropertyDataSize(
                self.audio_device_id,
                NonNull::from(&property_address),
                0,
                null(),
                NonNull::from(&mut data_size),
            );
            check_os_status(status)?;
            if data_size == 0 {
                return Ok(vec![].into_iter());
            }

            let mut audio_buffer_list = vec![0u8; data_size as usize];
            let mut actual_size = data_size;
            let status = AudioObjectGetPropertyData(
                self.audio_device_id,
                NonNull::from(&property_address),
                0,
                null(),
                NonNull::from(&mut actual_size),
                NonNull::new(audio_buffer_list.as_mut_ptr()).unwrap().cast(),
            );
            check_os_status(status)?;

            let valid_len = (actual_size as usize).min(audio_buffer_list.len());
            let Some(n_channels) =
                parse_stream_configuration_channel_count(&audio_buffer_list[..valid_len])
            else {
                return Err(ErrorKind::DeviceNotAvailable.into());
            };
            if n_channels == 0 {
                return Ok(vec![].into_iter());
            }

            // TODO: macOS should support U8, I16, I32, F32 and F64. This should allow for using
            // I16 but just use F32 for now as it's the default anyway.
            let sample_format = SampleFormat::F32;

            // Get available sample rate ranges.
            // The property "kAudioDevicePropertyAvailableNominalSampleRates" returns a list of pairs of
            // minimum and maximum sample rates but most of the devices returns pairs of same values though the underlying mechanism is unclear.
            // This may cause issues when, for example, sorting the configs by the sample rates.
            // We follows the implementation of RtAudio, which returns single element of config
            // when all the pairs have the same values and returns multiple elements otherwise.
            // See https://github.com/thestk/rtaudio/blob/master/RtAudio.cpp#L1369C1-L1375C39

            property_address.mSelector = kAudioDevicePropertyAvailableNominalSampleRates;
            let mut data_size = 0u32;
            let status = AudioObjectGetPropertyDataSize(
                self.audio_device_id,
                NonNull::from(&property_address),
                0,
                null(),
                NonNull::from(&mut data_size),
            );
            check_os_status(status)?;

            let n_ranges = data_size as usize / mem::size_of::<AudioValueRange>();
            let mut ranges: Vec<AudioValueRange> = Vec::with_capacity(n_ranges);
            let status = AudioObjectGetPropertyData(
                self.audio_device_id,
                NonNull::from(&property_address),
                0,
                null(),
                NonNull::from(&mut data_size),
                NonNull::new(ranges.as_mut_ptr()).unwrap().cast(),
            );
            check_os_status(status)?;

            ranges.set_len(n_ranges);

            #[allow(non_upper_case_globals)]
            match scope {
                kAudioObjectPropertyScopeInput | kAudioObjectPropertyScopeOutput => {}
                _ => {
                    return Err(Error::with_message(
                        ErrorKind::UnsupportedOperation,
                        "Unexpected audio property scope",
                    ))
                }
            }
            let buffer_size = get_io_buffer_frame_size_range(self.audio_device_id)?;

            // Most hardware reports discrete rates (mMinimum == mMaximum); some aggregate or
            // virtual devices report continuous ranges.
            let fmts: Vec<_> = ranges
                .iter()
                .map(|range| SupportedStreamConfigRange {
                    channels: n_channels as ChannelCount,
                    min_sample_rate: range.mMinimum as u32,
                    max_sample_rate: range.mMaximum as u32,
                    buffer_size,
                    sample_format,
                })
                .collect();
            Ok(fmts.into_iter())
        }
    }

    fn supported_input_configs(&self) -> Result<SupportedOutputConfigs, Error> {
        self.supported_configs(kAudioObjectPropertyScopeInput)
    }

    fn supported_output_configs(&self) -> Result<SupportedOutputConfigs, Error> {
        self.supported_configs(kAudioObjectPropertyScopeOutput)
    }

    fn default_config(
        &self,
        scope: AudioObjectPropertyScope,
    ) -> Result<SupportedStreamConfig, Error> {
        let property_address = AudioObjectPropertyAddress {
            mSelector: kAudioDevicePropertyStreamFormat,
            mScope: scope,
            mElement: kAudioObjectPropertyElementMain,
        };

        unsafe {
            let mut asbd: AudioStreamBasicDescription = mem::zeroed();
            let mut data_size = mem::size_of::<AudioStreamBasicDescription>() as u32;
            let status = AudioObjectGetPropertyData(
                self.audio_device_id,
                NonNull::from(&property_address),
                0,
                null(),
                NonNull::from(&mut data_size),
                NonNull::from(&mut asbd).cast(),
            );
            check_os_status(status)?;

            let sample_format = {
                let audio_format = coreaudio::audio_unit::AudioFormat::from_format_and_flag(
                    asbd.mFormatID,
                    Some(asbd.mFormatFlags),
                );
                let flags = match audio_format {
                    Some(coreaudio::audio_unit::AudioFormat::LinearPCM(flags)) => flags,
                    _ => {
                        return Err(Error::with_message(
                            ErrorKind::UnsupportedConfig,
                            "Audio format is not linear PCM",
                        ))
                    }
                };
                let maybe_sample_format =
                    coreaudio::audio_unit::SampleFormat::from_flags_and_bits_per_sample(
                        flags,
                        asbd.mBitsPerChannel,
                    );
                match maybe_sample_format {
                    Some(coreaudio::audio_unit::SampleFormat::F32) => SampleFormat::F32,
                    Some(coreaudio::audio_unit::SampleFormat::I16) => SampleFormat::I16,
                    _ => {
                        return Err(Error::with_message(
                            ErrorKind::UnsupportedConfig,
                            "Sample format is not supported; supported formats are F32 and I16",
                        ))
                    }
                }
            };

            #[allow(non_upper_case_globals)]
            match scope {
                kAudioObjectPropertyScopeInput | kAudioObjectPropertyScopeOutput => {}
                _ => {
                    return Err(Error::with_message(
                        ErrorKind::UnsupportedOperation,
                        "Unexpected audio property scope",
                    ))
                }
            }
            let buffer_size = get_io_buffer_frame_size_range(self.audio_device_id)?;

            let config = SupportedStreamConfig {
                sample_rate: asbd.mSampleRate as _,
                channels: asbd.mChannelsPerFrame as _,
                buffer_size,
                sample_format,
            };
            Ok(config)
        }
    }

    fn default_input_config(&self) -> Result<SupportedStreamConfig, Error> {
        self.default_config(kAudioObjectPropertyScopeInput)
    }

    fn default_output_config(&self) -> Result<SupportedStreamConfig, Error> {
        self.default_config(kAudioObjectPropertyScopeOutput)
    }

    /// Check if this device supports input (recording).
    fn supports_input(&self) -> bool {
        // Check if the device has input channels by trying to get its input configuration
        self.supported_input_configs()
            .map(|mut configs| configs.next().is_some())
            .unwrap_or(false)
    }
}

impl Device {
    #[allow(clippy::cast_ptr_alignment)]
    #[allow(clippy::while_immutable_condition)]
    #[allow(clippy::float_cmp)]
    fn build_input_stream_raw<D, E>(
        &self,
        config: StreamConfig,
        sample_format: SampleFormat,
        mut data_callback: D,
        error_callback: E,
        timeout: Option<Duration>,
    ) -> Result<Stream, Error>
    where
        D: FnMut(&Data, &InputCallbackInfo) + Send + 'static,
        E: FnMut(Error) + Send + 'static,
    {
        crate::validate_stream_config(&config)?;
        let host_timebase = HostTimebase::prepare()?;

        // Input is not automatically rerouted, so its buffer depth is constant and its timestamp monotonic.

        // Set the physical stream format (bit depth + sample rate) on the hardware device.
        // This avoids unnecessary format conversions, which is especially important on aggregate
        // devices. Falls back to sample-rate-only if no matching physical format is available.
        if set_physical_format(
            self.audio_device_id,
            config.sample_rate,
            config.channels,
            sample_format,
        )
        .is_err()
        {
            set_sample_rate(self.audio_device_id, config.sample_rate, timeout)?;
        }

        let mut loopback_aggregate: Option<LoopbackDevice> = None;
        let mut audio_unit = if self.supports_input() {
            audio_unit_from_device(self, AudioUnitMode::Input)?
        } else {
            loopback_aggregate.replace(LoopbackDevice::from_device(self)?);
            audio_unit_from_device(
                &loopback_aggregate.as_ref().unwrap().aggregate_device,
                AudioUnitMode::Input,
            )?
        };

        // The scope and element for working with a device's input stream.
        let scope = Scope::Output;
        let element = Element::Input;

        // Configure stream format and buffer size for predictable callback behavior.
        let effective_device_id = loopback_aggregate
            .as_ref()
            .map(|l| l.aggregate_device.audio_device_id)
            .unwrap_or(self.audio_device_id);
        configure_stream_format_and_buffer(
            &mut audio_unit,
            config,
            sample_format,
            scope,
            element,
            effective_device_id,
        )?;

        let error_callback_disconnect: ErrorCallbackArc = Arc::new(Mutex::new(error_callback));

        // Register the callback that is being called by coreaudio whenever it needs data to be
        // fed to the audio buffer.
        let (bytes_per_channel, sample_rate, device_buffer_frames, extra_latency_frames) =
            setup_callback_vars(&audio_unit, config, sample_format, Scope::Input);

        type Args = render_callback::Args<data::Raw>;
        audio_unit.set_input_callback(move |args: Args| unsafe {
            // SAFETY: We configure the stream format as interleaved (via asbd_from_config which
            // does not set kAudioFormatFlagIsNonInterleaved). Interleaved format always has
            // exactly one buffer containing all channels, so mBuffers[0] is always valid.
            let AudioBuffer {
                mNumberChannels: channels,
                mDataByteSize: data_byte_size,
                mData: data,
            } = (*args.data.data).mBuffers[0];

            let data = data as *mut ();
            let len = data_byte_size as usize / bytes_per_channel;
            let data = Data::from_parts(data, len, sample_format);

            let buffer_frames = len / channels as usize;
            let latency_frames =
                device_buffer_frames.unwrap_or(buffer_frames) + extra_latency_frames;
            let delay = frames_to_duration(latency_frames as FrameCount, sample_rate);
            let (callback, capture) = host_timebase
                .timestamps(args.time_stamp.mHostTime, -(delay.as_nanos() as i128))
                .ok_or(())?;
            let timestamp = InputStreamTimestamp { callback, capture };

            let info = InputCallbackInfo { timestamp };
            data_callback(&data, &info);
            Ok(())
        })?;

        // All properties and callbacks are now configured on the uninitialized unit.
        // Initialize here so CoreAudio allocates its internal buffers for the actual format.
        audio_unit.initialize()?;

        let inner_arc = Arc::new(Mutex::new(StreamInner {
            playing: false,
            timing_watch: None,
            audio_unit,
            device_id: self.audio_device_id,
            _loopback_device: loopback_aggregate,
        }));
        let weak_inner = Arc::downgrade(&inner_arc);
        let monitor: Box<dyn Monitor> = Box::new(DisconnectManager::new(
            self.audio_device_id,
            weak_inner,
            error_callback_disconnect,
        )?);
        let stream = Stream::new(inner_arc, monitor);
        stream.signal_ready();
        Ok(stream)
    }

    /// Construct a fixed-buffer stream with a verified client-frame ceiling.
    /// The hardware rate is observed separately from the client rate.
    pub fn build_bounded_output_stream<T, D, E>(
        &self,
        config: StreamConfig,
        device_rate: SampleRate,
        client_limit: u16,
        mut data_callback: D,
        error_callback: E,
    ) -> Result<Stream, Error>
    where
        T: crate::SizedSample,
        D: FnMut(&mut [T], &OutputCallbackInfo) + Send + 'static,
        E: FnMut(Error) + Send + 'static,
    {
        self.build_output_stream_with_limit(
            config,
            T::FORMAT,
            move |data, info| {
                if let Some(samples) = data.as_slice_mut::<T>() {
                    data_callback(samples, info);
                }
            },
            error_callback,
            Some((device_rate, client_limit)),
            false,
        )
    }

    fn build_output_stream_raw<D, E>(
        &self,
        config: StreamConfig,
        sample_format: SampleFormat,
        data_callback: D,
        error_callback: E,
        _timeout: Option<Duration>,
    ) -> Result<Stream, Error>
    where
        D: FnMut(&mut Data, &OutputCallbackInfo) + Send + 'static,
        E: FnMut(Error) + Send + 'static,
    {
        self.build_output_stream_with_limit(
            config,
            sample_format,
            data_callback,
            error_callback,
            None,
            false,
        )
    }

    fn build_output_stream_with_limit<D, E>(
        &self,
        config: StreamConfig,
        sample_format: SampleFormat,
        data_callback: D,
        error_callback: E,
        bounds: Option<(SampleRate, u16)>,
        pin_for_observation: bool,
    ) -> Result<Stream, Error>
    where
        D: FnMut(&mut Data, &OutputCallbackInfo) + Send + 'static,
        E: FnMut(Error) + Send + 'static,
    {
        crate::validate_stream_config(&config)?;
        let host_timebase = HostTimebase::prepare()?;

        // Keep `playback` monotonic: a default output device reroute can lower the device buffer depth,
        // pulling `playback` backward.
        let mut data_callback = crate::host::monotonic_output_callback(data_callback);

        let mut rollback = if bounds.is_some() {
            let BufferSize::Fixed(requested) = config.buffer_size else {
                return Err(bounded_output_error("a fixed hardware buffer is required"));
            };
            Some(OutputBufferRollback {
                device: self.audio_device_id,
                original: device_buffer_frames(self.audio_device_id)?,
                requested,
            })
        } else {
            None
        };

        // AUHAL converts the client stream format to the device's current nominal rate without
        // mutating the user's hardware sample rate. Pin bounded/observed streams to this device.
        let mode = if bounds.is_some() || pin_for_observation || !self.is_default_output {
            AudioUnitMode::Output
        } else {
            AudioUnitMode::DefaultOutput
        };
        let mut audio_unit = audio_unit_from_device(self, mode)?;

        // The scope and element for working with a device's output stream.
        let scope = Scope::Input;
        let element = Element::Output;

        // Configure device buffer (see comprehensive documentation in input stream above)
        configure_stream_format_and_buffer(
            &mut audio_unit,
            config,
            sample_format,
            scope,
            element,
            self.audio_device_id,
        )?;
        if let Some(((device_rate, _), buffer)) = bounds.zip(rollback.as_ref()) {
            let hardware_frames = buffer.requested;
            if self
                .default_output_config()
                .map_err(|error| bounded_output_error(&error.to_string()))?
                .sample_rate()
                != device_rate
                || device_buffer_frames(self.audio_device_id)? != hardware_frames
            {
                return Err(bounded_output_error(
                    "device rate or hardware buffer changed during output setup",
                ));
            }
            audio_unit.set_property(
                kAudioUnitProperty_MaximumFramesPerSlice,
                Scope::Global,
                Element::Output,
                Some(&hardware_frames),
            )?;
        }

        let error_callback: ErrorCallbackArc = Arc::new(Mutex::new(error_callback));

        // Register the callback that is being called by coreaudio whenever it needs data to be
        // fed to the audio buffer.
        let (bytes_per_channel, sample_rate, device_buffer_frames, extra_latency_frames) =
            setup_callback_vars(&audio_unit, config, sample_format, Scope::Output);

        // A DefaultOutput unit auto-reroutes to a new device without rebuilding the stream,
        // which changes both the hardware buffer depth and nominal sample rate. Pack both into
        // one atomic so the RT callback converts hardware frames using the hardware sample rate
        // rather than the client stream rate (even on unbounded/default streams).
        let hardware_rate = bounds
            .map(|(device_rate, _)| device_rate)
            .or_else(|| {
                self.default_output_config()
                    .ok()
                    .map(|cfg| cfg.sample_rate())
            })
            .unwrap_or(0);
        let latency = Arc::new(AtomicU64::new(pack_output_latency(
            device_buffer_frames.map_or(0, |frames| frames + extra_latency_frames),
            hardware_rate,
        )));
        let callback_latency = latency.clone();

        type Args = render_callback::Args<data::Raw>;
        audio_unit.set_render_callback(move |args: Args| unsafe {
            // SAFETY: We configure the stream format as interleaved (via asbd_from_config which
            // does not set kAudioFormatFlagIsNonInterleaved). Interleaved format always has
            // exactly one buffer containing all channels, so mBuffers[0] is always valid.
            let AudioBuffer {
                mNumberChannels: channels,
                mDataByteSize: data_byte_size,
                mData: data,
            } = (*args.data.data).mBuffers[0];

            let data = data as *mut ();
            let len = data_byte_size as usize / bytes_per_channel;

            let bytes = std::slice::from_raw_parts_mut(data as *mut u8, data_byte_size as usize);
            fill_equilibrium(bytes, sample_format);

            let mut data = Data::from_parts(data, len, sample_format);

            let (latency_frames, latency_rate) = resolve_output_latency(
                callback_latency.load(Ordering::Relaxed),
                len / channels as usize + extra_latency_frames,
                sample_rate,
            );
            let delay = frames_to_duration(latency_frames, latency_rate);
            let (callback, playback) = host_timebase
                .timestamps(args.time_stamp.mHostTime, delay.as_nanos() as i128)
                .ok_or(())?;
            let timestamp = OutputStreamTimestamp { callback, playback };

            let info = OutputCallbackInfo { timestamp };
            data_callback(&mut data, &info);
            Ok(())
        })?;

        // All properties and callbacks are now configured on the uninitialized unit.
        // Initialize here so CoreAudio allocates its internal buffers for the actual format.
        audio_unit.initialize()?;

        if let Some((_, client_limit)) = bounds {
            let maximum: u32 = audio_unit.get_property(
                kAudioUnitProperty_MaximumFramesPerSlice,
                Scope::Global,
                Element::Output,
            )?;
            if maximum == 0 || maximum > u32::from(client_limit) {
                return Err(bounded_output_error(
                    "coreaudio client callback limit exceeds the plugin bridge quantum; reduce the hardware buffer",
                ));
            }
        }

        let inner_arc = Arc::new(Mutex::new(StreamInner {
            playing: false,
            timing_watch: None,
            audio_unit,
            device_id: self.audio_device_id,
            _loopback_device: None,
        }));
        let weak_inner = Arc::downgrade(&inner_arc);
        let monitor: Box<dyn Monitor> = if matches!(mode, AudioUnitMode::DefaultOutput) {
            // Refresh the buffer depth and hardware rate whenever the default device reroutes.
            Box::new(DefaultOutputMonitor::new(
                weak_inner,
                error_callback,
                Some((latency, Scope::Output)),
            )?)
        } else {
            Box::new(DisconnectManager::new(
                self.audio_device_id,
                weak_inner,
                error_callback,
            )?)
        };
        let stream = Stream::new(inner_arc, monitor);
        stream.signal_ready();
        if let Some(rollback) = &mut rollback {
            rollback.original = rollback.requested;
        }
        Ok(stream)
    }
}

fn bounded_output_error(description: &str) -> Error {
    Error::with_message(ErrorKind::BackendError, description.to_owned())
}

const DEVICE_BUFFER_ADDRESS: AudioObjectPropertyAddress = AudioObjectPropertyAddress {
    mSelector: kAudioDevicePropertyBufferFrameSize,
    mScope: kAudioObjectPropertyScopeGlobal,
    mElement: kAudioObjectPropertyElementMain,
};

/// Roll back only a failed construction whose hardware setting still matches
/// our request. An accepted stream uses the existing fixed-buffer lifecycle.
struct OutputBufferRollback {
    device: AudioDeviceID,
    original: u32,
    requested: u32,
}

impl Drop for OutputBufferRollback {
    fn drop(&mut self) {
        if self.original != self.requested
            && device_buffer_frames(self.device).is_ok_and(|size| size == self.requested)
        {
            // SAFETY: The supplied value is one initialized u32, read
            // synchronously by the device buffer frame-size property.
            unsafe {
                AudioObjectSetPropertyData(
                    self.device,
                    NonNull::from(&DEVICE_BUFFER_ADDRESS),
                    0,
                    null(),
                    size_of::<u32>() as u32,
                    NonNull::from(&self.original).cast(),
                );
            }
        }
    }
}

/// One copied observation of the actual output unit and its pinned device.
/// Device components are in hardware frames; the unit reports seconds. This
/// grants no ongoing route validity: rate, buffer, stream, safety or latency
/// changes invalidate it. Callers must observe those changes before using it
/// for a persistent presentation plan. It is not measured physical latency.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OutputTiming {
    pub device_id: AudioDeviceID,
    pub device_sample_rate: f64,
    pub client_sample_rate: f64,
    pub buffer_frames: u32,
    pub safety_frames: u32,
    pub device_frames: u32,
    /// All output streams must report this same value; differing streams refuse.
    pub stream_frames: u32,
    pub audio_unit_seconds: f64,
}

impl OutputTiming {
    /// Declared buffer/safety/device/stream path rounded up once to client
    /// frames using exact integral-rate arithmetic. Fractional nominal rates
    /// refuse. EXCLUDES the AudioUnit property: its device overlap is not
    /// established by this query. Do not add it or infer full presentation
    /// timing without a supported composition and route-validity contract.
    pub fn hardware_path_client_frames(&self) -> Result<u32, Error> {
        if self.device_id == 0
            || !self.device_sample_rate.is_finite()
            || self.device_sample_rate < 1.0
            || self.device_sample_rate > f64::from(u32::MAX)
            || self.device_sample_rate.fract() != 0.0
            || !self.client_sample_rate.is_finite()
            || self.client_sample_rate < 1.0
            || self.client_sample_rate > f64::from(u32::MAX)
            || self.client_sample_rate.fract() != 0.0
            || !self.audio_unit_seconds.is_finite()
            || self.audio_unit_seconds < 0.0
            || self.audio_unit_seconds * self.client_sample_rate > f64::from(u32::MAX)
            || self.buffer_frames == 0
        {
            return Err(bounded_output_error("invalid coreaudio output timing"));
        }
        let hardware = self
            .buffer_frames
            .checked_add(self.safety_frames)
            .and_then(|n| n.checked_add(self.device_frames))
            .and_then(|n| n.checked_add(self.stream_frames))
            .ok_or_else(|| bounded_output_error("coreaudio output timing overflow"))?;
        // CPAL rates are integral. Exact integer arithmetic avoids adding a
        // spurious frame when a floating-point quotient lands above an integer.
        let numerator = u64::from(hardware)
            .checked_mul(u64::from(self.client_sample_rate as u32))
            .ok_or_else(|| bounded_output_error("coreaudio output timing overflow"))?;
        u32::try_from(numerator.div_ceil(u64::from(self.device_sample_rate as u32)))
            .map_err(|_| bounded_output_error("coreaudio output timing overflow"))
    }
}

impl Stream {
    /// Read declared output timing on CONTROL only. This locks and calls native
    /// property APIs; never call from a data/error callback. Two equal bounded
    /// snapshots detect observed setup changes, not atomicity or future changes.
    /// Enumeration is capped at 16 output streams; no OS call deadline is claimed.
    /// Missing, malformed or nonuniform properties return errors, never zero.
    pub fn output_timing_on_control(&self) -> Result<OutputTiming, Error> {
        let inner = self
            .inner
            .lock()
            .map_err(|_| bounded_output_error("coreaudio output control is poisoned"))?;
        stable_output_timing(&inner.audio_unit, inner.device_id)
    }
}

/// Identity of a watched observation. Only the original Stream can revalidate
/// it. The receipt holds no Stream, listener or audio-thread custody.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputTimingReceipt(usize);

// The OS treats user data as an opaque cookie. A callback never dereferences
// it, even after failed removal or late delivery. A slot is reused only after
// successful unregister, with a fresh serial. Quarantine on removal failure
// bounds the number of surviving native registrations for this process.
const WATCH_SLOTS: usize = 16;
const WATCH_STRIDE: usize = WATCH_SLOTS * 2;
const WATCH_DIRTY: usize = 1;
static WATCH_SERIAL: AtomicUsize = AtomicUsize::new(1);
static WATCH_STATE: [AtomicUsize; WATCH_SLOTS] = [const { AtomicUsize::new(0) }; WATCH_SLOTS];

impl OutputTimingReceipt {
    fn reserve() -> Result<Self, Error> {
        let serial = WATCH_SERIAL
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                (n < usize::MAX / WATCH_STRIDE).then_some(n + 1)
            })
            .map_err(|_| bounded_output_error("coreaudio timing receipt identity exhausted"))?;
        for (index, slot) in WATCH_STATE.iter().enumerate() {
            let receipt = Self(serial * WATCH_STRIDE + index * 2);
            if slot
                .compare_exchange(0, receipt.0, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                return Ok(receipt);
            }
        }
        Err(bounded_output_error(
            "coreaudio timing watch capacity exhausted",
        ))
    }

    fn slot(self) -> &'static AtomicUsize {
        &WATCH_STATE[(self.0 / 2) % WATCH_SLOTS]
    }

    fn current(self) -> bool {
        self.slot().load(Ordering::Acquire) == self.0
    }

    fn invalidate(self) {
        invalidate_watch_slot(self.slot(), self.0);
    }

    fn release(self) {
        let _ = self.slot().compare_exchange(
            self.0 | WATCH_DIRTY,
            0,
            Ordering::AcqRel,
            Ordering::Relaxed,
        );
    }

    fn user_data(self) -> *mut c_void {
        self.0 as *mut c_void
    }
}

fn invalidate_watch_slot(slot: &AtomicUsize, identity: usize) {
    let _ = slot.compare_exchange(
        identity,
        identity | WATCH_DIRTY,
        Ordering::AcqRel,
        Ordering::Relaxed,
    );
}

unsafe extern "C-unwind" fn invalidate_hal_timing(
    _: AudioObjectID,
    _: u32,
    _: NonNull<AudioObjectPropertyAddress>,
    data: *mut c_void,
) -> i32 {
    if !data.is_null() {
        OutputTimingReceipt(data as usize).invalidate();
    }
    0
}

unsafe extern "C-unwind" fn invalidate_unit_timing(
    data: NonNull<c_void>,
    _: objc2_audio_toolbox::AudioUnit,
    _: u32,
    _: u32,
    _: u32,
) {
    OutputTimingReceipt(data.as_ptr() as usize).invalidate();
}

const UNIT_TIMING_PROPERTIES: [u32; 4] = [
    kAudioOutputUnitProperty_CurrentDevice,
    kAudioOutputUnitProperty_EnableIO,
    kAudioUnitProperty_StreamFormat,
    kAudioUnitProperty_Latency,
];

fn timing_address(selector: u32, scope: AudioObjectPropertyScope) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: scope,
        mElement: kAudioObjectPropertyElementMain,
    }
}

fn hal_listener_retired(status: OSStatus) -> bool {
    status == 0
        || status == kAudioHardwareBadObjectError
        || status == kAudioHardwareBadDeviceError
        || status == kAudioHardwareBadStreamError
}

pub(super) struct OutputTimingWatch {
    receipt: OutputTimingReceipt,
    snapshot: OutputTimingSnapshot,
    hal: Vec<(AudioObjectID, AudioObjectPropertyAddress)>,
    unit_count: usize,
}

impl OutputTimingWatch {
    fn install(unit: &AudioUnit, device: AudioDeviceID) -> Result<Self, Error> {
        let snapshot = output_timing_snapshot(unit, device)?;
        let mut hal = Vec::new();
        // Seven fixed addresses and at most sixteen stream latency properties.
        hal.try_reserve_exact(7 + snapshot.2)
            .map_err(|_| bounded_output_error("coreaudio timing watch storage unavailable"))?;
        let mut watch = Self {
            receipt: OutputTimingReceipt::reserve()?,
            snapshot,
            hal,
            unit_count: 0,
        };
        if let Err(error) = watch
            .register(unit, device)
            .and_then(|()| watch.validate(unit, device))
        {
            watch.retire(unit);
            return Err(error);
        }
        Ok(watch)
    }

    fn register(&mut self, unit: &AudioUnit, device: AudioDeviceID) -> Result<(), Error> {
        let global = kAudioObjectPropertyScopeGlobal;
        let output = kAudioObjectPropertyScopeOutput;
        for (object, address) in [
            (
                kAudioObjectSystemObject as AudioObjectID,
                timing_address(kAudioHardwarePropertyDefaultOutputDevice, global),
            ),
            (
                device,
                timing_address(kAudioDevicePropertyDeviceIsAlive, global),
            ),
            (
                device,
                timing_address(kAudioDevicePropertyNominalSampleRate, global),
            ),
            (device, DEVICE_BUFFER_ADDRESS),
            (
                device,
                timing_address(kAudioDevicePropertySafetyOffset, output),
            ),
            (device, timing_address(kAudioDevicePropertyLatency, output)),
            (device, timing_address(kAudioDevicePropertyStreams, output)),
        ] {
            self.register_hal(object, address)?;
        }
        for index in 0..self.snapshot.2 {
            let stream = self.snapshot.1[index];
            self.register_hal(stream, timing_address(kAudioStreamPropertyLatency, global))?;
        }
        for selector in UNIT_TIMING_PROPERTIES {
            // SAFETY: This is the live Stream's unit and a scalar property
            // selector. The callback receives an opaque integer, never a borrow.
            let status = unsafe {
                AudioUnitAddPropertyListener(
                    *unit.as_ref(),
                    selector,
                    Some(invalidate_unit_timing),
                    self.receipt.user_data(),
                )
            };
            coreaudio::Error::from_os_status(status)?;
            self.unit_count += 1;
        }
        Ok(())
    }

    fn register_hal(
        &mut self,
        object: AudioObjectID,
        address: AudioObjectPropertyAddress,
    ) -> Result<(), Error> {
        // SAFETY: Core Audio reads this address synchronously. Callback data is
        // an opaque cookie with no backing object lifetime.
        let status = unsafe {
            AudioObjectAddPropertyListener(
                object,
                NonNull::from(&address),
                Some(invalidate_hal_timing),
                self.receipt.user_data(),
            )
        };
        coreaudio::Error::from_os_status(status)?;
        self.hal.push((object, address));
        Ok(())
    }

    fn validate(&self, unit: &AudioUnit, device: AudioDeviceID) -> Result<(), Error> {
        let result = (|| {
            if !self.receipt.current() {
                return Err(bounded_output_error("coreaudio output timing is stale"));
            }
            let now = output_timing_snapshot(unit, device)?;
            validate_stable_output_timing(self.snapshot, now)?;
            if !self.receipt.current() {
                return Err(bounded_output_error(
                    "coreaudio output timing changed during query",
                ));
            }
            Ok(())
        })();
        if result.is_err() {
            self.receipt.invalidate();
        }
        result
    }

    pub(super) fn retire(self, unit: &AudioUnit) {
        self.receipt.invalidate();
        let mut removed = true;
        for &selector in &UNIT_TIMING_PROPERTIES[..self.unit_count] {
            // SAFETY: This is the original unit and matching registered tuple,
            // with the same opaque cookie. Even a late callback is harmless.
            let status = unsafe {
                AudioUnitRemovePropertyListenerWithUserData(
                    *unit.as_ref(),
                    selector,
                    Some(invalidate_unit_timing),
                    self.receipt.user_data(),
                )
            };
            removed &= status == 0;
        }
        for (object, address) in self.hal {
            // SAFETY: The address and opaque cookie match the registration.
            let status = unsafe {
                AudioObjectRemovePropertyListener(
                    object,
                    NonNull::from(&address),
                    Some(invalidate_hal_timing),
                    self.receipt.user_data(),
                )
            };
            removed &= hal_listener_retired(status);
        }
        if removed {
            self.receipt.release();
        }
    }
}

static ROUTE_CHANGE_GENERATION: AtomicU64 = AtomicU64::new(0);
static ROUTE_WAKE_GENERATION: AtomicU64 = AtomicU64::new(0);
static ROUTE_CHANGE_SEMAPHORE: OnceLock<super::WorkerSemaphore> = OnceLock::new();
static ROUTE_SEMAPHORE_PENDING: AtomicBool = AtomicBool::new(false);
static ROUTE_ACTIVE_WAITERS: AtomicUsize = AtomicUsize::new(0);
static ROUTE_LISTENER_TOKEN: AtomicUsize = AtomicUsize::new(1);

struct RouteWaiterGuard<'a>(&'a super::WorkerSemaphore);

impl<'a> RouteWaiterGuard<'a> {
    fn enter(sem: &'a super::WorkerSemaphore) -> Self {
        // Only drain stale idle tokens when no sibling waiter is active so
        // concurrent callers cannot steal each other's coalesced wakeup token.
        if ROUTE_ACTIVE_WAITERS.fetch_add(1, Ordering::SeqCst) == 0 {
            drain_route_semaphore_tokens(sem);
        }
        Self(sem)
    }
}

impl Drop for RouteWaiterGuard<'_> {
    fn drop(&mut self) {
        if ROUTE_ACTIVE_WAITERS.fetch_sub(1, Ordering::SeqCst) == 1 {
            drain_route_semaphore_tokens(self.0);
        } else {
            self.0.signal_all();
        }
    }
}

fn signal_route_waiters() {
    if let Some(sem) = ROUTE_CHANGE_SEMAPHORE.get() {
        // Wake every currently blocked waiter without adding surplus tokens.
        sem.signal_all();
        // Deposit at most one coalesced token so a waiter racing between its
        // generation check and `wait_timeout` cannot miss the wakeup.
        if !ROUTE_SEMAPHORE_PENDING.swap(true, Ordering::SeqCst) {
            sem.signal();
        }
    }
}

fn drain_route_semaphore_tokens(sem: &super::WorkerSemaphore) {
    if ROUTE_SEMAPHORE_PENDING.swap(false, Ordering::SeqCst) {
        // Drain any coalesced token (bounded to avoid spinning under continuous
        // external HAL notifications).
        for _ in 0..8 {
            if !sem.wait_timeout(Duration::ZERO) {
                break;
            }
        }
    }
}

unsafe extern "C-unwind" fn notify_route_hal_change(
    _: AudioObjectID,
    _: u32,
    _: NonNull<AudioObjectPropertyAddress>,
    _: *mut c_void,
) -> i32 {
    ROUTE_CHANGE_GENERATION.fetch_add(1, Ordering::SeqCst);
    signal_route_waiters();
    0
}

const ROUTE_DEVICE_PROPERTIES: [u32; 2] = [
    kAudioDevicePropertyNominalSampleRate,
    kAudioDevicePropertyDeviceIsAlive,
];

/// Control-side CoreAudio HAL property listener for default output device and
/// active nominal sample rate changes.
///
/// The HAL callback touches only `'static` atomic and Mach semaphore state,
/// never dereferencing listener memory, so late notifications after removal or
/// hot-unplug are always memory-safe and never quarantine slots.
pub struct OutputRouteListener {
    token: usize,
    system_registered: bool,
    watched_device: Option<AudioDeviceID>,
    device_props: [bool; 2],
    seen_wake: AtomicU64,
}

impl OutputRouteListener {
    /// Register HAL listeners for default output changes and the current
    /// default device's nominal sample rate and liveness.
    pub fn new() -> Result<Self, Error> {
        if ROUTE_CHANGE_SEMAPHORE.get().is_none() {
            let sem = super::WorkerSemaphore::new()?;
            let _ = ROUTE_CHANGE_SEMAPHORE.set(sem);
        }
        let token = loop {
            let candidate = ROUTE_LISTENER_TOKEN.fetch_add(1, Ordering::Relaxed);
            if candidate != 0 {
                break candidate;
            }
        };
        let address = timing_address(
            kAudioHardwarePropertyDefaultOutputDevice,
            kAudioObjectPropertyScopeGlobal,
        );
        // SAFETY: `address` lives for the synchronous registration call; the
        // callback ignores `user_data` and only updates `'static` state.
        let status = unsafe {
            AudioObjectAddPropertyListener(
                kAudioObjectSystemObject as AudioObjectID,
                NonNull::from(&address),
                Some(notify_route_hal_change),
                token as *mut c_void,
            )
        };
        check_os_status(status)?;
        let mut listener = Self {
            token,
            system_registered: true,
            watched_device: None,
            device_props: [false; 2],
            seen_wake: AtomicU64::new(ROUTE_WAKE_GENERATION.load(Ordering::SeqCst)),
        };
        listener.sync_default_device();
        Ok(listener)
    }

    /// Rebind device-level listeners (`NominalSampleRate` and `DeviceIsAlive`)
    /// whenever the system default output device changes.
    pub fn sync_default_device(&mut self) {
        let current = default_output_device().map(|d| d.audio_device_id);
        if current == self.watched_device {
            return;
        }
        self.clear_device_listeners();
        if let Some(device_id) = current {
            for (index, &selector) in ROUTE_DEVICE_PROPERTIES.iter().enumerate() {
                let address = timing_address(selector, kAudioObjectPropertyScopeGlobal);
                // SAFETY: `address` is valid for this synchronous registration;
                // callback touches only `'static` globals.
                let status = unsafe {
                    AudioObjectAddPropertyListener(
                        device_id,
                        NonNull::from(&address),
                        Some(notify_route_hal_change),
                        self.token as *mut c_void,
                    )
                };
                self.device_props[index] = status == 0;
            }
            self.watched_device = Some(device_id);
        }
    }

    /// Current HAL route-change generation counter.
    pub fn generation(&self) -> u64 {
        ROUTE_CHANGE_GENERATION.load(Ordering::Acquire)
    }

    /// Wait until the HAL route-change generation advances past `seen`,
    /// `wake_waiters()` is called, or `timeout` elapses. Returns `true` when
    /// `seen` advanced.
    pub fn wait_for_change(&self, seen: &mut u64, timeout: Duration) -> bool {
        let wake_before = ROUTE_WAKE_GENERATION.load(Ordering::SeqCst);
        let current = ROUTE_CHANGE_GENERATION.load(Ordering::SeqCst);
        if current != *seen {
            *seen = current;
            self.seen_wake.store(wake_before, Ordering::SeqCst);
            return true;
        }
        if self.seen_wake.swap(wake_before, Ordering::SeqCst) != wake_before {
            return false;
        }
        if let Some(sem) = ROUTE_CHANGE_SEMAPHORE.get() {
            let _waiter = RouteWaiterGuard::enter(sem);
            let recheck = ROUTE_CHANGE_GENERATION.load(Ordering::SeqCst);
            if recheck != *seen {
                *seen = recheck;
                self.seen_wake
                    .store(ROUTE_WAKE_GENERATION.load(Ordering::SeqCst), Ordering::SeqCst);
                return true;
            }
            let wake_recheck = ROUTE_WAKE_GENERATION.load(Ordering::SeqCst);
            if wake_recheck != wake_before {
                self.seen_wake.store(wake_recheck, Ordering::SeqCst);
                return false;
            }
            let _ = sem.wait_timeout(timeout);
            self.seen_wake
                .store(ROUTE_WAKE_GENERATION.load(Ordering::SeqCst), Ordering::SeqCst);
        }
        let after = ROUTE_CHANGE_GENERATION.load(Ordering::SeqCst);
        if after != *seen {
            *seen = after;
            return true;
        }
        false
    }

    /// Wake any control threads blocked in [`Self::wait_for_change`] (for
    /// example during watch teardown).
    pub fn wake_waiters() {
        ROUTE_WAKE_GENERATION.fetch_add(1, Ordering::SeqCst);
        signal_route_waiters();
    }

    fn clear_device_listeners(&mut self) {
        if let Some(device_id) = self.watched_device.take() {
            for (index, &selector) in ROUTE_DEVICE_PROPERTIES.iter().enumerate() {
                if self.device_props[index] {
                    let address = timing_address(selector, kAudioObjectPropertyScopeGlobal);
                    // SAFETY: Matches the exact `(device_id, address, proc, token)`
                    // tuple registered in `sync_default_device`.
                    let status = unsafe {
                        AudioObjectRemovePropertyListener(
                            device_id,
                            NonNull::from(&address),
                            Some(notify_route_hal_change),
                            self.token as *mut c_void,
                        )
                    };
                    let _ = hal_listener_retired(status);
                    self.device_props[index] = false;
                }
            }
        }
    }
}

impl Drop for OutputRouteListener {
    fn drop(&mut self) {
        self.clear_device_listeners();
        if self.system_registered {
            let address = timing_address(
                kAudioHardwarePropertyDefaultOutputDevice,
                kAudioObjectPropertyScopeGlobal,
            );
            // SAFETY: Matches the exact registration tuple created in `new`.
            let status = unsafe {
                AudioObjectRemovePropertyListener(
                    kAudioObjectSystemObject as AudioObjectID,
                    NonNull::from(&address),
                    Some(notify_route_hal_change),
                    self.token as *mut c_void,
                )
            };
            let _ = hal_listener_retired(status);
            self.system_registered = false;
        }
    }
}

impl Stream {
    /// Start a fresh observation on control and retire any previous watch.
    /// A delivered notification permanently revokes a receipt. Registration
    /// or query failure leaves no current receipt. One watch per stream and
    /// sixteen process slots bound retained native notification registrations.
    pub fn watch_output_timing_on_control(&self) -> Result<OutputTimingReceipt, Error> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| bounded_output_error("coreaudio output control is poisoned"))?;
        inner.clear_timing_watch();
        let watch = OutputTimingWatch::install(&inner.audio_unit, inner.device_id)?;
        let receipt = watch.receipt;
        inner.timing_watch = Some(watch);
        Ok(receipt)
    }

    /// Revalidate the original property values and notification state on
    /// control. Notifications can arrive after a property change, so this is a
    /// point-in-time check, with no guarantee beyond its final observation.
    pub fn revalidate_output_timing_on_control(
        &self,
        receipt: OutputTimingReceipt,
    ) -> Result<OutputTiming, Error> {
        let inner = self
            .inner
            .lock()
            .map_err(|_| bounded_output_error("coreaudio output control is poisoned"))?;
        let watch = inner
            .timing_watch
            .as_ref()
            .filter(|watch| watch.receipt == receipt)
            .ok_or_else(|| {
                bounded_output_error(
                    "coreaudio output timing receipt is not current for this stream",
                )
            })?;
        watch.validate(&inner.audio_unit, inner.device_id)?;
        Ok(watch.snapshot.0)
    }
}

fn stable_output_timing(unit: &AudioUnit, device: AudioDeviceID) -> Result<OutputTiming, Error> {
    let first = output_timing_snapshot(unit, device)?;
    let second = output_timing_snapshot(unit, device)?;
    validate_stable_output_timing(first, second)
}

type OutputTimingSnapshot = (OutputTiming, [u32; 16], usize);

fn validate_stable_output_timing(
    first: OutputTimingSnapshot,
    second: OutputTimingSnapshot,
) -> Result<OutputTiming, Error> {
    if first != second {
        return Err(bounded_output_error(
            "coreaudio output timing changed during query",
        ));
    }
    first.0.hardware_path_client_frames()?;
    Ok(first.0)
}

fn output_timing_snapshot(
    unit: &AudioUnit,
    device: AudioDeviceID,
) -> Result<(OutputTiming, [u32; 16], usize), Error> {
    let actual: AudioDeviceID = output_unit_timing_property(
        unit,
        kAudioOutputUnitProperty_CurrentDevice,
        Scope::Global,
        Element::Output,
    )?;
    let enabled: u32 = output_unit_timing_property(
        unit,
        kAudioOutputUnitProperty_EnableIO,
        Scope::Output,
        Element::Output,
    )?;
    if actual != device
        || device == 0
        || enabled != 1
        || output_timing_u32(
            device,
            kAudioDevicePropertyDeviceIsAlive,
            kAudioObjectPropertyScopeGlobal,
        )? != 1
    {
        return Err(bounded_output_error(
            "coreaudio output device is unavailable",
        ));
    }
    let format: AudioStreamBasicDescription = output_unit_timing_property(
        unit,
        kAudioUnitProperty_StreamFormat,
        Scope::Input,
        Element::Output,
    )?;
    if format.mChannelsPerFrame == 0 {
        return Err(bounded_output_error(
            "coreaudio output channels are unavailable",
        ));
    }
    let address = AudioObjectPropertyAddress {
        mSelector: kAudioDevicePropertyNominalSampleRate,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain,
    };
    let mut rate = 0.0_f64;
    let mut size = size_of::<f64>() as u32;
    // SAFETY: These initialized writable outputs have the exact property type
    // and lifetime for this synchronous native read; its returned size is checked.
    let status = unsafe {
        AudioObjectGetPropertyData(
            device,
            NonNull::from(&address),
            0,
            null(),
            NonNull::from(&mut size),
            NonNull::from(&mut rate).cast(),
        )
    };
    coreaudio::Error::from_os_status(status)?;
    if size != size_of::<f64>() as u32 {
        return Err(bounded_output_error("invalid coreaudio device rate size"));
    }
    let (streams, count) = output_timing_streams(device)?;
    let stream_frames = uniform_output_timing(&streams[..count], |stream| {
        output_timing_u32(
            stream,
            kAudioStreamPropertyLatency,
            kAudioObjectPropertyScopeGlobal,
        )
    })?;
    let timing = OutputTiming {
        device_id: device,
        device_sample_rate: rate,
        client_sample_rate: format.mSampleRate,
        buffer_frames: device_buffer_frames(device)?,
        safety_frames: output_timing_u32(
            device,
            kAudioDevicePropertySafetyOffset,
            kAudioObjectPropertyScopeOutput,
        )?,
        device_frames: output_timing_u32(
            device,
            kAudioDevicePropertyLatency,
            kAudioObjectPropertyScopeOutput,
        )?,
        stream_frames,
        audio_unit_seconds: output_unit_timing_property(
            unit,
            kAudioUnitProperty_Latency,
            Scope::Global,
            Element::Output,
        )?,
    };
    timing.hardware_path_client_frames()?;
    Ok((timing, streams, count))
}

// This private, closed list contains only initialized native POD values with
// valid arbitrary bit patterns. Do not implement for pointers or Rust owners.
trait OutputTimingProperty: Copy {
    fn initialized() -> Self;
}
impl OutputTimingProperty for u32 {
    fn initialized() -> Self {
        0
    }
}
impl OutputTimingProperty for f64 {
    fn initialized() -> Self {
        0.0
    }
}
impl OutputTimingProperty for AudioStreamBasicDescription {
    fn initialized() -> Self {
        Self {
            mSampleRate: 0.0,
            mFormatID: 0,
            mFormatFlags: 0,
            mBytesPerPacket: 0,
            mFramesPerPacket: 0,
            mBytesPerFrame: 0,
            mChannelsPerFrame: 0,
            mBitsPerChannel: 0,
            mReserved: 0,
        }
    }
}

fn output_unit_timing_property<T: OutputTimingProperty>(
    unit: &AudioUnit,
    selector: u32,
    scope: Scope,
    element: Element,
) -> Result<T, Error> {
    let mut value = T::initialized();
    let mut size = size_of::<T>() as u32;
    // SAFETY: The unit is borrowed and live, and the private POD list supplies
    // initialized writable storage of the advertised size/alignment. All calls
    // below use the documented property type. Returned sizes are checked rather
    // than assuming an uninitialized native result is complete.
    let status = unsafe {
        AudioUnitGetProperty(
            *unit.as_ref(),
            selector,
            scope as u32,
            element as u32,
            NonNull::from(&mut value).cast(),
            NonNull::from(&mut size),
        )
    };
    coreaudio::Error::from_os_status(status)?;
    if size != size_of::<T>() as u32 {
        return Err(bounded_output_error(
            "invalid coreaudio output unit timing property size",
        ));
    }
    Ok(value)
}

fn output_timing_u32(
    object: u32,
    selector: u32,
    scope: AudioObjectPropertyScope,
) -> Result<u32, Error> {
    let address = AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: scope,
        mElement: kAudioObjectPropertyElementMain,
    };
    let mut value = 0_u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: The selected UInt32 property writes into a live initialized UInt32
    // with its exact capacity. The synchronous read's returned size is checked.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&address),
            0,
            null(),
            NonNull::from(&mut size),
            NonNull::from(&mut value).cast(),
        )
    };
    coreaudio::Error::from_os_status(status)?;
    if size != size_of::<u32>() as u32 {
        return Err(bounded_output_error(
            "invalid coreaudio timing property size",
        ));
    }
    Ok(value)
}

fn uniform_output_timing(
    streams: &[u32],
    mut read: impl FnMut(u32) -> Result<u32, Error>,
) -> Result<u32, Error> {
    let Some((first, rest)) = streams.split_first().filter(|_| streams.len() <= 16) else {
        return Err(bounded_output_error(
            "invalid coreaudio output stream count",
        ));
    };
    let frames = read(*first)?;
    for stream in rest {
        if read(*stream)? != frames {
            return Err(bounded_output_error(
                "nonuniform coreaudio output stream latency",
            ));
        }
    }
    Ok(frames)
}

fn output_timing_streams(device: AudioDeviceID) -> Result<([u32; 16], usize), Error> {
    let address = AudioObjectPropertyAddress {
        mSelector: kAudioDevicePropertyStreams,
        mScope: kAudioObjectPropertyScopeOutput,
        mElement: kAudioObjectPropertyElementMain,
    };
    let declared_bytes = || {
        let mut bytes = 0;
        // SAFETY: Core Audio reads the property address and writes one u32
        // synchronously. Both objects live through this call.
        let status = unsafe {
            AudioObjectGetPropertyDataSize(
                device,
                NonNull::from(&address),
                0,
                null(),
                NonNull::from(&mut bytes),
            )
        };
        coreaudio::Error::from_os_status(status)?;
        Ok::<u32, Error>(bytes)
    };
    let expected = declared_bytes()?;
    output_timing_stream_count(expected as usize)?;
    let mut streams = [0_u32; 16];
    let mut size = expected;
    // SAFETY: The initialized array has at least the checked advertised
    // capacity. The returned size cannot extend Rust access past the array.
    let status = unsafe {
        AudioObjectGetPropertyData(
            device,
            NonNull::from(&address),
            0,
            null(),
            NonNull::from(&mut size),
            NonNull::from(&mut streams).cast(),
        )
    };
    coreaudio::Error::from_os_status(status)?;
    if size != expected || declared_bytes()? != expected {
        return Err(bounded_output_error(
            "coreaudio output stream inventory changed during query",
        ));
    }
    let count = validate_output_timing_streams(&streams, size as usize)?;
    Ok((streams, count))
}

fn validate_output_timing_streams(streams: &[u32; 16], size: usize) -> Result<usize, Error> {
    let count = output_timing_stream_count(size)?;
    for i in 0..count {
        if streams[i] == 0 || streams[..i].contains(&streams[i]) {
            return Err(bounded_output_error(
                "invalid coreaudio output stream identity",
            ));
        }
    }
    Ok(count)
}

fn output_timing_stream_count(size: usize) -> Result<usize, Error> {
    if size == 0 || size > size_of::<[u32; 16]>() || size % size_of::<u32>() != 0 {
        return Err(bounded_output_error(
            "invalid coreaudio output stream inventory",
        ));
    }
    Ok(size / size_of::<u32>())
}

#[cfg(test)]
mod output_timing_regression {
    use super::*;
    use crate::traits::StreamTrait;

    #[test]
    #[ignore = "runs a silent pinned AUHAL stream on the unchanged default output"]
    fn pinned_auhal_callback_clock_includes_one_device_buffer() {
        use std::sync::atomic::AtomicBool;

        let device = default_output_device().expect("current default CoreAudio output");
        let supported = device.default_output_config().unwrap();
        let config = supported.config();
        let sample_format = supported.sample_format();
        assert_eq!(config.buffer_size, BufferSize::Default);
        assert!(matches!(
            sample_format,
            SampleFormat::F32 | SampleFormat::I16
        ));
        assert!(config.sample_rate > 0);
        let buffer = device_buffer_frames(device.audio_device_id).unwrap();
        assert!(buffer > 0);

        #[derive(Default)]
        struct Observation {
            armed: AtomicBool,
            callback_ns: AtomicU64,
            playback_ns: AtomicU64,
            failed: AtomicBool,
        }
        let observation = Arc::new(Observation::default());
        let data_observation = Arc::clone(&observation);
        let error_observation = Arc::clone(&observation);
        let stream = device
            .build_output_stream_with_limit(
                config,
                sample_format,
                move |data, info| {
                    data.bytes_mut().fill(0);
                    if data_observation.armed.swap(false, Ordering::AcqRel) {
                        let pair = info.timestamp();
                        let callback = u64::try_from(pair.callback.as_nanos());
                        let playback = u64::try_from(pair.playback.as_nanos());
                        if let (Ok(callback), Ok(playback)) = (callback, playback) {
                            data_observation
                                .callback_ns
                                .store(callback, Ordering::Relaxed);
                            data_observation
                                .playback_ns
                                .store(playback, Ordering::Release);
                        } else {
                            data_observation.failed.store(true, Ordering::Release);
                        }
                    }
                },
                move |_| error_observation.failed.store(true, Ordering::Release),
                None,
                true,
            )
            .expect("build silent pinned AUHAL with the existing device buffer");
        stream.play().expect("start silent pinned AUHAL");
        let receipt = stream.watch_output_timing_on_control().unwrap();
        let timing = stream.revalidate_output_timing_on_control(receipt).unwrap();
        assert_eq!(timing.device_id, device.audio_device_id);
        assert_eq!(timing.device_sample_rate, f64::from(config.sample_rate));
        assert_eq!(timing.client_sample_rate, timing.device_sample_rate);
        assert_eq!(timing.buffer_frames, buffer);

        observation.armed.store(true, Ordering::Release);
        let deadline = Instant::now() + Duration::from_millis(500);
        let playback_ns = loop {
            assert!(!observation.failed.load(Ordering::Acquire));
            let playback_ns = observation.playback_ns.load(Ordering::Acquire);
            if playback_ns != 0 {
                break playback_ns;
            }
            assert!(Instant::now() < deadline, "no pinned AUHAL callback");
            std::thread::sleep(Duration::from_millis(1));
        };
        assert_eq!(
            stream.revalidate_output_timing_on_control(receipt).unwrap(),
            timing
        );
        let callback_ns = observation.callback_ns.load(Ordering::Relaxed);
        let observed_ns = playback_ns.checked_sub(callback_ns).unwrap();
        let expected_frames =
            u64::from(buffer) + u64::from(timing.safety_frames) + u64::from(timing.device_frames);
        let expected_ns = expected_frames * 1_000_000_000 / u64::from(config.sample_rate);
        assert!(observed_ns.abs_diff(expected_ns) <= 1);
        let fresh = stream.watch_output_timing_on_control().unwrap();
        assert!(stream.revalidate_output_timing_on_control(receipt).is_err());
        assert_eq!(
            stream.revalidate_output_timing_on_control(fresh).unwrap(),
            timing
        );
        drop(stream);
        assert!(!fresh.current());
        assert_eq!(
            default_output_device().map(|d| d.audio_device_id),
            Some(device.audio_device_id)
        );
        assert_eq!(
            device_buffer_frames(device.audio_device_id).unwrap(),
            buffer
        );
        assert_eq!(
            device.default_output_config().unwrap().sample_rate(),
            config.sample_rate
        );
        println!(
            "pinned AUHAL {:?} callback_ns={callback_ns} playback_ns={playback_ns} delta_ns={observed_ns}",
            timing
        );
    }

    fn timing() -> OutputTiming {
        OutputTiming {
            device_id: 1,
            device_sample_rate: 48_000.0,
            client_sample_rate: 44_100.0,
            buffer_frames: 128,
            safety_frames: 16,
            device_frames: 7,
            stream_frames: 9,
            audio_unit_seconds: 0.125,
        }
    }

    #[test]
    fn changing_nonuniform_and_unavailable_observations_refuse() {
        assert_eq!(uniform_output_timing(&[5, 6], |_| Ok(0)).unwrap(), 0);
        assert!(uniform_output_timing(&[], |_| Ok(0)).is_err());
        assert!(uniform_output_timing(&[1; 17], |_| Ok(0)).is_err());
        assert!(uniform_output_timing(&[5, 6], Ok).is_err());
        assert!(
            uniform_output_timing(&[5], |_| Err(bounded_output_error("property unavailable")))
                .is_err()
        );
        let first = (timing(), [5; 16], 1);
        assert_eq!(
            validate_stable_output_timing(first, first).unwrap(),
            timing()
        );
        assert!(validate_stable_output_timing(
            first,
            (
                OutputTiming {
                    safety_frames: 17,
                    ..timing()
                },
                first.1,
                1
            )
        )
        .is_err());
        assert!(validate_stable_output_timing(first, (timing(), [6; 16], 1)).is_err());
        assert!(validate_stable_output_timing(first, (timing(), first.1, 2)).is_err());
    }

    #[test]
    fn units_round_once_and_do_not_double_count_unclassified_audio_unit_latency() {
        let observed = timing();
        assert_eq!(observed.hardware_path_client_frames().unwrap(), 147);
        assert_eq!(
            OutputTiming {
                client_sample_rate: 48_000.0,
                ..observed
            }
            .hardware_path_client_frames()
            .unwrap(),
            160
        );
        // The AU value remains a separate reported observation. It may already
        // include hardware latency, so it must not silently enter the sum.
        assert_eq!(observed.audio_unit_seconds, 0.125);
        assert_eq!(
            OutputTiming {
                audio_unit_seconds: 0.0,
                ..observed
            }
            .hardware_path_client_frames()
            .unwrap(),
            147
        );
    }

    #[test]
    fn malformed_and_overflowing_timing_never_becomes_known_zero() {
        for value in [
            44_100.5,
            f64::NAN,
            f64::INFINITY,
            0.0,
            -1.0,
            f64::MIN_POSITIVE,
            f64::MAX,
        ] {
            assert!(OutputTiming {
                device_sample_rate: value,
                ..timing()
            }
            .hardware_path_client_frames()
            .is_err());
            assert!(OutputTiming {
                client_sample_rate: value,
                ..timing()
            }
            .hardware_path_client_frames()
            .is_err());
        }
        for value in [f64::NAN, f64::INFINITY, -1.0, f64::MAX] {
            assert!(OutputTiming {
                audio_unit_seconds: value,
                ..timing()
            }
            .hardware_path_client_frames()
            .is_err());
        }
        assert!(OutputTiming {
            device_id: 0,
            ..timing()
        }
        .hardware_path_client_frames()
        .is_err());
        assert!(OutputTiming {
            buffer_frames: 0,
            ..timing()
        }
        .hardware_path_client_frames()
        .is_err());
        assert!(OutputTiming {
            device_frames: u32::MAX,
            ..timing()
        }
        .hardware_path_client_frames()
        .is_err());
        assert!(OutputTiming {
            device_sample_rate: 1.0,
            client_sample_rate: f64::from(u32::MAX),
            ..timing()
        }
        .hardware_path_client_frames()
        .is_err());
        let mut streams = [0; 16];
        for size in [0, 1, 3, 4, 65, usize::MAX] {
            assert!(validate_output_timing_streams(&streams, size).is_err());
        }
        streams[0] = 5;
        assert_eq!(validate_output_timing_streams(&streams, 4).unwrap(), 1);
        streams[1] = 5;
        assert!(validate_output_timing_streams(&streams, 8).is_err());
        streams[1] = 6;
        assert_eq!(validate_output_timing_streams(&streams, 8).unwrap(), 2);
        assert!(output_timing_u32(
            0,
            kAudioDevicePropertyLatency,
            kAudioObjectPropertyScopeOutput
        )
        .is_err());
    }

    #[test]
    fn a_late_signal_cannot_invalidate_a_reused_slot() {
        // Local slot exercises the same matching rule without depending on
        // parallel tests or actual native listener scheduling.
        let slot = AtomicUsize::new(WATCH_STRIDE);
        invalidate_watch_slot(&slot, WATCH_STRIDE);
        assert_eq!(slot.load(Ordering::Acquire), WATCH_STRIDE | WATCH_DIRTY);
        slot.store(2 * WATCH_STRIDE, Ordering::Release);
        invalidate_watch_slot(&slot, WATCH_STRIDE);
        assert_eq!(slot.load(Ordering::Acquire), 2 * WATCH_STRIDE);
    }

    #[test]
    fn actual_pinned_output_unit_reports_component_observations_on_control() {
        let device = default_output_device().expect("native timing probe needs an output device");
        // No stream start, hardware buffer/rate mutation or audio callback.
        let unit = audio_unit_from_device(&device, AudioUnitMode::Output).unwrap();
        let inner_arc = Arc::new(Mutex::new(StreamInner {
            playing: false,
            timing_watch: None,
            audio_unit: unit,
            device_id: device.audio_device_id,
            _loopback_device: None,
        }));
        let monitor: Box<dyn Monitor> = Box::new(
            DisconnectManager::new(
                device.audio_device_id,
                Arc::downgrade(&inner_arc),
                Arc::new(Mutex::new(|_| {})),
            )
            .unwrap(),
        );
        let stream = Stream::new(inner_arc, monitor);
        let observed: crate::platform::CoreAudioOutputTiming =
            stream.output_timing_on_control().unwrap();
        assert_eq!(observed.device_id, device.audio_device_id);
        assert_eq!(
            observed.buffer_frames,
            device_buffer_frames(device.audio_device_id).unwrap()
        );
        assert!(observed.hardware_path_client_frames().unwrap() > 0);
        println!("control-only declared output components: {observed:?}");
        let received: crate::platform::CoreAudioOutputTimingReceipt =
            stream.watch_output_timing_on_control().unwrap();
        assert_eq!(
            stream
                .revalidate_output_timing_on_control(received)
                .unwrap(),
            observed
        );
        let foreign = OutputTimingReceipt::reserve().unwrap();
        assert!(stream.revalidate_output_timing_on_control(foreign).is_err());
        foreign.invalidate();
        foreign.release();

        // Inject a delivered HAL signal through the actual registered shim.
        // No hardware device property is modified.
        unsafe {
            invalidate_hal_timing(
                device.audio_device_id,
                1,
                NonNull::from(&DEVICE_BUFFER_ADDRESS),
                received.user_data(),
            );
        }
        assert!(stream
            .revalidate_output_timing_on_control(received)
            .is_err());
        let fresh = stream.watch_output_timing_on_control().unwrap();
        assert_ne!(received, fresh);
        assert!(stream
            .revalidate_output_timing_on_control(received)
            .is_err());
        received.invalidate(); // Simulate late delivery after unregister.
        assert_eq!(
            stream.revalidate_output_timing_on_control(fresh).unwrap(),
            observed
        );
        drop(stream);
        assert!(!fresh.current());
    }

    #[test]
    fn hal_listener_retired_accepts_only_ok_and_dead_object_errors() {
        assert!(hal_listener_retired(0));
        assert!(hal_listener_retired(kAudioHardwareBadObjectError));
        assert!(hal_listener_retired(kAudioHardwareBadDeviceError));
        assert!(hal_listener_retired(kAudioHardwareBadStreamError));
        assert!(!hal_listener_retired(-1));
        assert!(!hal_listener_retired(1));
    }

    #[test]
    fn disappeared_device_retirement_releases_watch_slots_past_capacity() {
        let device = default_output_device().expect("native timing probe needs an output device");
        let unit = audio_unit_from_device(&device, AudioUnitMode::Output).unwrap();
        let snapshot = output_timing_snapshot(&unit, device.audio_device_id).unwrap();
        // Use a nonexistent AudioObjectID so CoreAudio returns
        // kAudioHardwareBadObjectError / kAudioHardwareBadDeviceError on removal,
        // matching a hot-unplugged USB/Bluetooth device.
        let disappeared_id: AudioObjectID = AudioObjectID::MAX - 1;
        let dead_address = timing_address(
            kAudioDevicePropertyNominalSampleRate,
            kAudioObjectPropertyScopeGlobal,
        );
        for _ in 0..(WATCH_SLOTS + 8) {
            let receipt = OutputTimingReceipt::reserve().expect("watch slot must not leak");
            let watch = OutputTimingWatch {
                receipt,
                snapshot,
                hal: vec![(disappeared_id, dead_address)],
                unit_count: 0,
            };
            watch.retire(&unit);
            assert!(!receipt.current());
        }
        // Verify we can still reserve after >WATCH_SLOTS disappeared-device retirements.
        let final_receipt = OutputTimingReceipt::reserve().expect("slot still available");
        final_receipt.invalidate();
        final_receipt.release();
    }

    #[test]
    fn output_route_listener_wakes_immediately_on_hal_notification_and_retires_cleanly() {
        let listener = OutputRouteListener::new().expect("register route listener");
        let mut seen = listener.generation();
        let handle = std::thread::spawn(move || {
            let start = Instant::now();
            let changed = listener.wait_for_change(&mut seen, Duration::from_secs(5));
            (changed, start.elapsed(), seen)
        });
        std::thread::sleep(Duration::from_millis(5));
        let notify_at = Instant::now();
        let addr = timing_address(
            kAudioHardwarePropertyDefaultOutputDevice,
            kAudioObjectPropertyScopeGlobal,
        );
        // SAFETY: Invokes the `'static` notification callback with a valid address.
        unsafe {
            notify_route_hal_change(
                kAudioObjectSystemObject as AudioObjectID,
                1,
                NonNull::from(&addr),
                std::ptr::null_mut(),
            );
        }
        let (changed, _waited, after_gen) = handle.join().unwrap();
        assert!(changed);
        assert!(after_gen > 0);
        assert!(notify_at.elapsed() < Duration::from_millis(250));

        for _ in 0..(WATCH_SLOTS + 8) {
            let mut l = OutputRouteListener::new().expect("re-register route listener");
            l.sync_default_device();
            drop(l);
        }
    }

    #[test]
    fn output_latency_rate_uses_hardware_rate_for_unbounded_and_rerouted_streams() {
        // 512 hardware frames on a 48 kHz device with a 96 kHz client stream:
        // hardware delay must use 48 kHz (~10.67 ms), not 96 kHz (~5.33 ms).
        let packed = pack_output_latency(512, 48_000);
        let (frames, rate) = resolve_output_latency(packed, 1024, 96_000);
        assert_eq!((frames, rate), (512, 48_000));
        assert_eq!(
            frames_to_duration(frames, rate),
            frames_to_duration(512, 48_000)
        );

        // Default-output reroute to a 96 kHz device with 256 hardware frames while client stays 44.1 kHz.
        let rerouted = pack_output_latency(256, 96_000);
        let (frames, rate) = resolve_output_latency(rerouted, 512, 44_100);
        assert_eq!((frames, rate), (256, 96_000));

        // Unknown hardware depth (0): fall back to client callback frames at client rate.
        let unknown_depth = pack_output_latency(0, 48_000);
        assert_eq!(
            resolve_output_latency(unknown_depth, 640, 96_000),
            (640, 96_000)
        );

        // Known hardware depth with unavailable hardware rate (0): fall back to client rate.
        let unknown_rate = pack_output_latency(512, 0);
        assert_eq!(
            resolve_output_latency(unknown_rate, 1024, 96_000),
            (512, 96_000)
        );
    }
}

/// Packs hardware latency frames (low 32 bits) and hardware sample rate (high 32 bits)
/// so the RT output callback can read both atomically without locks.
pub(super) fn pack_output_latency(frames: usize, hardware_rate: SampleRate) -> u64 {
    let frames = u32::try_from(frames).unwrap_or(u32::MAX);
    (u64::from(hardware_rate) << 32) | u64::from(frames)
}

/// Resolves `(latency_frames, latency_rate)` for `frames_to_duration` on the RT callback.
/// When hardware depth is `0` (unavailable), falls back to client-domain `fallback_frames`
/// at `client_rate`; otherwise uses the packed hardware frames and hardware rate (or
/// `client_rate` if the hardware rate was unavailable).
fn resolve_output_latency(
    packed: u64,
    fallback_frames: usize,
    client_rate: SampleRate,
) -> (FrameCount, SampleRate) {
    let frames = packed as u32;
    if frames == 0 {
        return (fallback_frames as FrameCount, client_rate);
    }
    let hardware_rate = (packed >> 32) as SampleRate;
    let rate = if hardware_rate > 0 {
        hardware_rate
    } else {
        client_rate
    };
    (FrameCount::from(frames), rate)
}

fn device_buffer_frames(device: AudioDeviceID) -> Result<u32, Error> {
    let mut frames = 0_u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: Both output pointers are writable for the synchronous property read.
    let status = unsafe {
        AudioObjectGetPropertyData(
            device,
            NonNull::from(&DEVICE_BUFFER_ADDRESS),
            0,
            null(),
            NonNull::from(&mut size),
            NonNull::from(&mut frames).cast(),
        )
    };
    coreaudio::Error::from_os_status(status)?;
    if size != size_of::<u32>() as u32 || frames == 0 {
        return Err(bounded_output_error("invalid coreaudio device buffer size"));
    }
    Ok(frames)
}

impl PartialEq for Device {
    fn eq(&self, other: &Self) -> bool {
        self.audio_device_id == other.audio_device_id
    }
}

impl Eq for Device {}

impl fmt::Display for Device {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let desc = self.description().map_err(|_| fmt::Error)?;
        f.write_str(desc.name())
    }
}

impl std::hash::Hash for Device {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.audio_device_id.hash(state);
    }
}

impl fmt::Debug for Device {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_struct("Device")
            .field("audio_device_id", &self.audio_device_id)
            .field("name", &self.description().map(|d| d.name().to_owned()))
            .finish()
    }
}

/// Configure stream format and buffer size for CoreAudio stream.
///
/// This handles the common setup tasks for both input and output streams:
/// - Sets the stream format (ASBD)
/// - Configures buffer size for Fixed buffer size requests
fn configure_stream_format_and_buffer(
    audio_unit: &mut AudioUnit,
    config: StreamConfig,
    sample_format: SampleFormat,
    scope: Scope,
    element: Element,
    device_id: AudioDeviceID,
) -> Result<(), Error> {
    // Set the stream format using stream-specific scope/element
    // - Input streams: scope=Output, element=Input (configuring output format of input element)
    // - Output streams: scope=Input, element=Output (configuring input format of output element)
    let asbd = asbd_from_config(config, sample_format);
    audio_unit.set_property(kAudioUnitProperty_StreamFormat, scope, element, Some(&asbd))?;

    // Configure device buffer size if requested
    if let BufferSize::Fixed(buffer_size) = config.buffer_size {
        // Pre-validate against the hardware range so callers get a human-readable error.
        if let Ok(SupportedBufferSize::Range { min, max }) =
            get_io_buffer_frame_size_range(device_id)
        {
            if !(min..=max).contains(&buffer_size) {
                return Err(Error::with_message(
                    ErrorKind::UnsupportedConfig,
                    format!(
                        "Buffer size {buffer_size} is not in the supported range {min}..={max}"
                    ),
                ));
            }
        }
        // IMPORTANT: Buffer frame size is a DEVICE-LEVEL property, not stream-specific.
        // Unlike stream format above, we ALWAYS use Scope::Global + Element::Output
        // for device properties, regardless of whether this is an input or output stream.
        // This is consistent with other device properties like:
        // - kAudioOutputUnitProperty_CurrentDevice
        // - kAudioDevicePropertyBufferFrameSizeRange
        // The Element::Output here doesn't mean "output stream only" - it's the
        // canonical element used for device-wide properties in Core Audio.
        audio_unit.set_property(
            kAudioDevicePropertyBufferFrameSize,
            Scope::Global,
            Element::Output,
            Some(&buffer_size),
        )?;
    }

    Ok(())
}

/// Returns the sum of the device latency and safety offset in frames.
pub(crate) fn get_device_extra_latency_frames(audio_unit: &AudioUnit, scope: Scope) -> usize {
    let device_latency: u32 = audio_unit
        .get_property(kAudioDevicePropertyLatency, scope, Element::Output)
        .unwrap_or(0);
    let safety_offset: u32 = audio_unit
        .get_property(kAudioDevicePropertySafetyOffset, scope, Element::Output)
        .unwrap_or(0);
    (device_latency + safety_offset) as usize
}

/// Setup common callback variables, querying both the I/O buffer size and extra hardware latency.
///
/// Returns `(bytes_per_channel, sample_rate, device_buffer_frames, extra_latency_frames)`
fn setup_callback_vars(
    audio_unit: &AudioUnit,
    config: StreamConfig,
    sample_format: SampleFormat,
    scope: Scope,
) -> (usize, SampleRate, Option<usize>, usize) {
    let bytes_per_channel = sample_format.sample_size();
    let sample_rate = config.sample_rate;

    let device_buffer_frames = get_device_buffer_frame_size(audio_unit).ok();
    let extra_latency_frames = get_device_extra_latency_frames(audio_unit, scope);

    (
        bytes_per_channel,
        sample_rate,
        device_buffer_frames,
        extra_latency_frames,
    )
}

/// Query the current device buffer frame size from CoreAudio.
///
/// Buffer frame size is a device-level property that always uses Scope::Global + Element::Output,
/// regardless of whether the audio unit is configured for input or output streams.
pub(crate) fn get_device_buffer_frame_size(
    audio_unit: &AudioUnit,
) -> Result<usize, coreaudio::Error> {
    // Device-level property: always use Scope::Global + Element::Output
    // This is consistent with how we set the buffer size and query the buffer size range
    let frames: u32 = audio_unit.get_property(
        kAudioDevicePropertyBufferFrameSize,
        Scope::Global,
        Element::Output,
    )?;
    Ok(frames as usize)
}

#[allow(clippy::cast_ptr_alignment)]
fn parse_stream_configuration_channel_count(bytes: &[u8]) -> Option<usize> {
    if bytes.is_empty() {
        return Some(0);
    }
    if bytes.len() < size_of::<u32>() {
        return None;
    }
    // SAFETY: `bytes.len() >= size_of::<u32>()`; `mNumberBuffers` is at offset 0 of `AudioBufferList`.
    let n_buffers = unsafe { core::ptr::read_unaligned(bytes.as_ptr().cast::<u32>()) } as usize;
    if n_buffers == 0 {
        return Some(0);
    }
    let buffers_offset = core::mem::offset_of!(AudioBufferList, mBuffers);
    let required = buffers_offset.checked_add(n_buffers.checked_mul(size_of::<AudioBuffer>())?)?;
    if bytes.len() < required {
        return None;
    }
    let mut n_channels = 0usize;
    for i in 0..n_buffers {
        let offset = buffers_offset + i * size_of::<AudioBuffer>();
        // SAFETY: `offset + size_of::<AudioBuffer>() <= required <= bytes.len()`.
        let buf = unsafe {
            core::ptr::read_unaligned(bytes.as_ptr().add(offset).cast::<AudioBuffer>())
        };
        n_channels = n_channels.checked_add(buf.mNumberChannels as usize)?;
    }
    Some(n_channels)
}

#[cfg(test)]
mod stream_configuration_bounds_regression {
    use super::*;

    #[test]
    fn rejects_truncated_or_overflowing_audio_buffer_lists_and_handles_empty() {
        assert_eq!(parse_stream_configuration_channel_count(&[]), Some(0));
        assert_eq!(parse_stream_configuration_channel_count(&[1, 2]), None);
        assert_eq!(
            parse_stream_configuration_channel_count(&0u32.to_ne_bytes()),
            Some(0)
        );
        // Declares 2 buffers but supplies only the 4-byte count header.
        assert_eq!(
            parse_stream_configuration_channel_count(&2u32.to_ne_bytes()),
            None
        );
        // Valid 2-buffer layout with 2 + 4 channels.
        let buffers_offset = core::mem::offset_of!(AudioBufferList, mBuffers);
        let mut raw = vec![0u8; buffers_offset + 2 * size_of::<AudioBuffer>()];
        raw[..4].copy_from_slice(&2u32.to_ne_bytes());
        let b0 = AudioBuffer {
            mNumberChannels: 2,
            mDataByteSize: 0,
            mData: core::ptr::null_mut(),
        };
        let b1 = AudioBuffer {
            mNumberChannels: 4,
            mDataByteSize: 0,
            mData: core::ptr::null_mut(),
        };
        unsafe {
            core::ptr::write_unaligned(raw.as_mut_ptr().add(buffers_offset).cast::<AudioBuffer>(), b0);
            core::ptr::write_unaligned(
                raw.as_mut_ptr()
                    .add(buffers_offset + size_of::<AudioBuffer>())
                    .cast::<AudioBuffer>(),
                b1,
            );
        }
        assert_eq!(parse_stream_configuration_channel_count(&raw), Some(6));
        // Truncating 1 byte off the second buffer must be rejected.
        assert_eq!(
            parse_stream_configuration_channel_count(&raw[..raw.len() - 1]),
            None
        );
    }
}
