//! Test-only bounded checkpoint hold and synchronization gate helpers.
#[cfg(any(test, feature = "recovery-checkpoint-test-support"))]
use super::checkpoint;
#[cfg(any(test, feature = "recovery-checkpoint-test-support"))]
use std::path::PathBuf;

/// A test-only, bounded hold of one private recovery checkpoint.
#[cfg(feature = "recovery-checkpoint-test-support")]
pub struct HeldCheckpoint {
    path: PathBuf,
    entered: std::sync::mpsc::Receiver<()>,
    has_entered: bool,
    release: Option<std::sync::mpsc::SyncSender<()>>,
}

#[cfg(feature = "recovery-checkpoint-test-support")]
static HELD_CHECKPOINT_PATHS: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

/// How long a checkpoint waits to be let go. A `HeldCheckpoint` ends its hold
/// as soon as it is dropped, so only a hung test reaches this bound. It must
/// outlast a slow test, which would otherwise lose its hold halfway.
#[cfg(any(test, feature = "recovery-checkpoint-test-support"))]
pub(super) fn hold_bound(path: &std::path::Path) -> std::time::Duration {
    #[cfg(feature = "recovery-checkpoint-test-support")]
    if HELD_CHECKPOINT_PATHS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .any(|held| held == path)
    {
        return std::time::Duration::from_secs(30);
    }
    let _ = path;
    if cfg!(feature = "recovery-checkpoint-test-support") {
        std::time::Duration::from_secs(2)
    } else {
        std::time::Duration::from_millis(500)
    }
}

#[cfg(feature = "recovery-checkpoint-test-support")]
impl HeldCheckpoint {
    pub fn try_entered(&mut self) -> Result<(), std::sync::mpsc::TryRecvError> {
        self.entered.try_recv()?;
        self.has_entered = true;
        Ok(())
    }

    /// A disconnected receiver means the bounded hold timed out or was removed.
    pub fn release(mut self) -> Result<(), std::sync::mpsc::TrySendError<()>> {
        if !self.has_entered {
            return Err(std::sync::mpsc::TrySendError::Disconnected(()));
        }
        match self.release.take() {
            Some(release) => release.try_send(()),
            None => Err(std::sync::mpsc::TrySendError::Disconnected(())),
        }
    }
}

#[cfg(feature = "recovery-checkpoint-test-support")]
impl Drop for HeldCheckpoint {
    fn drop(&mut self) {
        let mut paths = HELD_CHECKPOINT_PATHS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut gates = checkpoint::CHECKPOINT_GATE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        gates.retain(|(path, _, _)| path != &self.path);
        paths.retain(|path| path != &self.path);
    }
}

/// Register one uniquely scoped checkpoint hold; no default build exposes it.
#[cfg(feature = "recovery-checkpoint-test-support")]
pub fn hold_next_checkpoint(path: PathBuf) -> Result<HeldCheckpoint, &'static str> {
    let mut paths = HELD_CHECKPOINT_PATHS
        .lock()
        .map_err(|_| "checkpoint test paths unavailable")?;
    let mut gates = checkpoint::CHECKPOINT_GATE
        .lock()
        .map_err(|_| "checkpoint test gates unavailable")?;
    if paths.len() >= 8
        || gates.len() >= 8
        || paths.contains(&path)
        || gates.iter().any(|(existing, _, _)| existing == &path)
    {
        return Err("checkpoint test gate capacity or path conflict");
    }
    let (entered_tx, entered) = std::sync::mpsc::sync_channel(1);
    let (release, release_rx) = std::sync::mpsc::sync_channel(1);
    gates.push((path.clone(), entered_tx, release_rx));
    paths.push(path.clone());
    Ok(HeldCheckpoint {
        path,
        entered,
        has_entered: false,
        release: Some(release),
    })
}

#[cfg(test)]
pub(in crate::service) fn install_checkpoint_gate(
    path: PathBuf,
    entered: std::sync::mpsc::SyncSender<()>,
    release: std::sync::mpsc::Receiver<()>,
) {
    checkpoint::CHECKPOINT_GATE
        .lock()
        .unwrap()
        .push((path, entered, release));
}
