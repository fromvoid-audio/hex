//! Dedicated installed CLAP sessions on the existing copied transport. Control
//! owns the joining handle. Only the worker touches the live session until join.
use super::*;
use hex_plugin_host::clap::InstalledClapEffect;
use std::sync::atomic::AtomicU8;

const CLOSED: u8 = 0;
const OPEN: u8 = 1;
const SHOW: u8 = 2;
const HIDE: u8 = 3;
const FAILED: u8 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClapEditorStatus {
    Closed,
    Open,
    Pending,
    Failed,
}

pub(super) struct Instance {
    pub(super) effect: InstalledClapEffect,
    editor: Arc<AtomicU8>,
    last_poll: Instant,
}

impl Instance {
    pub(super) fn pending(&self) -> bool {
        matches!(self.editor.load(Acquire), SHOW | HIDE)
    }

    pub(super) fn service_editor(&mut self) {
        let observed = self.editor.load(Acquire);
        let result = match observed {
            SHOW => self.effect.show_editor().map(|()| true),
            HIDE => self.effect.close_editor().map(|()| false),
            OPEN if self.last_poll.elapsed() >= Duration::from_millis(100) => {
                self.effect.poll_editor_visible()
            }
            _ => return,
        };
        self.last_poll = Instant::now();
        let next = match result {
            Ok(true) => OPEN,
            Ok(false) => CLOSED,
            Err(_) => FAILED,
        };
        // A close admitted during event polling wins over the older observation.
        let _ = self
            .editor
            .compare_exchange(observed, next, Release, Acquire);
    }
}

pub struct ClapWorker {
    pub(super) reaper: Reaper,
    editor: Arc<AtomicU8>,
}
impl ClapWorker {
    pub fn start(effect: InstalledClapEffect) -> Result<(Self, Callback), String> {
        let (control, callback, worker) = channel(effect.binding(), effect.quantum_frames())
            .map_err(|e| format!("clap channel refused: {e:?}"))?;
        let editor = Arc::new(AtomicU8::new(CLOSED));
        let instance = Instance {
            effect,
            editor: Arc::clone(&editor),
            last_poll: Instant::now(),
        };
        let reaper = spawn_processor(control, worker, Processor::Clap(Box::new(instance)))
            .map_err(|e| e.to_string())?;
        Ok((Self { reaper, editor }, callback))
    }
    #[cfg(test)]
    pub(crate) fn wait_for_test(&self, target: u64) {
        let deadline = Instant::now() + Duration::from_secs(1);
        while self.reaper.completed_blocks() < target {
            assert!(
                !self.is_revoked() && Instant::now() < deadline,
                "missing clap reply"
            );
            self.reaper
                .wait_for_blocks(target, deadline.saturating_duration_since(Instant::now()))
                .unwrap();
        }
    }

    pub fn owns_callback(&self, callback: &Callback) -> bool {
        callback.matches_control(&self.reaper.control)
    }
    pub fn is_revoked(&self) -> bool {
        self.reaper.control.is_revoked()
    }
    pub fn editor_status(&self) -> ClapEditorStatus {
        match self.editor.load(Acquire) {
            CLOSED => ClapEditorStatus::Closed,
            OPEN => ClapEditorStatus::Open,
            SHOW | HIDE => ClapEditorStatus::Pending,
            _ => ClapEditorStatus::Failed,
        }
    }
    /// One outstanding request. No second request can replace an admitted one.
    pub fn request_editor(&self, visible: bool) -> Result<(), Fault> {
        if self.is_revoked() {
            return Err(Fault::Revoked);
        }
        let current = self.editor.load(Acquire);
        if matches!(current, SHOW | HIDE) {
            return Err(Fault::Saturated);
        }
        if (visible && current == OPEN) || (!visible && current == CLOSED) {
            return Ok(());
        }
        self.editor
            .compare_exchange(current, if visible { SHOW } else { HIDE }, Release, Acquire)
            .map_err(|_| Fault::Saturated)?;
        self.reaper.wake_worker();
        Ok(())
    }
    /// Stop the queue first, then recover the original effect on control.
    pub fn finish(mut self) -> Result<hex_lattice_contract::NativeDeviceState, String> {
        self.reaper
            .join_on_control()
            .map_err(|e| format!("clap worker failed: {e:?}"))?;
        let Some(Processor::Clap(instance)) =
            self.reaper.worker.as_mut().and_then(|s| s.processor.take())
        else {
            return Err("clap worker lost its session".into());
        };
        instance.effect.finish()
    }
}
