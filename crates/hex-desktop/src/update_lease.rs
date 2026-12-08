//! Shared lifetime custody for installer-owned development bundles.
//!
//! The installer creates `.hex-test-build.lock` before first publication and
//! never removes it. The desktop holds a shared lock from before any worker
//! starts until shutdown; publication uses the existing exclusive lock. A
//! missing receipt in an owned location refuses rather than bypassing custody.
//! Read-only distribution bundles without this installer lock remain separate.
//! This cooperative boundary cannot stop the OS mapping code before `main`.

use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read};
use std::path::Path;

const MAX_RECEIPT_BYTES: u64 = 8 * 1024 * 1024;

// Unlock the shared open-file description explicitly before closing it. A
// transient descriptor duplicate (for example during process creation) must
// not extend this process's custody beyond the lifetime of its lease.
pub(super) struct UpdateLease {
    file: File,
    sole_instance: bool,
}

impl UpdateLease {
    /// Whether this process was the sole holder of `.hex-test-build.lock` at
    /// acquisition time (no other Hex instance held the shared custody lock).
    pub(super) fn is_sole_instance(&self) -> bool {
        self.sole_instance
    }
}

#[cfg(test)]
impl UpdateLease {
    pub(super) fn acquire_lock_file_for_test(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        let sole_instance = acquire_shared_detecting_sole(&file)?;
        Ok(Self {
            file,
            sole_instance,
        })
    }
}

const SHARED_DOWNGRADE_RETRY_BUDGET: std::time::Duration = std::time::Duration::from_millis(50);
const SHARED_DOWNGRADE_RETRY_MIN: std::time::Duration = std::time::Duration::from_millis(1);
const SHARED_DOWNGRADE_RETRY_MAX: std::time::Duration = std::time::Duration::from_millis(16);

/// Acquire a shared lock on `file`, returning `true` if no other process held
/// any lock on it (verified by taking a transient non-blocking exclusive lock
/// and downgrading to shared on the same open file description).
///
/// Retries brief `WouldBlock` errors on `try_lock_shared` with bounded
/// exponential backoff so a concurrently launching instance hitting another
/// instance's brief `LOCK_EX -> LOCK_SH` downgrade window acquires the shared
/// lease instead of failing startup, while a genuinely held installer exclusive
/// lock still fails closed.
fn acquire_shared_detecting_sole(file: &File) -> io::Result<bool> {
    if fs2::FileExt::try_lock_exclusive(file).is_ok() {
        fs2::FileExt::try_lock_shared(file)?;
        return Ok(true);
    }
    let deadline = std::time::Instant::now() + SHARED_DOWNGRADE_RETRY_BUDGET;
    let mut backoff = SHARED_DOWNGRADE_RETRY_MIN;
    loop {
        match fs2::FileExt::try_lock_shared(file) {
            Ok(()) => return Ok(false),
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                let Some(remaining) = deadline.checked_duration_since(std::time::Instant::now())
                else {
                    return Err(error);
                };
                if remaining.is_zero() {
                    return Err(error);
                }
                std::thread::sleep(backoff.min(remaining));
                backoff = backoff.saturating_mul(2).min(SHARED_DOWNGRADE_RETRY_MAX);
            }
            Err(error) => return Err(error),
        }
    }
}

impl Drop for UpdateLease {
    fn drop(&mut self) {
        let _ = fs2::FileExt::unlock(&self.file);
    }
}

pub(super) fn acquire_for_current_executable() -> Result<Option<UpdateLease>, String> {
    let executable = std::env::current_exe()
        .map_err(|error| format!("could not identify executable for update custody: {error}"))?;
    acquire_for_reported_executable(&executable, crate::desktop_diagnostic_build_identity())
        .map_err(|error| {
            format!("could not acquire update custody; retry after the update finishes: {error}")
        })
}

fn acquire_for_reported_executable(
    executable: &Path,
    build: &str,
) -> io::Result<Option<UpdateLease>> {
    // macOS can report an invocation symlink. Resolve before deciding whether
    // this is a bundle; an unavailable or removed executable fails closed.
    acquire_for_executable(&fs::canonicalize(executable)?, build)
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, message)
}

