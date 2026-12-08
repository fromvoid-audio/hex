//! Receipt custody, runtime session pruning, bounded helper copy, and
//! handoff preparation for [`super::UpdateSupervisorHandle`].

use super::*;

/// Number of newest session directories retained under `.hex-update-runtime/`.
#[cfg(unix)]
pub(super) const RETAINED_RUNTIME_SESSIONS: usize = 16;

/// Upper bound when scanning unpruned `.hex-update-runtime/` directories.
#[cfg(unix)]
const MAX_SCAN_RUNTIME_SESSIONS: usize = 4096;

#[cfg(unix)]
fn is_valid_session_dir_name(name: &str) -> bool {
    name.len() == 32
        && name
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

/// Prune stale helper session directories in `.hex-update-runtime/`, retaining
/// the `retain` newest valid directories owned by `uid`.
#[cfg(unix)]
pub(super) fn prune_runtime_sessions(root: &Path, uid: u32, retain: usize) {
    use std::os::unix::fs::MetadataExt;
    if plain_path(root).is_err() {
        return;
    }
    let Ok(root_meta) = fs::symlink_metadata(root) else {
        return;
    };
    if !root_meta.is_dir()
        || root_meta.file_type().is_symlink()
        || root_meta.uid() != uid
        || root_meta.mode() & 0o7777 != 0o700
    {
        return;
    }
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let mut sessions: Vec<(std::time::SystemTime, String, PathBuf)> = Vec::new();
    for entry in entries.take(MAX_SCAN_RUNTIME_SESSIONS).flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !is_valid_session_dir_name(name) {
            continue;
        }
        let session = entry.path();
        let Ok(metadata) = fs::symlink_metadata(&session) else {
            continue;
        };
        if !metadata.is_dir()
            || metadata.file_type().is_symlink()
            || metadata.uid() != uid
            || metadata.mode() & 0o7777 != 0o700
        {
            continue;
        }
        let stamp = fs::symlink_metadata(session.join("result.json"))
            .ok()
            .and_then(|meta| meta.modified().ok())
            .or_else(|| metadata.modified().ok())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        sessions.push((stamp, name.to_owned(), session));
    }
    if sessions.len() <= retain {
        return;
    }
    sessions.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    for (_, _, stale) in sessions.into_iter().skip(retain) {
        let _ = fs::remove_dir_all(stale);
    }
}

/// Surface the newest bounded helper result and prune stale runtime sessions
/// beyond [`RETAINED_RUNTIME_SESSIONS`] so results are never missed after 256 runs.
#[cfg(unix)]
pub(super) fn last_result(target: &Path) -> Option<(&'static str, bool)> {
    use std::os::unix::fs::MetadataExt;
    let root = target.parent()?.join(".hex-update-runtime");
    plain_path(&root).ok()?;
    let root_meta = fs::symlink_metadata(&root).ok()?;
    let target_meta = fs::symlink_metadata(target).ok()?;
    if root_meta.file_type().is_symlink()
        || !root_meta.is_dir()
        || root_meta.mode() & 0o7777 != 0o700
        || target_meta.file_type().is_symlink()
        || root_meta.uid() != target_meta.uid()
    {
        return None;
    }
    let mut newest = None;
    let mut valid_dirs = 0usize;
    for entry in fs::read_dir(&root)
        .ok()?
        .take(MAX_SCAN_RUNTIME_SESSIONS)
        .flatten()
    {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !is_valid_session_dir_name(name) {
            continue;
        }
        let session = entry.path();
        let metadata = match fs::symlink_metadata(&session) {
            Ok(value) => value,
            Err(_) => continue,
        };
        if !metadata.is_dir()
            || metadata.file_type().is_symlink()
            || metadata.uid() != root_meta.uid()
            || metadata.mode() & 0o7777 != 0o700
        {
            continue;
        }
        valid_dirs += 1;
        let path = session.join("result.json");
        let Ok((file, metadata)) = open_regular_nofollow(&path) else {
            continue;
        };
        if metadata.uid() != root_meta.uid() || metadata.len() > 4096 {
            continue;
        }
        let Ok(modified) = metadata.modified() else {
            continue;
        };
        let mut bytes = Vec::new();
        if file.take(4097).read_to_end(&mut bytes).is_err() {
            continue;
        }
        if bytes.len() > 4096 {
            continue;
        }
        #[derive(serde::Deserialize)]
        struct UpdateResultReceipt {
            version: Option<u64>,
            status: Option<String>,
        }
        let Ok(result) = serde_json::from_slice::<UpdateResultReceipt>(&bytes) else {
            continue;
        };
        if result.version != Some(1) {
            continue;
        }
        let value = match result.status.as_deref() {
            Some("installed") => ("update installed", false),
            Some("restart_requested") => ("update installed · restart requested", false),
            Some("installed_restart_failed") => {
                ("update installed · restart failed · reopen hex", true)
            }
            Some("installed_followup_failed") => (
                "update installed · receipt failed · inspect before retry",
                true,
            ),
            Some("publication_uncertain") => {
                ("update outcome uncertain · inspect before retry", true)
            }
            Some("refused") => ("update failed · select it again to retry", true),
            _ => continue,
        };
        if newest.as_ref().is_none_or(
            |(previous, prev_name, _): &(std::time::SystemTime, String, _)| {
                (modified, name) > (*previous, prev_name.as_str())
            },
        ) {
            newest = Some((modified, name.to_owned(), value));
        }
    }
    if valid_dirs > RETAINED_RUNTIME_SESSIONS {
        prune_runtime_sessions(&root, root_meta.uid(), RETAINED_RUNTIME_SESSIONS);
    }
    newest.map(|(_, _, result)| result)
}

