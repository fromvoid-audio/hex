use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc, Arc, Mutex, Weak,
};

use coreaudio::audio_unit::{AudioUnit, Scope};
use objc2_core_audio::{
    kAudioDeviceProcessorOverload, kAudioDevicePropertyDeviceIsAlive,
    kAudioDevicePropertyNominalSampleRate, kAudioHardwarePropertyDefaultOutputDevice,
    kAudioObjectPropertyElementMain, kAudioObjectPropertyScopeGlobal, kAudioObjectSystemObject,
    AudioDeviceID, AudioObjectID, AudioObjectPropertyAddress,
};
use property_listener::AudioObjectPropertyListener;

pub use self::enumerate::{default_input_device, default_output_device, Devices};
use super::{
    asbd_from_config, check_os_status, host_time_to_stream_instant, HostTimebase, OSStatus,
};
use crate::{
    host::{coreaudio::macos::loopback::LoopbackDevice, emit_error, latch::Latch, try_emit_error},
    traits::{DeviceTrait, HostTrait, StreamTrait},
    Error, ErrorKind, FrameCount, ResultExt, StreamInstant,
};

mod device;
pub mod enumerate;
mod loopback;
mod property_listener;
use device::OutputTimingWatch;
pub use device::{Device, OutputRouteListener, OutputTiming, OutputTimingReceipt};

/// CoreAudio host, the default host on macOS.
#[derive(Debug)]
pub struct Host;

impl Host {
    pub fn new() -> Result<Self, Error> {
        Ok(Host)
    }
}

impl HostTrait for Host {
    type Devices = Devices;
    type Device = Device;

    fn is_available() -> bool {
        // Assume coreaudio is always available
        true
    }

    fn devices(&self) -> Result<Self::Devices, Error> {
        Devices::new()
    }

    fn default_input_device(&self) -> Option<Self::Device> {
        default_input_device()
    }

    fn default_output_device(&self) -> Option<Self::Device> {
        default_output_device()
    }
}

/// Type alias for the error callback to reduce complexity
type ErrorCallback = dyn FnMut(Error) + Send;

/// Spawns a dedicated thread that registers a single property listener, calling `on_change` on
/// each firing. The listener is deregistered when the returned `Sender<()>` is dropped.
fn spawn_property_listener_thread<F>(
    object_id: AudioObjectID,
    address: AudioObjectPropertyAddress,
    on_change: F,
) -> Result<mpsc::Sender<()>, Error>
where
    F: FnMut() + Send + 'static,
{
    let (shutdown_tx, shutdown_rx) = mpsc::channel::<()>();
    let (ready_tx, ready_rx) = mpsc::channel();

    std::thread::spawn(move || {
        let listener = AudioObjectPropertyListener::new(object_id, address, on_change);
        match listener {
            Ok(_l) => {
                let _ = ready_tx.send(Ok(()));
                let _ = shutdown_rx.recv();
            }
            Err(e) => {
                let _ = ready_tx.send(Err(e));
            }
        }
    });

    ready_rx.recv().map_err(|_| {
        Error::with_message(
            ErrorKind::StreamInvalidated,
            "property listener thread terminated unexpectedly",
        )
    })??;

    Ok(shutdown_tx)
}

/// Forwards a `kAudioDevicePropertyDeviceIsAlive` disconnect error to the caller's error callback.
pub(super) fn forward_device_disconnect(error_callback: &Arc<Mutex<ErrorCallback>>) {
    let _ = try_emit_error(
        error_callback,
        Error::with_message(ErrorKind::DeviceNotAvailable, "Device disconnected"),
    );
}

/// Registers `kAudioDeviceProcessorOverload` and `kAudioDevicePropertyDeviceIsAlive` listeners on
/// `device_id` on a single dedicated thread (CoreAudio requires add/remove on the same thread).
/// Overload notifications fire on the RT thread and report `Xrun`; disconnect notifications report
/// `DeviceNotAvailable` once `ready` is set and the owning `Stream` is still alive.
fn spawn_default_device_listeners(
    device_id: AudioDeviceID,
    stream_weak: Weak<Mutex<StreamInner>>,
    ready: Arc<AtomicBool>,
    error_callback: &Arc<Mutex<ErrorCallback>>,
) -> Result<mpsc::Sender<()>, Error> {
    let (shutdown_tx, shutdown_rx) = mpsc::channel::<()>();
    let (ready_tx, ready_rx) = mpsc::channel();
    let overload_cb = error_callback.clone();
    let disconnect_cb = error_callback.clone();

    std::thread::spawn(move || {
        let overload_listener = AudioObjectPropertyListener::new(
            device_id,
            AudioObjectPropertyAddress {
                mSelector: kAudioDeviceProcessorOverload,
                mScope: kAudioObjectPropertyScopeGlobal,
                mElement: kAudioObjectPropertyElementMain,
            },
            move || {
                let _ = try_emit_error(&overload_cb, ErrorKind::Xrun.into());
            },
        );
        let alive_listener = AudioObjectPropertyListener::new(
            device_id,
            AudioObjectPropertyAddress {
                mSelector: kAudioDevicePropertyDeviceIsAlive,
                mScope: kAudioObjectPropertyScopeGlobal,
                mElement: kAudioObjectPropertyElementMain,
            },
            move || {
                if ready.load(Ordering::Acquire) && stream_weak.upgrade().is_some() {
                    forward_device_disconnect(&disconnect_cb);
                }
            },
        );
        match (overload_listener, alive_listener) {
            (Ok(_overload), Ok(_alive)) => {
                let _ = ready_tx.send(Ok(()));
                let _ = shutdown_rx.recv();
            }
            (Err(e), _) | (_, Err(e)) => {
                let _ = ready_tx.send(Err(e));
            }
        }
    });

    ready_rx.recv().map_err(|_| {
        Error::with_message(
            ErrorKind::StreamInvalidated,
            "property listener thread terminated unexpectedly",
        )
    })??;

    Ok(shutdown_tx)
}