fn acquire_for_executable(executable: &Path, build: &str) -> io::Result<Option<UpdateLease>> {
    if executable.file_name().is_none_or(|name| name != "hex") {
        return Ok(None);
    }
    let Some(macos) = executable.parent() else {
        return Ok(None);
    };
    let Some(contents) = macos.parent() else {
        return Ok(None);
    };
    let Some(bundle) = contents.parent() else {
        return Ok(None);
    };
    if macos.file_name().is_none_or(|name| name != "MacOS")
        || contents.file_name().is_none_or(|name| name != "Contents")
    {
        return Ok(None);
    }
    let Some(parent) = bundle.parent() else {
        return Err(invalid("invalid bundle path"));
    };
    if parent
        .file_name()
        .is_some_and(|name| name == ".hex-install")
    {
        return Err(invalid("temporary installer custody cannot run"));
    }
    let path = parent.join(".hex-test-build.lock");
    let receipt = contents.join("Resources/test-build.json");
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            // An installer-owned app never loses its permanent lock. This also
            // refuses an old executable mapped from temporary previous custody.
            return match fs::symlink_metadata(&receipt) {
                Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
                Err(error) => Err(error),
                Ok(_) => Err(invalid("test bundle has no permanent installer lock")),
            };
        }
        Err(error) => return Err(error),
    };
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(invalid("invalid update lock"));
    }
    let mut lock_options = OpenOptions::new();
    lock_options.read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        lock_options.custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK);
    }
    let file = match lock_options.open(&path) {
        Ok(file) => file,
        #[cfg(unix)]
        Err(error) if error.raw_os_error() == Some(nix::libc::ELOOP) => {
            return Err(invalid("invalid update lock"));
        }
        Err(error) => return Err(error),
    };
    let opened = file.metadata()?;
    if !opened.is_file() {
        return Err(invalid("invalid update lock"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let after = fs::symlink_metadata(&path)?;
        if !after.is_file()
            || after.file_type().is_symlink()
            || (metadata.dev(), metadata.ino()) != (opened.dev(), opened.ino())
            || (opened.dev(), opened.ino()) != (after.dev(), after.ino())
        {
            return Err(invalid("update lock changed"));
        }
    }
    let sole_instance = acquire_shared_detecting_sole(&file)?;
    let lease = UpdateLease {
        file,
        sole_instance,
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let locked = lease.file.metadata()?;
        let current = fs::symlink_metadata(&path)?;
        if !current.is_file()
            || current.file_type().is_symlink()
            || (locked.dev(), locked.ino()) != (current.dev(), current.ino())
        {
            return Err(invalid("update lock changed after acquisition"));
        }
    }
    if bundle
        .file_name()
        .and_then(|name| name.to_str())
        .is_none_or(|name| !name.eq_ignore_ascii_case("hex.app"))
    {
        return Err(invalid("development bundle was moved"));
    }
    let mut receipt_options = OpenOptions::new();
    receipt_options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        receipt_options.custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK);
    }
    let receipt_file = match receipt_options.open(&receipt) {
        Ok(file) => file,
        #[cfg(unix)]
        Err(error) if error.raw_os_error() == Some(nix::libc::ELOOP) => {
            return Err(invalid("invalid test build receipt"));
        }
        Err(error) => return Err(error),
    };
    let metadata = receipt_file.metadata()?;
    if !metadata.is_file() || metadata.len() > MAX_RECEIPT_BYTES {
        return Err(invalid("invalid test build receipt"));
    }
    let mut bytes = Vec::new();
    receipt_file
        .take(MAX_RECEIPT_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_RECEIPT_BYTES {
        return Err(invalid("test build receipt is too large"));
    }
    #[derive(serde::Deserialize)]
    struct TestBuildReceipt {
        schema: Option<u64>,
        profile: Option<String>,
        source: Option<String>,
        source_sha256: Option<String>,
        app_path: Option<String>,
    }
    let receipt: TestBuildReceipt =
        serde_json::from_slice(&bytes).map_err(|_| invalid("invalid test build receipt"))?;
    let Some((_, provenance)) = build.rsplit_once(" source=") else {
        return Err(invalid("running build provenance is unavailable"));
    };
    let mut fields = provenance.split(':');
    let (Some(source), Some(tree), Some("clean"), None) =
        (fields.next(), fields.next(), fields.next(), fields.next())
    else {
        return Err(invalid("running build provenance is unavailable"));
    };
    let installed_bundle = receipt
        .app_path
        .as_deref()
        .and_then(|path| fs::canonicalize(path).ok());
    let actual_bundle = fs::canonicalize(bundle)?;
    if receipt.schema != Some(2)
        || receipt.profile.as_deref() != Some("release")
        || source.len() != 40
        || tree.len() != 64
        || !source.bytes().all(|b| b.is_ascii_hexdigit())
        || !tree.bytes().all(|b| b.is_ascii_hexdigit())
        || receipt.source.as_deref() != Some(source)
        || receipt.source_sha256.as_deref() != Some(tree)
        || installed_bundle.as_deref() != Some(actual_bundle.as_path())
    {
        return Err(invalid(
            "running build does not match the installed test bundle",
        ));
    }
    Ok(Some(lease))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_temp::TestTempDir;

    const SOURCE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const TREE: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    struct Fixture(TestTempDir);
    impl Fixture {
        fn new() -> Self {
            Self(TestTempDir::new("hex-update-lease"))
        }
        fn executable(&self) -> std::path::PathBuf {
            let bundle = self.0.join("hex.app");
            let contents = bundle.join("Contents");
            fs::create_dir_all(contents.join("MacOS")).unwrap();
            fs::create_dir_all(contents.join("Resources")).unwrap();
            fs::write(
                contents.join("Resources/test-build.json"),
                serde_json::json!({"schema":2,"profile":"release","source":SOURCE,"source_sha256":TREE,"app_path":bundle})
                    .to_string(),
            )
            .unwrap();
            fs::write(self.0.join(".hex-test-build.lock"), b"").unwrap();
            let executable = contents.join("MacOS/hex");
            fs::write(&executable, b"fixture").unwrap();
            executable
        }
        fn build() -> String {
            format!("0.1 source={SOURCE}:{TREE}:clean")
        }
    }

    #[test]
    fn running_bundles_hold_shared_custody_until_all_instances_exit() {
        let fixture = Fixture::new();
        let executable = fixture.executable();
        let first = acquire_for_executable(&executable, &Fixture::build())
            .unwrap()
            .unwrap();
        assert!(first.is_sole_instance());
        let second = acquire_for_executable(&executable, &Fixture::build())
            .unwrap()
            .unwrap();
        assert!(!second.is_sole_instance());
        let installer = OpenOptions::new()
            .read(true)
            .write(true)
            .open(fixture.0.join(".hex-test-build.lock"))
            .unwrap();
        assert!(fs2::FileExt::try_lock_exclusive(&installer).is_err());
        drop(first);
        assert!(fs2::FileExt::try_lock_exclusive(&installer).is_err());
        drop(second);
        fs2::FileExt::try_lock_exclusive(&installer).unwrap();
        assert!(acquire_for_executable(&executable, &Fixture::build()).is_err());
        fs2::FileExt::unlock(&installer).unwrap();
        assert!(
            acquire_for_executable(&executable, &Fixture::build())
                .unwrap()
                .is_some()
        );
    }

    #[cfg(unix)]
    #[test]
    fn dropped_lease_releases_custody_even_if_its_descriptor_was_duplicated() {
        let fixture = Fixture::new();
        let executable = fixture.executable();
        let lease = acquire_for_executable(&executable, &Fixture::build())
            .unwrap()
            .unwrap();
        let second = acquire_for_executable(&executable, &Fixture::build())
            .unwrap()
            .unwrap();
        let inherited = lease.file.try_clone().unwrap();
        let installer = OpenOptions::new()
            .read(true)
            .write(true)
            .open(fixture.0.join(".hex-test-build.lock"))
            .unwrap();
        assert!(fs2::FileExt::try_lock_exclusive(&installer).is_err());
        drop(lease);
        assert!(fs2::FileExt::try_lock_exclusive(&installer).is_err());
        drop(second);
        fs2::FileExt::try_lock_exclusive(&installer).unwrap();
        drop(inherited);
    }

    #[cfg(unix)]
    #[test]
    fn dropped_lease_releases_custody_while_child_holds_duplicate() {
        use nix::spawn::{PosixSpawnAttr, PosixSpawnFileActions, posix_spawn};
        use nix::sys::signal::{Signal, kill};
        use nix::sys::wait::{WaitPidFlag, WaitStatus, waitpid};
        use std::os::fd::AsRawFd;

        let fixture = Fixture::new();
        let executable = fixture.executable();
        let lease = acquire_for_executable(&executable, &Fixture::build())
            .unwrap()
            .unwrap();
        let installer = OpenOptions::new()
            .read(true)
            .write(true)
            .open(fixture.0.join(".hex-test-build.lock"))
            .unwrap();
        let mut actions = PosixSpawnFileActions::init().unwrap();
        actions.add_dup2(lease.file.as_raw_fd(), 198).unwrap();
        let attributes = PosixSpawnAttr::init().unwrap();
        let child = posix_spawn(
            c"/bin/sleep",
            &actions,
            &attributes,
            &[c"sleep", c"5"],
            &[] as &[&std::ffi::CStr],
        )
        .unwrap();
        let held_while_live = fs2::FileExt::try_lock_exclusive(&installer).is_err();
        drop(lease);
        let released_while_child_lives = fs2::FileExt::try_lock_exclusive(&installer);
        let child_alive = matches!(
            waitpid(child, Some(WaitPidFlag::WNOHANG)),
            Ok(WaitStatus::StillAlive)
        );
        let _ = kill(child, Signal::SIGKILL);
        let _ = waitpid(child, None);
        assert!(held_while_live);
        assert!(child_alive);
        assert!(
            released_while_child_lives.is_ok(),
            "child duplicate prolonged custody"
        );
    }

    #[cfg(unix)]
    #[test]
    fn helper_process_does_not_inherit_shared_custody() {
        let fixture = Fixture::new();
        let executable = fixture.executable();
        let lease = acquire_for_executable(&executable, &Fixture::build())
            .unwrap()
            .unwrap();
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("5")
            .spawn()
            .unwrap();
        drop(lease);
        let installer = OpenOptions::new()
            .read(true)
            .write(true)
            .open(fixture.0.join(".hex-test-build.lock"))
            .unwrap();
        let result = fs2::FileExt::try_lock_exclusive(&installer);
        let _ = child.kill();
        let _ = child.wait();
        assert!(result.is_ok(), "spawned helper retained shared custody");
    }

    #[test]
    fn missing_or_changed_receipt_never_bypasses_installer_custody() {
        let fixture = Fixture::new();
        let executable = fixture.executable();
        let changed_source = format!("0.1 source={}:{}:clean", "c".repeat(40), TREE);
        assert!(acquire_for_executable(&executable, &changed_source).is_err());
        fs::remove_file(fixture.0.join("hex.app/Contents/Resources/test-build.json")).unwrap();
        assert!(acquire_for_executable(&executable, &Fixture::build()).is_err());
        fs::remove_file(fixture.0.join(".hex-test-build.lock")).unwrap();
        assert!(
            acquire_for_executable(&executable, &Fixture::build())
                .unwrap()
                .is_none()
        );
        assert!(
            acquire_for_executable(&fixture.0.join("hex-desktop"), &Fixture::build())
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn non_test_bundle_without_custody_does_not_create_a_lock() {
        let fixture = Fixture::new();
        let executable = fixture.executable();
        fs::remove_file(fixture.0.join("hex.app/Contents/Resources/test-build.json")).unwrap();
        fs::remove_file(fixture.0.join(".hex-test-build.lock")).unwrap();
        assert!(
            acquire_for_reported_executable(&executable, &Fixture::build())
                .unwrap()
                .is_none()
        );
        assert!(!fixture.0.join(".hex-test-build.lock").exists());
    }

    #[test]
    fn copied_test_bundle_without_installer_lock_refuses() {
        let fixture = Fixture::new();
        let executable = fixture.executable();
        fs::remove_file(fixture.0.join(".hex-test-build.lock")).unwrap();
        assert!(acquire_for_executable(&executable, &Fixture::build()).is_err());
    }

    #[test]
    fn executable_mapped_from_temporary_installer_custody_refuses() {
        let fixture = Fixture::new();
        let executable = fixture.executable();
        let workspace = fixture.0.join(".hex-install");
        fs::create_dir(&workspace).unwrap();
        fs::rename(fixture.0.join("hex.app"), workspace.join("previous.app")).unwrap();
        fs::remove_file(workspace.join("previous.app/Contents/Resources/test-build.json")).unwrap();
        assert!(
            acquire_for_executable(
                &workspace.join("previous.app/Contents/MacOS/hex"),
                &Fixture::build()
            )
            .is_err()
        );
        assert!(!executable.exists());
    }

    #[cfg(unix)]
    #[test]
    fn executable_symlink_alias_cannot_bypass_bundle_custody() {
        use std::os::unix::fs::symlink;
        let fixture = Fixture::new();
        let executable = fixture.executable();
        let alias = fixture.0.join("hex-alias");
        symlink(&executable, &alias).unwrap();
        let lease = acquire_for_reported_executable(&alias, &Fixture::build())
            .unwrap()
            .unwrap();
        let installer = OpenOptions::new()
            .read(true)
            .write(true)
            .open(fixture.0.join(".hex-test-build.lock"))
            .unwrap();
        assert!(fs2::FileExt::try_lock_exclusive(&installer).is_err());
        drop(lease);
        fs2::FileExt::try_lock_exclusive(&installer).unwrap();
        fs::remove_file(executable).unwrap();
        assert!(acquire_for_reported_executable(&alias, &Fixture::build()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn linked_lock_refuses_without_touching_its_target() {
        use std::os::unix::fs::symlink;
        let fixture = Fixture::new();
        let executable = fixture.executable();
        let unrelated = fixture.0.join("user-file");
        fs::write(&unrelated, b"preserve").unwrap();
        fs::remove_file(fixture.0.join(".hex-test-build.lock")).unwrap();
        symlink(&unrelated, fixture.0.join(".hex-test-build.lock")).unwrap();
        assert!(acquire_for_executable(&executable, &Fixture::build()).is_err());
        assert_eq!(fs::read(unrelated).unwrap(), b"preserve");
    }

    #[cfg(unix)]
    #[test]
    fn linked_receipt_refuses_without_following() {
        use std::os::unix::fs::symlink;
        let fixture = Fixture::new();
        let executable = fixture.executable();
        let receipt_path = fixture.0.join("hex.app/Contents/Resources/test-build.json");
        let moved = fixture.0.join("moved-receipt.json");
        fs::rename(&receipt_path, &moved).unwrap();
        symlink(&moved, &receipt_path).unwrap();
        assert!(acquire_for_executable(&executable, &Fixture::build()).is_err());
    }

    #[test]
    fn shared_lease_retries_brief_downgrade_window_and_still_refuses_held_exclusive_lock() {
        let fixture = Fixture::new();
        let lock_path = fixture.0.join(".hex-test-build.lock");
        fs::write(&lock_path, b"").unwrap();

        // 1. A peer holds LOCK_EX briefly and downgrades to LOCK_SH within the retry budget:
        //    the concurrently launching second instance succeeds with sole_instance == false.
        let holder = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&lock_path)
            .unwrap();
        fs2::FileExt::try_lock_exclusive(&holder).unwrap();

        let (tx, rx) = std::sync::mpsc::channel();
        let downgrade_thread = std::thread::spawn(move || {
            let _ = rx.recv();
            std::thread::sleep(std::time::Duration::from_millis(5));
            fs2::FileExt::try_lock_shared(&holder).unwrap();
            holder
        });

        let _ = tx.send(());
        let lease = UpdateLease::acquire_lock_file_for_test(&lock_path).unwrap();
        assert!(!lease.is_sole_instance());
        drop(lease);
        let holder = downgrade_thread.join().unwrap();
        fs2::FileExt::unlock(&holder).unwrap();

        // 2. A genuinely held exclusive update lock (not downgraded) still refuses with WouldBlock.
        fs2::FileExt::try_lock_exclusive(&holder).unwrap();
        let err = UpdateLease::acquire_lock_file_for_test(&lock_path)
            .err()
            .expect("held exclusive lock must refuse shared lease acquisition");
        assert_eq!(err.kind(), ErrorKind::WouldBlock);
        fs2::FileExt::unlock(&holder).unwrap();
    }
}