#[cfg(not(unix))]
pub(super) fn last_result(_target: &Path) -> Option<(&'static str, bool)> {
    None
}

#[cfg(unix)]
pub(super) fn private_directory(path: &Path, uid: u32) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    match fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir()
        || metadata.file_type().is_symlink()
        || metadata.uid() != uid
        || metadata.mode() & 0o7777 != 0o700
    {
        return Err(invalid("update custody is not private"));
    }
    Ok(())
}

pub(super) fn plain_path(path: &Path) -> io::Result<()> {
    if !path.is_absolute() {
        return Err(invalid("update path is not absolute"));
    }
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component);
        if fs::symlink_metadata(&current)?.file_type().is_symlink() {
            return Err(invalid("update path contains a link"));
        }
    }
    Ok(())
}

#[cfg(unix)]
pub(super) fn copy_bundle(source: &Path, target: &Path) -> io::Result<()> {
    copy_bundle_bounded(source, target, &mut 0, &mut 0, 0)
}

#[cfg(unix)]
fn copy_bundle_bounded(
    source: &Path,
    target: &Path,
    members: &mut usize,
    bytes: &mut u64,
    depth: usize,
) -> io::Result<()> {
    *members = members
        .checked_add(1)
        .ok_or_else(|| invalid("update helper is too large"))?;
    if *members > 1024 || depth > 16 {
        return Err(invalid("update helper is too large"));
    }
    let metadata = fs::symlink_metadata(source)?;
    if metadata.file_type().is_symlink() {
        return Err(invalid("update helper contains a link"));
    }
    if metadata.is_dir() {
        fs::create_dir(target)?;
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            copy_bundle_bounded(
                &entry.path(),
                &target.join(entry.file_name()),
                members,
                bytes,
                depth + 1,
            )?;
        }
    } else if metadata.is_file() && metadata.len() <= MAX_HELPER_FILE {
        let (mut input, input_meta) = open_regular_nofollow(source)?;
        if input_meta.len() > MAX_HELPER_FILE {
            return Err(invalid("update helper file is too large"));
        }
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(target)?;
        let remaining = MAX_HELPER_FILE.saturating_sub(*bytes);
        let copied = io::copy(
            &mut Read::by_ref(&mut input).take(remaining + 1),
            &mut output,
        )?;
        *bytes = bytes
            .checked_add(copied)
            .ok_or_else(|| invalid("update helper is too large"))?;
        if copied > MAX_HELPER_FILE || *bytes > 128 * 1024 * 1024 {
            return Err(invalid("update helper file is too large"));
        }
        output.set_permissions(input_meta.permissions())?;
    } else {
        return Err(invalid("invalid update helper member"));
    }
    Ok(())
}

