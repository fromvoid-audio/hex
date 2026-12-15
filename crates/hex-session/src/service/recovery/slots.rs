//! Recovery source selection, untitled slot claiming, and leftover journal discovery.
use std::io;
use std::path::{Path, PathBuf};

/// Explicit source selection. Recovery never adopts an overwrite association.
#[derive(Clone, Debug)]
pub enum ProjectSource {
    Saved(PathBuf),
    /// User-saved default project template; opens as a clean untitled project
    /// without adopting an overwrite association to the template file.
    Template(PathBuf),
    Journal(PathBuf),
    SavedJournal(PathBuf),
    PreviousSave(PathBuf),
    /// Recover the retained source checkpoint; recorded events remain an independent draft.
    /// This source never acquires the original saved document's overwrite association.
    AutomationDraft {
        path: PathBuf,
        limits: hex_storage::automation_draft::DraftReadLimits,
    },
}

#[cfg(target_os = "macos")]
pub(crate) fn user_home_directory() -> Option<PathBuf> {
    user_home_directory_from(std::env::var_os("HOME"), std::env::var_os("USERPROFILE"))
}

#[cfg(any(target_os = "macos", test))]
pub(super) fn user_home_directory_from(
    home: Option<std::ffi::OsString>,
    user_profile: Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    home.filter(|value| !value.is_empty())
        .or_else(|| {
            #[cfg(windows)]
            {
                user_profile.filter(|value| !value.is_empty())
            }
            #[cfg(not(windows))]
            {
                let _ = user_profile;
                None
            }
        })
        .map(PathBuf::from)
}

#[cfg(test)]
pub(crate) fn untitled_recovery_path_from(home: &Path) -> PathBuf {
    hex_preferences::app_support_dir_from(home)
        .join("recovery")
        .join("untitled.hex-journal")
}

/// Slot 0 of the native application's untitled recovery directory, shared by
/// development and review bundles; its parent anchors derived media folders.
/// Running instances each claim their own slot with
/// [`claim_untitled_recovery_slot`]. No fallback to another user's directory
/// when the current user's home directory is unavailable.
pub fn untitled_recovery_path() -> Result<PathBuf, String> {
    hex_preferences::app_support_dir()
        .map(|base| base.join("recovery").join("untitled.hex-journal"))
}

/// Claim this instance's own untitled recovery slot so concurrent hex
/// instances never checkpoint over each other's untitled work (Pulse #3948).
pub fn claim_untitled_recovery_slot() -> Result<hex_storage::UntitledSlotClaim, String> {
    let slot = untitled_recovery_path()?;
    let directory = slot.parent().ok_or("recovery directory is unavailable")?;
    claim_untitled_slot_in(directory)
}

/// Create a missing recovery directory (refusing a symbolic link or file in its
/// place, as checkpointing does) and claim an unowned slot inside it.
pub(super) fn claim_untitled_slot_in(
    directory: &Path,
) -> Result<hex_storage::UntitledSlotClaim, String> {
    match std::fs::symlink_metadata(directory) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            return Err("recovery directory must be a real directory".into());
        }
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            return Err(hex_storage::text::lowercase_outside_verbatim(
                &error.to_string(),
            ));
        }
        _ => {}
    }
    std::fs::create_dir_all(directory)
        .map_err(|error| hex_storage::text::lowercase_outside_verbatim(&error.to_string()))?;
    hex_storage::UntitledSlotClaim::claim(directory).map_err(|error| error.to_string())
}

/// A readable journal left by a session that ended without saving or discarding
/// it (Pulse #3990). Detection is read-only: nothing is adopted, written or
/// checkpointed, so declining leaves the slot to the copy-on-first-edit rule.
#[derive(Clone, Debug)]
pub struct LeftoverRecovery {
    /// Explicit recovery source for the existing open path.
    pub source: ProjectSource,
    pub journal: PathBuf,
    fingerprint: hex_storage::JournalFingerprint,
    /// Held while another ended instance's slot is offered (Pulse #4575), so
    /// no other launching instance adopts or offers it meanwhile.
    pub(super) foreign: Option<std::sync::Arc<hex_storage::UntitledSlotClaim>>,
}
impl LeftoverRecovery {
    /// False once anything rewrote the slot after detection, for example this
    /// session's own first checkpoint; recovering then would open the wrong work.
    pub fn unchanged(&self) -> bool {
        fingerprint(&self.journal).is_some_and(|current| current == self.fingerprint)
    }