/// A device monitor that can signal when the owning `Stream` handle has been returned to the
/// caller, allowing the delivery thread to start processing events.
pub(super) trait Monitor: Send + Sync {
    /// Unblocks the delivery thread. Called after `Stream::new()` and from `Stream::drop()`.
    fn signal_ready(&self);
}

/// Manages device disconnection listener on a dedicated thread to ensure the
/// AudioObjectPropertyListener is always created and dropped on the same thread.
/// This avoids potential threading issues with CoreAudio APIs.
///
/// When a device disconnects, this manager:
/// 1. Attempts to pause the stream to stop audio I/O
/// 2. Calls the error callback with `ErrorKind::DeviceNotAvailable`
///
/// The dedicated thread architecture ensures `Stream` can implement `Send`.
struct DisconnectManager {
    latch: Latch,
    _shutdown_tx: mpsc::Sender<()>,
}

impl DisconnectManager {
    fn new(
        device_id: AudioDeviceID,
        stream_weak: Weak<Mutex<StreamInner>>,
        error_callback: Arc<Mutex<ErrorCallback>>,
    ) -> Result<Self, Error> {
        let (shutdown_tx, shutdown_rx) = mpsc::channel();
        let (disconnect_tx, disconnect_rx) = mpsc::channel::<Error>();
        let (ready_tx, ready_rx) = mpsc::channel();

        // Spawn a dedicated thread to own all listeners. CoreAudio requires that
        // AudioObjectPropertyListeners are added and removed on the same thread.
        let disconnect_tx_alive = disconnect_tx.clone();
        let disconnect_tx_rate = disconnect_tx;
        let error_callback_overload = error_callback.clone();
        std::thread::spawn(move || {
            let alive_address = AudioObjectPropertyAddress {
                mSelector: kAudioDevicePropertyDeviceIsAlive,
                mScope: kAudioObjectPropertyScopeGlobal,
                mElement: kAudioObjectPropertyElementMain,
            };
            let alive_listener =
                AudioObjectPropertyListener::new(device_id, alive_address, move || {
                    let _ = disconnect_tx_alive.send(Error::with_message(
                        ErrorKind::DeviceNotAvailable,
                        "Device disconnected",
                    ));
                });

            let rate_address = AudioObjectPropertyAddress {
                mSelector: kAudioDevicePropertyNominalSampleRate,
                mScope: kAudioObjectPropertyScopeGlobal,
                mElement: kAudioObjectPropertyElementMain,
            };
            let rate_listener =
                AudioObjectPropertyListener::new(device_id, rate_address, move || {
                    let _ = disconnect_tx_rate.send(Error::with_message(
                        ErrorKind::StreamInvalidated,
                        "Device sample rate changed",
                    ));
                });

            // Overload notifications fire on the RT thread.
            let overload_address = AudioObjectPropertyAddress {
                mSelector: kAudioDeviceProcessorOverload,
                mScope: kAudioObjectPropertyScopeGlobal,
                mElement: kAudioObjectPropertyElementMain,
            };
            let overload_listener =
                AudioObjectPropertyListener::new(device_id, overload_address, move || {
                    let _ = try_emit_error(&error_callback_overload, ErrorKind::Xrun.into());
                });

            match (alive_listener, rate_listener, overload_listener) {
                (Ok(_alive), Ok(_rate), Ok(_overload)) => {
                    let _ = ready_tx.send(Ok(()));
                    // Block until the stream is dropped; listeners are removed on drop.
                    let _ = shutdown_rx.recv();
                }
                (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => {
                    let _ = ready_tx.send(Err(e));
                }
            }
        });

        ready_rx.recv().map_err(|_| {
            Error::with_message(
                ErrorKind::StreamInvalidated,
                "Stream monitor terminated unexpectedly",
            )
        })??;

        let mut latch = Latch::new();
        let waiter = latch.waiter();

        let handle = std::thread::Builder::new()
            .name("cpal-coreaudio-disconnect".into())
            .spawn(move || {
                // If the Latch is dropped without being released (error path), exit cleanly.
                if !waiter.wait() {
                    return;
                }
                while let Ok(err) = disconnect_rx.recv() {
                    if let Some(stream_arc) = stream_weak.upgrade() {
                        if let Ok(mut stream_inner) = stream_arc.try_lock() {
                            let _ = stream_inner.pause();
                        }
                        emit_error(&error_callback, err);
                    } else {
                        break;
                    }
                }
            })
            .map_err(|e| {
                Error::with_message(
                    ErrorKind::ResourceExhausted,
                    format!("Failed to spawn disconnect thread: {e}"),
                )
            })?;

        latch.add_thread(handle.thread().clone());
        Ok(DisconnectManager {
            latch,
            _shutdown_tx: shutdown_tx,
        })
    }
}

impl Monitor for DisconnectManager {
    fn signal_ready(&self) {
        self.latch.release();
    }
}

/// Manages the system default output device change listener on a dedicated thread.
///
/// When the system default output device changes:
/// - If a new valid default exists, AudioUnit reroutes and `DeviceChanged` is reported.
/// - If there is no new default, the stream is paused and `DeviceNotAvailable` is reported.
struct DefaultOutputMonitor {
    latch: Latch,
    ready: Arc<AtomicBool>,
    _shutdown_tx: mpsc::Sender<()>,
}

impl DefaultOutputMonitor {
    fn new(
        stream_weak: Weak<Mutex<StreamInner>>,
        error_callback: Arc<Mutex<ErrorCallback>>,
        latency_refresh: Option<(Arc<AtomicU64>, Scope)>,
    ) -> Result<Self, Error> {
        let (change_tx, change_rx) = mpsc::channel::<()>();
        let shutdown_tx = spawn_property_listener_thread(
            kAudioObjectSystemObject as AudioObjectID,
            AudioObjectPropertyAddress {
                mSelector: kAudioHardwarePropertyDefaultOutputDevice,
                mScope: kAudioObjectPropertyScopeGlobal,
                mElement: kAudioObjectPropertyElementMain,
            },
            move || {
                let _ = change_tx.send(());
            },
        )?;

        let ready = Arc::new(AtomicBool::new(false));
        // The overload (xrun) and DeviceIsAlive listeners target a specific device, so they must
        // be re-registered against whatever device is current whenever the default output reroutes.
        // Held only to shut down the previous listener thread on drop when reassigned below.
        let device_error_callback = error_callback.clone();
        let device_ready = ready.clone();
        let mut device_shutdown_tx = default_output_device()
            .map(|device| {
                spawn_default_device_listeners(
                    device.audio_device_id,
                    stream_weak.clone(),
                    device_ready.clone(),
                    &device_error_callback,
                )
            })
            .transpose()?;

        let mut latch = Latch::new();
        let waiter = latch.waiter();

        let handle = std::thread::Builder::new()
            .name("cpal-coreaudio-default-output".into())
            .spawn(move || {
                if !waiter.wait() {
                    return;
                }
                while let Ok(()) = change_rx.recv() {
                    let Some(stream) = stream_weak.upgrade() else {
                        break;
                    };
                    match default_output_device() {
                        None => {
                            drop(device_shutdown_tx.take());
                            if let Ok(mut inner) = stream.try_lock() {
                                let _ = inner.pause();
                            }
                            emit_error(
                                &error_callback,
                                Error::with_message(
                                    ErrorKind::DeviceNotAvailable,
                                    "no default output device",
                                ),
                            );
                        }
                        Some(device) => {
                            // DefaultOutput AudioUnit rerouted automatically: recompute and notify
                            // both the hardware buffer depth and nominal sample rate for the new device.
                            if let Some((latency, scope)) = &latency_refresh {
                                if let Ok(inner) = stream.lock() {
                                    let depth =
                                        device::get_device_buffer_frame_size(&inner.audio_unit)
                                            .ok()
                                            .map_or(0, |buffer| {
                                                buffer
                                                    + device::get_device_extra_latency_frames(
                                                        &inner.audio_unit,
                                                        *scope,
                                                    )
                                            });
                                    let hardware_rate = device
                                        .default_output_config()
                                        .ok()
                                        .map_or(0, |cfg| cfg.sample_rate());
                                    latency.store(
                                        device::pack_output_latency(depth, hardware_rate),
                                        Ordering::Relaxed,
                                    );
                                }
                            }
                            device_shutdown_tx = spawn_default_device_listeners(
                                device.audio_device_id,
                                stream_weak.clone(),
                                device_ready.clone(),
                                &device_error_callback,
                            )
                            .ok();
                            emit_error(
                                &error_callback,
                                Error::with_message(
                                    ErrorKind::DeviceChanged,
                                    "default output device changed",
                                ),
                            );
                        }
                    }
                }
                drop(device_shutdown_tx);
            })
            .map_err(|e| {
                Error::with_message(
                    ErrorKind::ResourceExhausted,
                    format!("failed to spawn default-output monitor thread: {e}"),
                )
            })?;

        latch.add_thread(handle.thread().clone());
        Ok(DefaultOutputMonitor {
            latch,
            ready,
            _shutdown_tx: shutdown_tx,
        })
    }
}

impl Monitor for DefaultOutputMonitor {
    fn signal_ready(&self) {
        self.ready.store(true, Ordering::Release);
        self.latch.release();
    }
}

struct StreamInner {
    playing: bool,
    timing_watch: Option<OutputTimingWatch>,
    audio_unit: AudioUnit,
    // Track the device with which the audio unit was spawned
    device_id: AudioDeviceID,
    /// Manage the lifetime of the aggregate device used for loopback recording
    _loopback_device: Option<LoopbackDevice>,
}

impl Drop for StreamInner {
    fn drop(&mut self) {
        self.clear_timing_watch();
    }
}

impl StreamInner {
    fn clear_timing_watch(&mut self) {
        if let Some(watch) = self.timing_watch.take() {
            watch.retire(&self.audio_unit);
        }
    }