#[cfg(unix)]
pub(super) fn run_checked(
    command: &mut Command,
    timeout: Duration,
    stop: &AtomicBool,
) -> io::Result<()> {
    use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
    use std::os::fd::AsFd;

    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut stdout = child.stdout.take();
    let deadline = Instant::now() + timeout;
    let mut eof_slice = Duration::from_millis(1);
    let mut drain = [0u8; 256];
    loop {
        if stop.load(Ordering::Acquire) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "update preparation cancelled by shutdown",
            ));
        }
        if let Some(status) = child.try_wait()? {
            return if status.success() {
                Ok(())
            } else {
                Err(invalid("update helper signature refused"))
            };
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "update helper verification timed out",
            ));
        }
        if let Some(pipe) = stdout.as_mut() {
            let slice_ms = remaining
                .min(Duration::from_millis(20))
                .as_millis()
                .clamp(1, u16::MAX as u128) as u16;
            let mut fds = [PollFd::new(pipe.as_fd(), PollFlags::POLLIN)];
            match poll(&mut fds, PollTimeout::from(slice_ms)) {
                Ok(0) | Err(nix::errno::Errno::EINTR) => {}
                Ok(_) => {
                    let revents = fds[0].revents().unwrap_or(PollFlags::empty());
                    if revents.contains(PollFlags::POLLIN) {
                        match pipe.read(&mut drain) {
                            Ok(0) => stdout = None,
                            Ok(_) => {}
                            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                            Err(_) => stdout = None,
                        }
                    } else if revents.intersects(PollFlags::POLLHUP | PollFlags::POLLERR) {
                        stdout = None;
                    }
                }
                Err(_) => stdout = None,
            }
        } else {
            // Child closed stdout before exiting (or brief exit/reap race):
            // wait via poll timeout without sleeping or busy-spinning.
            let slice_ms = remaining
                .min(eof_slice)
                .as_millis()
                .clamp(1, u16::MAX as u128) as u16;
            let _ = poll(&mut [], PollTimeout::from(slice_ms));
            eof_slice = (eof_slice * 2).min(Duration::from_millis(20));
        }
    }
}

#[cfg(unix)]
pub(super) fn current_uid() -> u32 {
    nix::unistd::geteuid().as_raw()
}

pub(super) fn receipt_paths(target: &Path) -> io::Result<(PathBuf, PathBuf)> {
    let parent = target
        .parent()
        .ok_or_else(|| invalid("invalid update target"))?;
    Ok((
        parent.join(".hex-pending-update/hex.app/Contents/Resources/test-build.json"),
        target.join("Contents/Resources/test-build.json"),
    ))
}

fn open_regular_nofollow(path: &Path) -> io::Result<(File, fs::Metadata)> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(invalid("update file is not a regular file"));
    }
    Ok((file, metadata))
}

