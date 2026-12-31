//! Open the entire interface on control. A native open request may succeed
//! well before the device becomes startable. A pending owner must not cause
//! an outgoing clip to be cut or a waiting scene to be published.
use super::*;
use std::sync::mpsc::TryRecvError;
use std::time::Instant;

pub struct PreparedSceneInput {
    pub input: PairCapture,
    /// One position per requested pair, in request order. Hardware-only
    /// destinations have no software endpoint.
    pub monitors: Vec<Option<Box<MonitorStream>>>,
}

impl PreparedSceneInput {
    pub(in crate::input_capture) fn prepare(
        input: PairCapture,
        feeds: Vec<InputMonitor>,
        pairs: &[(u16, bool)],
    ) -> Result<Self, String> {
        let mut monitors = Vec::with_capacity(pairs.len());
        let mut feeds = feeds.into_iter();
        for &(_, enabled) in pairs {
            let feed = feeds.next();
            monitors.push(if enabled {
                let stream = MonitorStream::new_on_control(
                    feed.ok_or("incomplete scene monitor set")?,
                    input.config.sample_rate,
                )
                .map_err(|_| "scene input monitor rate changed")?;
                Some(Box::new(stream))
            } else {
                None
            });
        }
        Ok(Self { input, monitors })
    }
}

/// Check the exact native channel layout on a background control thread.
pub fn check_scene_input(
    rate: u32,
    selected: Option<&InputDeviceId>,
    pairs: &[u16],
) -> Result<(InputDeviceId, InputConfig), String> {
    let devices = crate::input_devices::input_devices_on_control().map_err(|e| e.to_string())?;
    let device = devices
        .resolve_requested(selected)
        .map_err(|e| e.to_string())?;
    let config = PairCapture::configuration(&device.formats, rate, pairs)
        .ok_or("selected input cannot supply every armed stereo pair at this sample rate")?;
    Ok((device.id.clone(), config))
}

pub struct SceneInputSetup {
    cancel: Arc<AtomicBool>,
    result: Receiver<Result<PreparedSceneInput, String>>,
    handle: Option<JoinHandle<()>>,
    pending: Option<PreparedSceneInput>,
    started: Instant,
}

/// Each request contains a zero-based stereo pair and a software-monitor
/// selection. No stream is started until the scene writer releases it.
pub fn spawn_scene_input_setup(
    rate: u32,
    selected: Option<InputDeviceId>,
    pairs: &[(u16, bool)],
) -> std::io::Result<SceneInputSetup> {
    if !(1..=MAX_INPUT_PAIRS).contains(&pairs.len()) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "select up to four input pairs",
        ));
    }
    let pairs = pairs.to_vec();
    let (send, result) = mpsc::sync_channel(1);
    let cancel = Arc::new(AtomicBool::new(false));
    let cancelled = Arc::clone(&cancel);
    let handle = thread::Builder::new()
        .name("hex-scene-input-setup".into())
        .spawn(move || {
            let open = || {
                let indices: Vec<_> = pairs.iter().map(|p| p.0).collect();
                let (id, config) = check_scene_input(rate, selected.as_ref(), &indices)?;
                if cancelled.load(Acquire) {
                    return Err("scene recording cancelled".into());
                }
                let (input, feeds) =
                    PairCapture::open_on_control(id, config, &indices, pairs.iter().any(|p| p.1))
                        .map_err(|e| e.to_string())?;
                PreparedSceneInput::prepare(input, feeds, &pairs)
            };
            let prepared = open();
            if !cancelled.load(Acquire) {
                let _ = send.send(prepared);
            }
        })?;
    Ok(SceneInputSetup {
        cancel,
        result,
        handle: Some(handle),
        pending: None,
        started: Instant::now(),
    })
}

impl SceneInputSetup {
    #[cfg(any(test, feature = "worker-test-support"))]
    pub(in crate::input_capture) fn prepared(input: PreparedSceneInput) -> Self {
        Self {
            cancel: Arc::new(AtomicBool::new(false)),
            result: mpsc::sync_channel(1).1,
            handle: None,
            pending: Some(input),
            started: Instant::now(),
        }
    }

    /// Nonblocking. Empty includes a device waiting for its ready signal.
    pub fn try_recv(&mut self) -> Result<Result<PreparedSceneInput, String>, TryRecvError> {
        if self.started.elapsed() >= Duration::from_secs(8) {
            self.cancel.store(true, Release);
            self.pending = None;
            return Ok(Err("scene input timed out before it was ready".into()));
        }
        if self.pending.is_none() {
            let result = self.result.try_recv()?;
            let _ = crate::join_bounded(&mut self.handle, Duration::ZERO);
            match result {
                Ok(open) => self.pending = Some(open),
                Err(message) => return Ok(Err(message)),
            }
        }
        let Some(mut pending) = self.pending.take() else {
            return Err(TryRecvError::Disconnected);
        };
        match pending.input.phase() {
            InputPhase::Opening => {
                self.pending = Some(pending);
                Err(TryRecvError::Empty)
            }
            InputPhase::Ready if pending.input.failure().is_none() => Ok(Ok(pending)),
            _ => Ok(Err(pending
                .input
                .take_open_error_on_control()
                .unwrap_or_else(|| {
                    "scene input did not open or disconnected".into()
                }))),
        }
    }
}

impl Drop for SceneInputSetup {
    fn drop(&mut self) {
        self.cancel.store(true, Release);
        let _ = crate::join_bounded(&mut self.handle, Duration::ZERO);
    }
}