    fn play(&mut self) -> Result<(), Error> {
        if !self.playing {
            self.clear_timing_watch();
            self.audio_unit
                .start()
                .context("Failed to start audio unit")?;
            self.playing = true;
        }
        Ok(())
    }

    fn pause(&mut self) -> Result<(), Error> {
        if self.playing {
            self.clear_timing_watch();
            self.audio_unit
                .stop()
                .context("Failed to stop audio unit")?;
            self.playing = false;
        }
        Ok(())
    }
}

pub struct Stream {
    inner: Arc<Mutex<StreamInner>>,
    monitor: Box<dyn Monitor>,
}

impl Stream {
    fn new(inner: Arc<Mutex<StreamInner>>, monitor: Box<dyn Monitor>) -> Self {
        Self { inner, monitor }
    }

    fn signal_ready(&self) {
        self.monitor.signal_ready();
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // Unblock monitor delivery threads if the stream is dropped early.
        self.monitor.signal_ready();
    }
}

impl StreamTrait for Stream {
    fn play(&self) -> Result<(), Error> {
        self.inner
            .lock()
            .map_err(|_| Error::with_message(ErrorKind::StreamInvalidated, "Stream lock poisoned"))?
            .play()
    }

    fn pause(&self) -> Result<(), Error> {
        self.inner
            .lock()
            .map_err(|_| Error::with_message(ErrorKind::StreamInvalidated, "Stream lock poisoned"))?
            .pause()
    }