pub(super) fn receipt_digest(receipt: &Path) -> io::Result<String> {
    plain_path(receipt)?;
    let (file, metadata) = open_regular_nofollow(receipt)?;
    if metadata.len() > MAX_RECEIPT {
        return Err(invalid("invalid pending update receipt"));
    }
    let mut bytes = Vec::new();
    file.take(MAX_RECEIPT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_RECEIPT {
        return Err(invalid("pending update receipt is too large"));
    }
    Ok(Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

#[cfg(unix)]
pub(super) fn selected_receipt(target: &Path) -> io::Result<String> {
    receipt_digest(&receipt_paths(target)?.0)
}

pub(super) fn select_available_receipt(target: &Path) -> io::Result<String> {
    let (pending, installed) = receipt_paths(target)?;
    let selected = receipt_digest(&pending)?;
    if selected == receipt_digest(&installed)? {
        return Err(invalid("selected update is already installed"));
    }
    Ok(selected)
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct ReceiptFingerprint {
    len: u64,
    modified: std::time::SystemTime,
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
}

fn receipt_fingerprint(path: &Path) -> io::Result<ReceiptFingerprint> {
    plain_path(path)?;
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() > MAX_RECEIPT {
        return Err(invalid("invalid update receipt"));
    }
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    Ok(ReceiptFingerprint {
        len: metadata.len(),
        modified: metadata.modified()?,
        #[cfg(unix)]
        device: metadata.dev(),
        #[cfg(unix)]
        inode: metadata.ino(),
    })
}

pub(super) fn cached_availability(
    target: &Path,
    cache: &mut Option<((ReceiptFingerprint, ReceiptFingerprint), bool)>,
) -> io::Result<bool> {
    let (pending, installed) = receipt_paths(target)?;
    let fingerprints = (
        receipt_fingerprint(&pending)?,
        receipt_fingerprint(&installed)?,
    );
    if let Some((old, available)) = cache
        && *old == fingerprints
    {
        return Ok(*available);
    }
    let available = receipt_digest(&pending)? != receipt_digest(&installed)?;
    *cache = Some((fingerprints, available));
    Ok(available)
}

#[cfg(all(test, unix))]
pub(in super::super) fn prepare(
    target: &Path,
    action: Action,
    selected: &str,
) -> io::Result<Prepared> {
    prepare_with_stop(target, action, selected, &AtomicBool::new(false))
}

#[cfg(unix)]
pub(super) fn prepare_with_stop(
    target: &Path,
    action: Action,
    selected: &str,
    stop: &AtomicBool,
) -> io::Result<Prepared> {
    use std::os::unix::fs::MetadataExt;
    if stop.load(Ordering::Acquire) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "update preparation cancelled by shutdown",
        ));
    }
    plain_path(target)?;
    if target
        .file_name()
        .is_none_or(|name| !name.eq_ignore_ascii_case("hex.app"))
    {
        return Err(invalid("invalid update target"));
    }
    let parent = target
        .parent()
        .ok_or_else(|| invalid("invalid update target"))?;
    let lock = parent.join(".hex-test-build.lock");
    plain_path(&lock)?;
    if !fs::symlink_metadata(&lock)?.is_file() {
        return Err(invalid("installed app has no update custody"));
    }
    if selected_receipt(target)? != selected {
        return Err(invalid("pending update selection changed"));
    }

    // The installed app holds the cooperative lock while this copy is made.
    // The signed copy is independently verified before any of its code runs.
    let source = target.join("Contents/Helpers/hex-update.app");
    plain_path(&source)?;
    let uid = current_uid();
    let root = parent.join(".hex-update-runtime");
    private_directory(&root, uid)?;
    prune_runtime_sessions(&root, uid, RETAINED_RUNTIME_SESSIONS.saturating_sub(1));
    let mut random = [0_u8; 16];
    File::open("/dev/urandom")?.read_exact(&mut random)?;
    let session = root.join(
        random
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>(),
    );
    // A random name is unique, not permission to reuse an existing directory.
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(&session)?;
    if fs::symlink_metadata(&session)?.uid() != uid {
        return Err(invalid("update session owner differs"));
    }
    let bundle = session.join("hex-update.app");
    copy_bundle(&source, &bundle)?;
    let config: serde_json::Value =
        serde_json::from_str(include_str!("../../../../scripts/hex-test-build.json"))
            .map_err(|_| invalid("invalid update signing configuration"))?;
    let signing = config
        .get("signing")
        .ok_or_else(|| invalid("missing update signing configuration"))?;
    let certificate = signing
        .get("certificate_sha1")
        .and_then(|value| value.as_str())
        .filter(|value| value.len() == 40 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .ok_or_else(|| invalid("invalid update signing certificate"))?;
    let team = signing
        .get("team_identifier")
        .and_then(|value| value.as_str())
        .filter(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_alphanumeric()))
        .ok_or_else(|| invalid("invalid update signing team"))?;
    let requirement = format!(
        "=identifier \"org.portalsurfer.hex.update\" and anchor apple generic and certificate leaf[subject.OU] = \"{team}\" and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf = H\"{certificate}\""
    );
    run_checked(
        Command::new("/usr/bin/codesign")
            .args(["--verify", "--strict", "--test-requirement", &requirement])
            .arg(&bundle),
        Duration::from_secs(30),
        stop,
    )?;
    use std::os::unix::process::CommandExt;
    let mut command = Command::new(bundle.join("Contents/MacOS/hex-update"));
    command
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = command.spawn()?;
    let Some(mut input) = child.stdin.take() else {
        cancel_child_group(&mut child);
        return Err(invalid("update helper input unavailable"));
    };
    let Some(output) = child.stdout.take() else {
        cancel_child_group(&mut child);
        return Err(invalid("update helper output unavailable"));
    };
    let request = serde_json::json!({"parent_pid": std::process::id(), "target": target,
        "selected_receipt": selected, "action": match action { Action::Install => "install", Action::Restart => "restart" }});
    if let Err(error) = writeln!(input, "{request}").and_then(|()| input.flush()) {
        cancel_child_group(&mut child);
        return Err(error);
    }
    let (sender, receiver) = mpsc::sync_channel(1);
    let reader = std::thread::Builder::new()
        .name("hex-update-ready".into())
        .spawn(move || {
            let mut line = Vec::new();
            let result = BufReader::new(output)
                .take(128)
                .read_until(b'\n', &mut line)
                .map(|_| line);
            let _ = sender.send(result);
        });
    if let Err(error) = reader {
        cancel_child_group(&mut child);
        return Err(error);
    }
    let deadline = Instant::now() + Duration::from_secs(180);
    loop {
        if stop.load(Ordering::Acquire) {
            drop(input);
            cancel_child_group(&mut child);
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "update preparation cancelled by shutdown",
            ));
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            drop(input);
            cancel_child_group(&mut child);
            return Err(invalid("update helper did not become ready"));
        };
        const HELPER_WAIT_POLL_SLICE: Duration = Duration::from_millis(50);
        match receiver.recv_timeout(remaining.min(HELPER_WAIT_POLL_SLICE)) {
            Ok(Ok(line)) if line == READY => {
                return Ok(Prepared {
                    child: Some(child),
                    input: Some(input),
                });
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            _ => {
                drop(input);
                cancel_child_group(&mut child);
                return Err(invalid("update helper did not become ready"));
            }
        }
    }
}

