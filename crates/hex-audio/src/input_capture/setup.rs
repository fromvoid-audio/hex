//! Control-side setup workers for physical audio input recording and paused
//! software input monitoring.
//!
//! Device enumeration, stream opening, take directory creation, and coordinated
//! take worker launch all stay inside `hex-audio` behind tracked thread handles
//! with explicit cancellation and bounded shutdown.

use super::{
    CoordinatedJob, InputCapture, InputConfig, MonitorCapture, MonitorStream,
    spawn_coordinated_take, spawn_coordinated_take_gated,
};
use crate::{
    input_devices::{InputDeviceId, input_devices_on_control},
    sample_recording::Reader,
};
use std::{
    io,
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{
            AtomicBool,
            Ordering::{Acquire, Release},
        },
        mpsc::{self, Receiver, TryRecvError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Result of preparing a coordinated physical-input Arrangement take off the UI thread.
pub struct PreparedTake {
    pub job: CoordinatedJob,
    pub monitor: Option<Box<MonitorStream>>,
}

/// Owned setup worker handle for preparing a coordinated physical-input take.
pub struct TakeSetupJob {
    cancel: Arc<AtomicBool>,
    result: Receiver<Result<PreparedTake, String>>,
    exited: Arc<(Mutex<bool>, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

impl TakeSetupJob {
    /// Request asynchronous cancellation of input setup. Never blocks.
    pub fn cancel(&self) {
        self.cancel.store(true, Release);
    }

    pub fn is_canceled(&self) -> bool {
        self.cancel.load(Acquire)
    }

    /// Non-blocking poll for setup completion. Reaps the worker thread once complete.
    pub fn try_recv(&mut self) -> Result<Result<PreparedTake, String>, TryRecvError> {
        let received = self.result.try_recv();
        if !matches!(received, Err(TryRecvError::Empty)) {
            let _ = join_bounded(&mut self.handle, &self.exited, Duration::from_millis(50));
        }
        received
    }

    /// Cancel setup and join the worker thread within `timeout`.
    pub fn shutdown(&mut self, timeout: Duration) -> bool {
        self.cancel();
        join_bounded(&mut self.handle, &self.exited, timeout)
    }

    #[cfg(any(test, feature = "worker-test-support"))]
    pub fn from_test_parts(
        cancel: Arc<AtomicBool>,
        result: Receiver<Result<PreparedTake, String>>,
    ) -> Self {
        Self {
            cancel,
            result,
            exited: Arc::new((Mutex::new(true), Condvar::new())),
            handle: None,
        }
    }
}

impl Drop for TakeSetupJob {
    fn drop(&mut self) {
        self.cancel();
        if self.handle.as_ref().is_some_and(JoinHandle::is_finished)
            && let Some(handle) = self.handle.take()
        {
            let _ = handle.join();
        }
    }
}

/// Spawn the off-UI worker that resolves the requested audio input device, opens
/// capture (+ optional software monitor stream), ensures the take storage root
/// exists, and launches the coordinated take job.
pub fn spawn_selected_take_setup(
    reader: Reader,
    rate: u32,
    resolve_root: impl FnOnce() -> Result<PathBuf, String> + Send + 'static,
    selected: Option<InputDeviceId>,
    software_monitor: bool,
) -> io::Result<TakeSetupJob> {
    let cancel = Arc::new(AtomicBool::new(false));
    let worker_cancel = Arc::clone(&cancel);
    let (sender, result) = mpsc::sync_channel(1);
    let exited = Arc::new((Mutex::new(false), Condvar::new()));
    let thread_exited = Arc::clone(&exited);
    let handle = thread::Builder::new()
        .name("hex-record-input-setup".into())
        .spawn(move || {
            let job = open_selected_take(
                reader,
                rate,
                resolve_root,
                &worker_cancel,
                selected,
                software_monitor,
            );
            let _ = sender.send(job);
            let (lock, cvar) = &*thread_exited;
            if let Ok(mut done) = lock.lock() {
                *done = true;
                cvar.notify_all();
            }
        })?;
    Ok(TakeSetupJob {
        cancel,
        result,
        exited,
        handle: Some(handle),
    })
}

/// Result of opening a paused-transport software input monitor stream off the UI thread.
pub struct PreparedMonitorInput {
    pub capture: MonitorCapture,
    pub stream: Box<MonitorStream>,
}

/// Owned setup worker handle for opening a stopped-transport software monitor input.
pub struct MonitorInputSetupJob {
    result: Receiver<Result<PreparedMonitorInput, String>>,
    exited: Arc<(Mutex<bool>, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

impl MonitorInputSetupJob {
    /// Non-blocking poll for monitor setup completion. Reaps the worker thread once complete.
    pub fn try_recv(&mut self) -> Result<Result<PreparedMonitorInput, String>, TryRecvError> {
        let received = self.result.try_recv();
        if !matches!(received, Err(TryRecvError::Empty)) {
            let _ = join_bounded(&mut self.handle, &self.exited, Duration::from_millis(50));
        }
        received
    }

    /// Wait up to `timeout` for the monitor setup worker to finish and join its thread.
    pub fn shutdown(&mut self, timeout: Duration) -> bool {
        join_bounded(&mut self.handle, &self.exited, timeout)
    }

    #[cfg(any(test, feature = "worker-test-support"))]
    pub fn from_test_receiver(result: Receiver<Result<PreparedMonitorInput, String>>) -> Self {
        Self {
            result,
            exited: Arc::new((Mutex::new(true), Condvar::new())),
            handle: None,
        }
    }
}

impl Drop for MonitorInputSetupJob {
    fn drop(&mut self) {
        if self.handle.as_ref().is_some_and(JoinHandle::is_finished)
            && let Some(handle) = self.handle.take()
        {
            let _ = handle.join();
        }
    }
}

/// Spawn the off-UI worker that opens the selected physical input device for
/// paused-transport software monitoring.
pub fn spawn_monitor_input_setup(
    rate: u32,
    selected: Option<InputDeviceId>,
) -> io::Result<MonitorInputSetupJob> {
    let (send, result) = mpsc::sync_channel(1);
    let exited = Arc::new((Mutex::new(false), Condvar::new()));
    let thread_exited = Arc::clone(&exited);
    let handle = thread::Builder::new()
        .name("hex-monitor-input-setup".into())
        .spawn(move || {
            let outcome = (|| {
                let (id, config) = selected_input_config(rate, selected.as_ref())?;
                let (capture, feed) = MonitorCapture::open_on_control(id, config)
                    .map_err(|error| error.to_string())?;
                let stream = MonitorStream::new_on_control(feed, rate)
                    .map_err(|_| "input and output sample rates differ".to_owned())?;
                Ok(PreparedMonitorInput {
                    capture,
                    stream: Box::new(stream),
                })
            })();
            let _ = send.try_send(outcome);
            let (lock, cvar) = &*thread_exited;
            if let Ok(mut done) = lock.lock() {
                *done = true;
                cvar.notify_all();
            }
        })?;
    Ok(MonitorInputSetupJob {
        result,
        exited,
        handle: Some(handle),
    })
}

fn selected_input_config(
    rate: u32,
    selected: Option<&InputDeviceId>,
) -> Result<(InputDeviceId, InputConfig), String> {
    let inputs = input_devices_on_control().map_err(|error| error.to_string())?;
    let device = inputs
        .resolve_requested(selected)
        .map_err(|error| error.to_string())?;
    let id = device.id.clone();
    let channels = [2, 1]
        .into_iter()
        .find(|channels| {
            device
                .formats
                .iter()
                .any(|format| format.supports_recording(rate, *channels))
        })
        .ok_or("selected audio input does not support f32 at the project sample rate")?;
    Ok((
        id,
        InputConfig {
            sample_rate: rate,
            channels,
        },
    ))
}

fn open_selected_take(
    reader: Reader,
    rate: u32,
    resolve_root: impl FnOnce() -> Result<PathBuf, String>,
    cancel: &AtomicBool,
    selected: Option<InputDeviceId>,
    software_monitor: bool,
) -> Result<PreparedTake, String> {
    let (id, config) = selected_input_config(rate, selected.as_ref())?;
    if cancel.load(Acquire) {
        return Err("audio recording canceled".into());
    }
    let (input, monitor) = if software_monitor {
        let (input, monitor) = InputCapture::open_with_monitor_on_control(id, config)
            .map_err(|error| error.to_string())?;
        let stream = MonitorStream::new_on_control(monitor, rate)
            .map_err(|_| "input and output sample rates differ".to_string())?;
        (input, Some(Box::new(stream)))
    } else {
        (
            InputCapture::open_on_control(id, config).map_err(|error| error.to_string())?,
            None,
        )
    };
    let root = resolve_root()?;
    std::fs::create_dir_all(&root).map_err(|error| error.to_string())?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| error.to_string())?
        .as_nanos();
    let path = root.join(format!("audio-take-{stamp}-{}.wav", std::process::id()));
    if cancel.load(Acquire) {
        return Err("audio recording canceled".into());
    }
    let job = if software_monitor {
        spawn_coordinated_take_gated(input, reader, path)
    } else {
        spawn_coordinated_take(input, reader, path)
    }
    .map_err(|error| error.to_string())?;
    if cancel.load(Acquire) {
        job.stop_on_control();
    }
    Ok(PreparedTake { job, monitor })
}

fn join_bounded(
    handle: &mut Option<JoinHandle<()>>,
    exited: &(Mutex<bool>, Condvar),
    timeout: Duration,
) -> bool {
    let Some(thread) = handle.as_ref() else {
        return true;
    };
    let deadline = Instant::now().checked_add(timeout);
    while !thread.is_finished() {
        let (lock, cvar) = exited;
        let Ok(done) = lock.lock() else {
            break;
        };
        if *done || thread.is_finished() {
            break;
        }
        let Some(remaining) = deadline.and_then(|d| d.checked_duration_since(Instant::now()))
        else {
            return false;
        };
        let _ = cvar.wait_timeout(done, remaining.min(Duration::from_millis(2)));
    }
    if let Some(thread) = handle.take() {
        let _ = thread.join();
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn take_setup_job_cancels_and_joins_cleanly() {
        let (tx, rx) = mpsc::sync_channel(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let exited = Arc::new((Mutex::new(false), Condvar::new()));
        let thread_exited = Arc::clone(&exited);
        let handle = thread::Builder::new()
            .name("hex-test-setup-cancel".into())
            .spawn(move || {
                while !worker_cancel.load(Acquire) {
                    thread::sleep(Duration::from_millis(1));
                }
                let _ = tx.send(Err("audio recording canceled".into()));
                let (lock, cvar) = &*thread_exited;
                if let Ok(mut done) = lock.lock() {
                    *done = true;
                    cvar.notify_all();
                }
            })
            .unwrap();
        let mut job = TakeSetupJob {
            cancel,
            result: rx,
            exited,
            handle: Some(handle),
        };
        assert!(!job.is_canceled());
        assert!(job.shutdown(Duration::from_millis(500)));
        assert!(job.is_canceled());
        assert!(matches!(
            job.try_recv(),
            Ok(Err(message)) if message == "audio recording canceled"
        ));
    }
}