    fn now(&self) -> StreamInstant {
        let m_host_time = unsafe { mach2::mach_time::mach_absolute_time() };
        host_time_to_stream_instant(m_host_time).expect("mach_timebase_info failed")
    }

    fn buffer_size(&self) -> Result<FrameCount, Error> {
        let stream = self.inner.lock().map_err(|_| {
            Error::with_message(ErrorKind::StreamInvalidated, "Stream lock poisoned")
        })?;
        device::get_device_buffer_frame_size(&stream.audio_unit)
            .map(|size| size as FrameCount)
            .context("Failed to get buffer frame size")
    }
}

#[cfg(test)]
mod test {
    use crate::{
        default_host,
        traits::{DeviceTrait, HostTrait, StreamTrait},
        InputCallbackInfo, OutputCallbackInfo, Sample,
    };

    #[test]
    fn test_play() {
        let host = default_host();
        let device = host.default_output_device().unwrap();

        let mut supported_configs_range = device.supported_output_configs().unwrap();
        let supported_config = supported_configs_range
            .next()
            .unwrap()
            .with_max_sample_rate();
        let config = supported_config.config();

        let stream = device
            .build_output_stream(
                config,
                write_silence::<f32>,
                move |err| println!("Error: {err}"),
                None, // None=blocking, Some(Duration)=timeout
            )
            .unwrap();
        stream.play().unwrap();
        std::thread::sleep(std::time::Duration::from_secs(1));
    }

    #[test]
    fn test_record() {
        let host = default_host();
        let device = host.default_input_device().unwrap();
        println!("Device: {:?}", device.description());

        let mut supported_configs_range = device.supported_input_configs().unwrap();
        println!("Supported configs:");
        for config in supported_configs_range.clone() {
            println!("{:?}", config)
        }
        let supported_config = supported_configs_range
            .next()
            .unwrap()
            .with_max_sample_rate();
        let config = supported_config.config();

        let stream = device
            .build_input_stream(
                config,
                move |data: &[f32], _: &InputCallbackInfo| {
                    // react to stream events and read or write stream data here.
                    println!("Got data: {:?}", &data[..25]);
                },
                move |err| println!("Error: {err}"),
                None, // None=blocking, Some(Duration)=timeout
            )
            .unwrap();
        stream.play().unwrap();
        std::thread::sleep(std::time::Duration::from_secs(1));
    }