#[cfg(not(unix))]
pub(super) fn prepare_with_stop(
    _target: &Path,
    _action: Action,
    _selected: &str,
    _stop: &AtomicBool,
) -> io::Result<Prepared> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "local update handoff requires macos",
    ))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    struct TestDir(PathBuf);
    impl TestDir {
        fn new(tag: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "hex-desktop-prepare-{tag}-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn open_regular_nofollow_rejects_symlinks_and_directories() {
        let dir = TestDir::new("nofollow");
        let real = dir.0.join("real.json");
        fs::write(&real, b"{}").unwrap();
        let link = dir.0.join("link.json");
        symlink(&real, &link).unwrap();

        assert!(open_regular_nofollow(&link).is_err());
        assert!(open_regular_nofollow(&dir.0).is_err());
        assert!(receipt_digest(&link).is_err());
        assert!(receipt_fingerprint(&link).is_err());
        let (_file, meta) = open_regular_nofollow(&real).unwrap();
        assert!(meta.is_file());
    }

    #[test]
    fn copy_bundle_preserves_permissions_on_fd_and_rejects_symlinks() {
        let dir = TestDir::new("copy_bundle");
        let src = dir.0.join("src");
        fs::create_dir(&src).unwrap();
        let tool = src.join("tool");
        fs::write(&tool, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();

        let dst = dir.0.join("dst");
        copy_bundle(&src, &dst).unwrap();
        assert_eq!(
            fs::metadata(dst.join("tool")).unwrap().permissions().mode() & 0o777,
            0o755
        );

        let linked_src = dir.0.join("linked_src");
        fs::create_dir(&linked_src).unwrap();
        symlink(&tool, linked_src.join("tool_link")).unwrap();
        assert!(copy_bundle(&linked_src, &dir.0.join("linked_dst")).is_err());
    }

    #[test]
    fn last_result_rejects_symlink_target_and_tie_breaks_equal_mtimes_by_name() {
        let dir = TestDir::new("last_result");
        let canonical = fs::canonicalize(&dir.0).unwrap();
        let target = canonical.join("Hex.app");
        fs::create_dir(&target).unwrap();
        let link_target = canonical.join("HexLink.app");
        symlink(&target, &link_target).unwrap();

        let runtime = canonical.join(".hex-update-runtime");
        fs::create_dir(&runtime).unwrap();
        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700)).unwrap();

        let a = runtime.join("00000000000000000000000000000001");
        let b = runtime.join("00000000000000000000000000000002");
        for session in [&a, &b] {
            fs::create_dir(session).unwrap();
            fs::set_permissions(session, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let a_res = a.join("result.json");
        let b_res = b.join("result.json");
        fs::write(&a_res, br#"{"version":1,"status":"refused"}"#).unwrap();
        fs::write(&b_res, br#"{"version":1,"status":"installed"}"#).unwrap();
        let same_time = fs::metadata(&a_res).unwrap().modified().unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&b_res)
            .unwrap()
            .set_modified(same_time)
            .unwrap();

        // Symlinked target is rejected.
        assert_eq!(last_result(&link_target), None);
        // Equal mtimes deterministically select the lexicographically higher session name.
        assert_eq!(last_result(&target), Some(("update installed", false)));
    }
}
