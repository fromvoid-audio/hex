//! Explicit recovery and media relinking, prepared before canonical adoption.
use super::*;

mod checkpoint;
mod checkpoint_worker;
mod gate;
mod open;
mod parallel_verify;
mod save_image;
mod slots;
#[cfg(test)]
mod tests;

pub(super) use checkpoint::{CompletedCheckpoint, RecoveryContext, RecoveryTracker};
pub use checkpoint::{RecoveryFailure, RecoveryRestart};
#[cfg(test)]
pub(super) use gate::install_checkpoint_gate;
#[cfg(feature = "recovery-checkpoint-test-support")]
pub use gate::{HeldCheckpoint, hold_next_checkpoint};
pub(super) use open::{
    OpenCandidate, OpenChanges, OpenSourceOptions, absolute_document_path,
    open_source_with_file_backing, prepare_project_with_file_backing, read_source,
};
#[cfg(test)]
pub(super) use open::{open_source_with_limits, prepare_project};
#[cfg(test)]
pub(super) use save_image::SaveImage;
use save_image::checkpoint_path;
pub(super) use save_image::{PreparedCheckpoint, project_for_save};
#[cfg(test)]
pub(crate) use slots::untitled_recovery_path_from;
#[cfg(target_os = "macos")]
pub(crate) use slots::user_home_directory;
pub use slots::{
    LeftoverRecovery, ProjectSource, claim_untitled_recovery_slot, kept_journal, leftover_recovery,
    untitled_leftovers, untitled_recovery_path,
};