    #[test]
    fn test_record_output() {
        if std::env::var("CI").is_ok() {
            println!("Skipping test_record_output in CI environment due to permissions");
            return;
        }

        let host = default_host();
        let device = host.default_output_device().unwrap();

        let mut supported_configs_range = device.supported_output_configs().unwrap();
        let supported_config = supported_configs_range
            .next()
            .unwrap()
            .with_max_sample_rate();
        let config = supported_config.config();

        println!("Building input stream");
        let stream = device
            .build_input_stream(
                config,
                move |data: &[f32], _: &InputCallbackInfo| {
                    // react to stream events and read or write stream data here.
                    println!("Got data: {:?}", &data[..25]);
                },
                move |err| println!("Error: {err}"),
                None, // None=blocking, Some(Duration)=timeout
            )
            .unwrap();
        stream.play().unwrap();
        std::thread::sleep(std::time::Duration::from_secs(1));
    }

    fn write_silence<T: Sample>(data: &mut [T], _: &OutputCallbackInfo) {
        for sample in data.iter_mut() {
            *sample = Sample::EQUILIBRIUM;
        }
    }
}

/// Current-thread time constraint for an auxiliary audio worker.
///
/// Construct on a dedicated, ordinarily scheduled worker. No call belongs on
/// the device callback. The caller owns admission, deadlines and retirement.
pub struct WorkerTimeConstraint {
    thread: mach2::mach_types::thread_t,
    policy: mach2::thread_policy::thread_time_constraint_policy_data_t,
    active: bool,
    _current_thread_only: std::marker::PhantomData<*mut ()>,
}

impl WorkerTimeConstraint {
    /// Acquire the current thread and validate the time constraint without
    /// changing its scheduling class. Existing real-time threads refuse.
    pub fn for_current_thread(
        period: std::time::Duration,
        computation: std::time::Duration,
        constraint: std::time::Duration,
    ) -> Result<Self, Error> {
        use mach2::{mach_init::mach_thread_self, port::MACH_PORT_NULL, thread_policy::*};

        let refused = || {
            Error::with_message(
                ErrorKind::InvalidInput,
                "invalid auxiliary audio worker time constraint",
            )
        };
        if computation.is_zero() || computation > constraint / 2 || constraint > period {
            return Err(refused());
        }
        let ratio = super::read_host_timebase()?;
        let ticks = |duration: std::time::Duration| {
            let numerator = duration.as_nanos().checked_mul(u128::from(ratio.denom))?;
            u32::try_from(numerator.checked_div(u128::from(ratio.numer))?)
                .ok()
                .filter(|value| *value != 0)
        };
        let policy = thread_time_constraint_policy_data_t {
            period: ticks(period).ok_or_else(refused)?,
            computation: ticks(computation).ok_or_else(refused)?,
            constraint: ticks(constraint).ok_or_else(refused)?,
            preemptible: 1,
        };
        // SAFETY: this returns a send right for the calling thread. The
        // non-Send owner deallocates it even when the policy check fails.
        let thread = unsafe { mach_thread_self() };
        if thread == MACH_PORT_NULL {
            return Err(refused());
        }
        let owner = Self {
            thread,
            policy,
            active: false,
            _current_thread_only: std::marker::PhantomData,
        };
        if !owner.is_ordinary()? {
            return Err(refused());
        }
        Ok(owner)
    }

    /// Apply the configured time constraint to the current worker.
    pub fn enter(&mut self) -> Result<(), Error> {
        use mach2::thread_policy::*;
        if !self.active {
            // SAFETY: the native record matches the flavor and count and the
            // current worker still owns the acquired thread right.
            let status = unsafe {
                thread_policy_set(
                    self.thread,
                    THREAD_TIME_CONSTRAINT_POLICY,
                    (&mut self.policy as *mut thread_time_constraint_policy_data_t).cast(),
                    THREAD_TIME_CONSTRAINT_POLICY_COUNT,
                )
            };
            super::check_os_status(status)?;
            self.active = true;
        }
        Ok(())
    }

    /// Return to ordinary scheduling. The caller may reapply its own QoS.
    pub fn leave(&mut self) -> Result<(), Error> {
        use mach2::thread_policy::*;
        if self.active {
            // SAFETY: the standard-policy flavor takes a zero-word argument.
            let status = unsafe {
                thread_policy_set(
                    self.thread,
                    THREAD_STANDARD_POLICY,
                    std::ptr::null_mut(),
                    THREAD_STANDARD_POLICY_COUNT,
                )
            };
            super::check_os_status(status)?;
            self.active = false;
        }
        Ok(())
    }