    /// The source to open when the user chooses recover. This instance's own
    /// slot opens in place. A slot left by another ended instance is first set
    /// aside into kept copies (never deleted) and the kept copy is opened, so
    /// its work is not offered again; it stays reachable through
    /// `kept_journal` if opening fails.
    pub fn recover_source(&self) -> Result<ProjectSource, String> {
        if self.foreign.is_none() {
            self.require_unchanged()?;
            return Ok(self.source.clone());
        }
        self.discard().map(ProjectSource::Journal)
    }

    /// Explicit, confirmed discard: the journal moves into a kept-copies folder
    /// beside its slot and stops being offered. Nothing recoverable is deleted.
    /// Returns the kept copy, which `kept_journal` can open later.
    pub fn discard(&self) -> Result<PathBuf, String> {
        self.require_unchanged()?;
        let mut journal =
            hex_storage::Journal::open(self.journal.clone()).map_err(|e| e.to_string())?;
        self.require_unchanged()?;
        journal.set_aside().map_err(|error| error.to_string())
    }

    fn require_unchanged(&self) -> Result<(), String> {
        if self.unchanged() {
            Ok(())
        } else {
            Err("recovery journal changed since it was found".into())
        }
    }
}

/// Resolve a kept recovery copy picked by the user: a `.hex-journal` file, or a
/// kept-copies folder holding exactly one (its file may be a hidden dot-file).
pub fn kept_journal(picked: &Path) -> Result<ProjectSource, String> {
    let journal = if picked.is_dir() {
        let mut found = std::fs::read_dir(picked)
            .map_err(|error| error.to_string())?
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.is_file() && path.to_string_lossy().ends_with(".hex-journal"));
        match (found.next(), found.next()) {
            (Some(path), None) => path,
            _ => return Err("choose a kept copy folder holding one recovery journal".into()),
        }
    } else {
        picked.to_path_buf()
    };
    hex_storage::load_journal(&journal).map_err(|error| error.to_string())?;
    Ok(ProjectSource::Journal(journal))
}

fn fingerprint(path: &Path) -> Option<hex_storage::JournalFingerprint> {
    hex_storage::JournalFingerprint::observe(path)
        .ok()
        .flatten()
}

/// Find a readable leftover journal for the untitled slot (`document` None) or
/// beside a saved `document`. Missing, unreadable or unrecognized slots return
/// None: an unreadable journal stays with the existing failure/restart path.
pub fn leftover_recovery(untitled: &Path, document: Option<&Path>) -> Option<LeftoverRecovery> {
    let (journal, source) = match document {
        Some(document) => (
            hex_storage::journal_path(document).ok()?,
            ProjectSource::SavedJournal(document.to_path_buf()),
        ),
        None => (
            untitled.to_path_buf(),
            ProjectSource::Journal(untitled.to_path_buf()),
        ),
    };
    let before = fingerprint(&journal)?;
    hex_storage::load_journal(&journal).ok()?;
    (fingerprint(&journal)? == before).then_some(LeftoverRecovery {
        source,
        journal,
        fingerprint: before,
        foreign: None,
    })
}

/// Every readable untitled leftover a launch should offer (Pulse #4575): this
/// instance's own slot first, then each slot other ended instances left in the
/// same directory. Live-owned slots are never included; foreign leftovers stay
/// claimed by the returned offers until they are dropped. Unreadable foreign
/// journals are released untouched.
pub fn untitled_leftovers(own: &Path) -> Vec<LeftoverRecovery> {
    let mut found: Vec<_> = leftover_recovery(own, None).into_iter().collect();
    if let Some(directory) = own.parent() {
        found.extend(
            hex_storage::UntitledSlotClaim::claim_leftovers(directory, own)
                .into_iter()
                .filter_map(|claim| {
                    let mut leftover = leftover_recovery(claim.path(), None)?;
                    leftover.foreign = Some(std::sync::Arc::new(claim));
                    Some(leftover)
                }),
        );
    }
    found
}