    fn is_ordinary(&self) -> Result<bool, Error> {
        use mach2::thread_policy::*;
        let mut policy = self.policy;
        let mut count = THREAD_TIME_CONSTRAINT_POLICY_COUNT;
        let mut default = 0;
        // SAFETY: the native getter writes into initialized storage for this
        // flavor, count and status flag.
        let status = unsafe {
            thread_policy_get(
                self.thread,
                THREAD_TIME_CONSTRAINT_POLICY,
                (&mut policy as *mut thread_time_constraint_policy_data_t).cast(),
                &mut count,
                &mut default,
            )
        };
        super::check_os_status(status)?;
        Ok(default != 0)
    }
}

impl Drop for WorkerTimeConstraint {
    fn drop(&mut self) {
        let _ = self.leave();
        // SAFETY: release exactly the owned current-thread send right.
        unsafe {
            mach2::mach_port::mach_port_deallocate(mach2::traps::mach_task_self(), self.thread);
        }
    }
}

/// Real-time-safe Mach kernel semaphore for waking auxiliary audio workers.
///
/// Construct and drop on control. `signal` and `signal_all` issue a single
/// non-blocking Mach trap with zero allocation and zero user-space locks,
/// making them safe to invoke from CoreAudio callbacks when workers are parked.
pub struct WorkerSemaphore {
    sem: mach2::mach_types::semaphore_t,
}

// SAFETY: Mach semaphore port names are process-wide kernel objects safe to
// signal and wait on concurrently from any thread in the owning task.
unsafe impl Send for WorkerSemaphore {}
unsafe impl Sync for WorkerSemaphore {}

mod mach_semaphore_ffi {
    use mach2::{
        clock_types::mach_timespec_t,
        kern_return::kern_return_t,
        mach_types::{semaphore_t, task_t},
        sync_policy::sync_policy_t,
    };

    // Match Apple's `<mach/semaphore.h>` and `<mach/task.h>` ABI directly:
    // `mach2` declares `semaphore_*` with `*mut semaphore_t` instead
    // of by-value `semaphore_t`.
    extern "C" {
        pub(super) fn semaphore_create(
            task: task_t,
            semaphore: *mut semaphore_t,
            policy: sync_policy_t,
            value: std::ffi::c_int,
        ) -> kern_return_t;
        pub(super) fn semaphore_signal(semaphore: semaphore_t) -> kern_return_t;
        pub(super) fn semaphore_signal_all(semaphore: semaphore_t) -> kern_return_t;
        pub(super) fn semaphore_wait(semaphore: semaphore_t) -> kern_return_t;
        pub(super) fn semaphore_timedwait(
            semaphore: semaphore_t,
            wait_time: mach_timespec_t,
        ) -> kern_return_t;
        pub(super) fn semaphore_destroy(task: task_t, semaphore: semaphore_t) -> kern_return_t;
    }
}

impl WorkerSemaphore {
    /// Allocate a new Mach FIFO semaphore initialized to zero count.
    pub fn new() -> Result<Self, Error> {
        use mach2::{
            kern_return::KERN_SUCCESS, mach_types::semaphore_t, port::MACH_PORT_NULL,
            sync_policy::SYNC_POLICY_FIFO, traps::mach_task_self,
        };
        let mut sem: semaphore_t = MACH_PORT_NULL;
        // SAFETY: `mach_task_self()` identifies the current task and `sem` is valid out-storage.
        let status = unsafe {
            mach_semaphore_ffi::semaphore_create(mach_task_self(), &mut sem, SYNC_POLICY_FIFO, 0)
        };
        if status != KERN_SUCCESS || sem == MACH_PORT_NULL {
            return Err(Error::with_message(
                ErrorKind::BackendError,
                format!("mach semaphore_create failed (kern_return={status})"),
            ));
        }
        Ok(Self { sem })
    }

    /// Wake one waiting worker thread (RT-safe Mach trap).
    #[inline]
    pub fn signal(&self) {
        // SAFETY: `self.sem` is a live kernel semaphore owned until `Drop`.
        let _ = unsafe { mach_semaphore_ffi::semaphore_signal(self.sem) };
    }

    /// Wake all currently parked worker threads (RT-safe Mach trap).
    #[inline]
    pub fn signal_all(&self) {
        // SAFETY: `self.sem` is a live kernel semaphore owned until `Drop`.
        let _ = unsafe { mach_semaphore_ffi::semaphore_signal_all(self.sem) };
    }

    /// Block the calling worker thread until signaled.
    #[inline]
    pub fn wait(&self) {
        // SAFETY: `self.sem` is a live kernel semaphore owned until `Drop`.
        let _ = unsafe { mach_semaphore_ffi::semaphore_wait(self.sem) };
    }

    /// Block the calling worker thread until signaled or `timeout` elapses.
    /// Returns `true` if signaled (or interrupted), `false` if the timeout expired.
    #[inline]
    pub fn wait_timeout(&self, timeout: std::time::Duration) -> bool {
        use mach2::{clock_types::mach_timespec_t, kern_return::KERN_OPERATION_TIMED_OUT};
        let wait_time = mach_timespec_t {
            tv_sec: u32::try_from(timeout.as_secs()).unwrap_or(u32::MAX),
            tv_nsec: timeout.subsec_nanos() as i32,
        };
        // SAFETY: `self.sem` is a live kernel semaphore owned until `Drop`.
        let status = unsafe { mach_semaphore_ffi::semaphore_timedwait(self.sem, wait_time) };
        status != KERN_OPERATION_TIMED_OUT
    }
}

impl Drop for WorkerSemaphore {
    fn drop(&mut self) {
        // SAFETY: destroy the owned Mach semaphore exactly once.
        unsafe {
            let _ = mach_semaphore_ffi::semaphore_destroy(mach2::traps::mach_task_self(), self.sem);
        }
    }
}

/// Pages this process has read back from disk or swap since it started.
/// Call on control: the query takes a kernel lock.
pub fn process_page_ins() -> Option<u32> {
    use mach2::task_info::{task_events_info, TASK_EVENTS_INFO, TASK_EVENTS_INFO_COUNT};
    let mut info = task_events_info::default();
    let mut count = TASK_EVENTS_INFO_COUNT;
    // SAFETY: the storage and count match the requested flavor.
    let status = unsafe {
        mach2::task::task_info(
            mach2::traps::mach_task_self(),
            TASK_EVENTS_INFO,
            (&mut info as *mut task_events_info).cast(),
            &mut count,
        )
    };
    (status == mach2::kern_return::KERN_SUCCESS && count >= 2).then_some(info.pageins as u32)
}

/// CPU time the calling thread has used, in nanoseconds.
/// Bounded and free of allocation, but enters the kernel.
pub fn thread_cpu_time_ns() -> Option<u64> {
    extern "C" {
        fn clock_gettime_nsec_np(clock: u32) -> u64;
    }
    /// `CLOCK_THREAD_CPUTIME_ID` in `<time.h>`.
    const THREAD_CPU_TIME: u32 = 16;
    // SAFETY: the call takes a clock ID by value and touches no caller memory.
    let time = unsafe { clock_gettime_nsec_np(THREAD_CPU_TIME) };
    // Zero is the documented error result.
    (time != 0).then_some(time)
}

/// The scheduling group of a device's I/O thread.
///
/// Worker threads that finish work for one device cycle join it, so macOS
/// schedules them together with the callback that waits for them. Acquire on
/// control and share it with the workers.
#[derive(Clone)]
pub struct WorkerWorkgroup(Arc<RetainedWorkgroup>);

struct RetainedWorkgroup(std::ptr::NonNull<std::ffi::c_void>);

// SAFETY: `os_workgroup_t` is a reference-counted system object. Apple
// documents joining and leaving it from any number of threads.
unsafe impl Send for RetainedWorkgroup {}
unsafe impl Sync for RetainedWorkgroup {}

impl Drop for RetainedWorkgroup {
    fn drop(&mut self) {
        // SAFETY: release exactly the reference returned by the device query.
        unsafe { workgroup_ffi::os_release(self.0.as_ptr()) };
    }
}

mod workgroup_ffi {
    use std::ffi::{c_int, c_void};

    /// Match `os_workgroup_join_token_opaque_s` in `<os/workgroup_base.h>`.
    #[repr(C)]
    pub(super) struct JoinToken {
        pub(super) sig: u32,
        pub(super) opaque: [u8; 36],
    }

    // Exported by libSystem since macOS 11.
    extern "C" {
        pub(super) fn os_workgroup_join(group: *mut c_void, token: *mut JoinToken) -> c_int;
        pub(super) fn os_workgroup_leave(group: *mut c_void, token: *mut JoinToken);
        pub(super) fn os_release(object: *mut c_void);
    }
}

impl Device {
    /// Scheduling group of this device's I/O thread. A device without one
    /// refuses. Call on control.
    pub fn worker_workgroup(&self) -> Result<WorkerWorkgroup, Error> {
        use objc2_core_audio::{
            kAudioDevicePropertyIOThreadOSWorkgroup, AudioObjectGetPropertyData,
        };
        let address = AudioObjectPropertyAddress {
            mSelector: kAudioDevicePropertyIOThreadOSWorkgroup,
            mScope: kAudioObjectPropertyScopeGlobal,
            mElement: kAudioObjectPropertyElementMain,
        };
        let mut group: *mut std::ffi::c_void = std::ptr::null_mut();
        let mut size = std::mem::size_of_val(&group) as u32;
        // SAFETY: the property returns one retained object pointer, and the
        // storage and size match it.
        let status = unsafe {
            AudioObjectGetPropertyData(
                self.audio_device_id,
                std::ptr::NonNull::from(&address),
                0,
                std::ptr::null(),
                std::ptr::NonNull::from(&mut size),
                std::ptr::NonNull::from(&mut group).cast(),
            )
        };
        check_os_status(status)?;
        std::ptr::NonNull::new(group)
            .filter(|_| size as usize == std::mem::size_of_val(&group))
            .map(|group| WorkerWorkgroup(Arc::new(RetainedWorkgroup(group))))
            .ok_or_else(|| {
                Error::with_message(ErrorKind::UnsupportedOperation, "device has no workgroup")
            })
    }
}

/// Current-thread membership in a [`WorkerWorkgroup`].
///
/// Join after entering a [`WorkerTimeConstraint`] and leave before giving it up.
pub struct WorkerWorkgroupMembership {
    group: WorkerWorkgroup,
    token: Box<std::cell::UnsafeCell<workgroup_ffi::JoinToken>>,
    joined: bool,
    _current_thread_only: std::marker::PhantomData<*mut ()>,
}

impl WorkerWorkgroupMembership {
    /// Prepare the current thread's membership without joining.
    pub fn for_current_thread(group: WorkerWorkgroup) -> Self {
        Self {
            group,
            token: Box::new(std::cell::UnsafeCell::new(workgroup_ffi::JoinToken {
                sig: 0,
                opaque: [0; 36],
            })),
            joined: false,
            _current_thread_only: std::marker::PhantomData,
        }
    }

    /// Join the group. A cancelled group, such as one of a removed device, refuses.
    pub fn join(&mut self) -> Result<(), Error> {
        if !self.joined {
            // SAFETY: the group is retained and the boxed token stays at one
            // address until this thread leaves.
            let status = unsafe {
                workgroup_ffi::os_workgroup_join((self.group.0).0.as_ptr(), self.token.get())
            };
            if status != 0 {
                return Err(Error::with_message(
                    ErrorKind::BackendError,
                    format!("os_workgroup_join failed ({status})"),
                ));
            }
            self.joined = true;
        }
        Ok(())
    }

    /// Leave the group.
    pub fn leave(&mut self) {
        if self.joined {
            // SAFETY: this non-Send owner joined on this thread with this token.
            unsafe {
                workgroup_ffi::os_workgroup_leave((self.group.0).0.as_ptr(), self.token.get())
            };
            self.joined = false;
        }
    }
}

impl Drop for WorkerWorkgroupMembership {
    fn drop(&mut self) {
        self.leave();
    }
}

#[cfg(test)]
mod worker_time_constraint_regression {
    use super::{WorkerSemaphore, WorkerTimeConstraint, WorkerWorkgroupMembership};
    use std::{
        sync::Arc,
        time::{Duration, Instant},
    };

    #[test]
    fn worker_semaphore_signals_and_times_out() {
        let sem = Arc::new(WorkerSemaphore::new().unwrap());
        assert!(!sem.wait_timeout(Duration::from_millis(2)));
        sem.signal();
        assert!(sem.wait_timeout(Duration::from_millis(50)));

        let worker_sem = Arc::clone(&sem);
        let handle = std::thread::spawn(move || {
            let start = Instant::now();
            assert!(worker_sem.wait_timeout(Duration::from_secs(2)));
            start.elapsed()
        });
        std::thread::sleep(Duration::from_millis(5));
        let signal_at = Instant::now();
        sem.signal_all();
        let waited = handle.join().unwrap();
        assert!(waited >= Duration::from_millis(4));
        assert!(signal_at.elapsed() < Duration::from_millis(250));
    }

    #[test]
    fn current_thread_repeatedly_enters_and_releases_time_constraint() {
        let period = Duration::from_nanos(5_804_988);
        let computation = Duration::from_micros(300);
        let constraint = Duration::from_millis(4);
        let mut worker =
            WorkerTimeConstraint::for_current_thread(period, computation, constraint).unwrap();
        assert!(worker.is_ordinary().unwrap());
        for _ in 0..2 {
            worker.enter().unwrap();
            assert!(!worker.is_ordinary().unwrap());
            assert!(
                WorkerTimeConstraint::for_current_thread(period, computation, constraint).is_err()
            );
            worker.leave().unwrap();
            assert!(worker.is_ordinary().unwrap());
        }
    }

    #[test]
    fn page_ins_never_go_back() {
        let before = super::process_page_ins().unwrap();
        assert!(super::process_page_ins().unwrap() >= before);
    }

    #[test]
    fn thread_cpu_time_counts_work_and_not_sleep() {
        let elapsed = |from: u64| super::thread_cpu_time_ns().unwrap() - from;
        let start = super::thread_cpu_time_ns().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(elapsed(start) < 10_000_000);
        let start = super::thread_cpu_time_ns().unwrap();
        let wall = std::time::Instant::now();
        while elapsed(start) < 2_000_000 {}
        assert!(wall.elapsed().as_nanos() >= 1_900_000);
    }

    /// Needs an output device but opens no stream.
    #[test]
    #[ignore]
    fn constrained_workers_join_and_leave_the_device_workgroup() {
        let group = super::default_output_device()
            .expect("output device")
            .worker_workgroup()
            .unwrap();
        let workers = [(); 3].map(|()| {
            let group = group.clone();
            std::thread::spawn(move || {
                let period = Duration::from_micros(2_900);
                let mut constraint = WorkerTimeConstraint::for_current_thread(
                    period,
                    Duration::from_millis(1),
                    Duration::from_millis(2),
                )
                .unwrap();
                let mut membership = WorkerWorkgroupMembership::for_current_thread(group);
                for _ in 0..3 {
                    constraint.enter().unwrap();
                    membership.join().unwrap();
                    membership.join().unwrap();
                    membership.leave();
                    constraint.leave().unwrap();
                }
            })
        });
        for worker in workers {
            worker.join().unwrap();
        }
    }
}
