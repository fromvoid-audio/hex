//! Control-side custody and one-shot authorization for the sealed update helper.
//!
//! Preparation is blocking and belongs on a control worker, never GPUI's event
//! loop or the audio callback. The helper receives a fixed request over a pipe;
//! readiness is not approval. Dropping an unapproved handle closes the pipe.

mod prepare;

use self::prepare::{
    cached_availability, last_result, prepare_with_stop, select_available_receipt,
};
use crate::managed_worker::ManagedWorker;
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
#[cfg(unix)]
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin};
#[cfg(unix)]
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

#[cfg(unix)]
const READY: &[u8] = b"hex-update-observer-ready-v1\n";
const APPROVAL: &[u8] = b"hex-update-approved-v1\n";
const MAX_RECEIPT: u64 = 8 * 1024 * 1024;
#[cfg(unix)]
const MAX_HELPER_FILE: u64 = 128 * 1024 * 1024;
const AVAILABILITY_INTERVAL: Duration = Duration::from_secs(2);

/// Owned handle for the desktop update-control worker.
///
/// Signals shutdown and joins the worker thread (up to a bounded timeout)
/// before the desktop's shared publication lease is dropped.
pub(super) type UpdateSupervisorHandle = ManagedWorker;

/// Outcome of the pre-audio next-launch pending update handoff check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum StartupHandoffOutcome {
    SkippedByFlag,
    OtherInstanceRunning,
    NoPendingUpdate,
    HandedOff,
    Failed(String),
}

/// Pre-audio startup gate for next-launch pending updates.
///
/// When launched fresh without `--skip-pending-update` and no other Hex
/// instance holds the update lease, checks whether a verified pending update
/// receipt is staged for `target`. If so, prepares and approves the existing
/// signed update helper with `Action::Restart` so the new build opens
/// automatically once this process exits and releases its shared custody lease.
/// Any refusal falls through to normal startup without discarding user data.
pub(super) fn try_startup_pending_handoff(
    target: &Path,
    sole_instance: bool,
    skip_flag: bool,
) -> StartupHandoffOutcome {
    try_startup_pending_handoff_with(target, sole_instance, skip_flag, |target, selected| {
        let stop = AtomicBool::new(false);
        let prepared = prepare_with_stop(target, Action::Restart, selected, &stop)?;
        prepared.approve()
    })
}

fn try_startup_pending_handoff_with(
    target: &Path,
    sole_instance: bool,
    skip_flag: bool,
    handoff: impl FnOnce(&Path, &str) -> io::Result<()>,
) -> StartupHandoffOutcome {
    if skip_flag {
        return StartupHandoffOutcome::SkippedByFlag;
    }
    if !sole_instance {
        return StartupHandoffOutcome::OtherInstanceRunning;
    }
    let Ok(selected) = select_available_receipt(target) else {
        return StartupHandoffOutcome::NoPendingUpdate;
    };
    match handoff(target, &selected) {
        Ok(()) => StartupHandoffOutcome::HandedOff,
        Err(error) => StartupHandoffOutcome::Failed(error.to_string()),
    }
}

/// Start one desktop-owned worker for a bundle whose startup lease is held.
pub(super) fn start(
    target: PathBuf,
    client: hex_ui::UpdateClient,
    worker: hex_ui::UpdateWorker,
) -> io::Result<UpdateSupervisorHandle> {
    start_with_interval(target, client, worker, AVAILABILITY_INTERVAL)
}

fn start_with_interval(
    target: PathBuf,
    client: hex_ui::UpdateClient,
    worker: hex_ui::UpdateWorker,
    availability_interval: Duration,
) -> io::Result<UpdateSupervisorHandle> {
    use hex_ui::{UpdateAction, UpdateCommand, UpdateStatus};
    ManagedWorker::spawn(
        "hex-update-control",
        move || {
            let _ = client.send(UpdateCommand::DismissResult);
        },
        move |worker_stop| {
            let mut delivered: Option<u64> = None;
            let mut selection: Option<(u64, String)> = None;
            let mut availability_cache = None;
            let previous = last_result(&target);
            let mut monitor_available = previous.is_none();
            if let Some((message, failed)) = previous {
                worker.publish(UpdateStatus::PreviousResult { message, failed });
            }
            let mut next_availability_check = Instant::now() + availability_interval;
            loop {
                if worker_stop.load(Ordering::Acquire) {
                    break;
                }
                let monitoring = monitor_available && selection.is_none() && delivered.is_none();
                let command = if monitoring {
                    let wait = next_availability_check.saturating_duration_since(Instant::now());
                    match worker.commands.recv_timeout(wait) {
                        Ok(command) => command,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            if worker_stop.load(Ordering::Acquire) {
                                break;
                            }
                            next_availability_check = Instant::now() + availability_interval;
                            let available = cached_availability(&target, &mut availability_cache)
                                .unwrap_or(false);
                            worker.publish(if available {
                                UpdateStatus::Available
                            } else {
                                UpdateStatus::Idle
                            });
                            continue;
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                } else {
                    match worker.commands.recv() {
                        Ok(command) => command,
                        Err(mpsc::RecvError) => break,
                    }
                };
                if worker_stop.load(Ordering::Acquire) {
                    break;
                }
                match command {
                    UpdateCommand::DismissResult => {
                        monitor_available = true;
                        next_availability_check = Instant::now() + availability_interval;
                        worker.publish(UpdateStatus::Idle);
                    }
                    UpdateCommand::Select(id) if delivered.is_none() && id != 0 => {
                        match select_available_receipt(&target) {
                            Ok(digest) => {
                                monitor_available = false;
                                selection = Some((id, digest));
                                worker.publish(UpdateStatus::Selected(id));
                            }
                            Err(error) => {
                                monitor_available = true;
                                next_availability_check = Instant::now() + availability_interval;
                                selection = None;
                                worker.publish(UpdateStatus::Failed(id, error.to_string()));
                            }
                        }
                    }
                    UpdateCommand::Select(id) => {
                        worker.publish(UpdateStatus::Failed(id, "update already preparing".into()))
                    }
                    UpdateCommand::Prepare { id, action }
                        if delivered.is_none()
                            && selection
                                .as_ref()
                                .is_some_and(|(selected, _)| *selected == id) =>
                    {
                        worker.publish(UpdateStatus::Preparing(id));
                        let action = match action {
                            UpdateAction::InstallOnQuit => Action::Install,
                            UpdateAction::SaveAndRestart => Action::Restart,
                        };
                        let digest = selection
                            .as_ref()
                            .map(|(_, digest)| digest.as_str())
                            .unwrap_or("");
                        match prepare_with_stop(&target, action, digest, &worker_stop) {
                            Ok(handle) => match worker.deliver(hex_ui::UpdateReady {
                                id,
                                approval: Box::new(handle),
                            }) {
                                Ok(()) => {
                                    delivered = Some(id);
                                    worker.publish(UpdateStatus::Ready(id));
                                }
                                Err(ready) => {
                                    drop(ready);
                                    selection = None;
                                    monitor_available = true;
                                    next_availability_check =
                                        Instant::now() + availability_interval;
                                    worker.publish(UpdateStatus::Failed(
                                        id,
                                        "update handoff unavailable".into(),
                                    ));
                                }
                            },
                            Err(error) => {
                                selection = None;
                                monitor_available = true;
                                next_availability_check = Instant::now() + availability_interval;
                                worker.publish(UpdateStatus::Failed(id, error.to_string()));
                            }
                        }
                    }
                    UpdateCommand::Prepare { id, .. } => {
                        worker.publish(UpdateStatus::Failed(id, "update already preparing".into()))
                    }
                    UpdateCommand::Cancel(id) => {
                        worker.revoke(id);
                        monitor_available = true;
                        next_availability_check = Instant::now() + availability_interval;
                        let mut cleared = false;
                        if selection
                            .as_ref()
                            .is_some_and(|(selected, _)| *selected == id)
                        {
                            selection = None;
                            cleared = true;
                        }
                        if delivered == Some(id) {
                            delivered = None;
                            cleared = true;
                        }
                        if cleared {
                            worker.publish(UpdateStatus::Idle);
                        }
                    }
                }
            }
        },
    )
}

impl hex_ui::UpdateApproval for Prepared {
    fn approve(self: Box<Self>) -> Result<(), String> {
        Prepared::approve(*self).map_err(|error| error.to_string())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Install,
    Restart,
}

pub(super) struct Prepared {
    child: Option<Child>,
    input: Option<ChildStdin>,
}

impl Prepared {
    /// Send only after the ordinary close path has irrevocably accepted quit.
    /// The helper additionally requires a normal exit and exclusive custody.
    /// Keeps `self.input` intact until both `write_all` and `flush` succeed so
    /// a write failure lets `Drop` signal and reap the helper process group.
    pub(super) fn approve(mut self) -> io::Result<()> {
        let input = self
            .input
            .as_mut()
            .ok_or_else(|| invalid("update approval unavailable"))?;
        input.write_all(APPROVAL)?;
        input.flush()?;
        drop(self.input.take());
        Ok(())
    }
}

impl Drop for Prepared {
    fn drop(&mut self) {
        if self.input.take().is_some()
            && let Some(mut child) = self.child.take()
        {
            // The platform can stall process termination. Never wait on
            // the UI owner which cancels a prepared update.
            signal_child_group(&mut child);
            let _ = std::thread::Builder::new()
                .name("hex-update-reap".into())
                .spawn(move || {
                    let _ = child.wait();
                });
        }
    }
}

#[cfg(unix)]
fn signal_child_group(child: &mut Child) {
    // The unreaped child pins its PID until after the single group signal.
    // Never use its numeric group ID after wait/try_wait has reaped it.
    if let Ok(pid) = i32::try_from(child.id()) {
        let _ = nix::sys::signal::killpg(
            nix::unistd::Pid::from_raw(pid),
            nix::sys::signal::Signal::SIGKILL,
        );
    }
    let _ = child.kill();
}

#[cfg(not(unix))]
fn signal_child_group(child: &mut Child) {
    let _ = child.kill();
}

#[cfg(unix)]
fn cancel_child_group(child: &mut Child) {
    signal_child_group(child);
    let _ = child.wait();
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(all(test, unix))]
mod tests {
    use super::prepare::*;
    use super::*;
    use crate::test_temp::TestTempDir;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    use std::sync::Arc;

    struct Fixture(TestTempDir);
    impl Fixture {
        fn new() -> Self {
            Self(TestTempDir::new_canonical("hex-supervisor-test"))
        }
    }

    #[test]
    fn receipt_identity_matches_legacy_digest() {
        let fixture = Fixture::new();
        let receipt = fixture.0.join("test-build.json");
        fs::write(&receipt, b"abc").unwrap();
        assert_eq!(
            receipt_digest(&receipt).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn private_custody_rejects_link_and_wrong_permissions() {
        let fixture = Fixture::new();
        let uid = fs::metadata(&fixture.0).unwrap().uid();
        let root = fixture.0.join("runtime");
        private_directory(&root, uid).unwrap();
        assert_eq!(fs::metadata(&root).unwrap().mode() & 0o777, 0o700);
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(private_directory(&root, uid).is_err());
        let link = fixture.0.join("link");
        symlink(&root, &link).unwrap();
        assert!(private_directory(&link, uid).is_err());
    }

    #[test]
    fn sealed_copy_refuses_links_without_touching_their_targets() {
        let fixture = Fixture::new();
        let source = fixture.0.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("executable"), b"fixture").unwrap();
        let destination = fixture.0.join("copied");
        copy_bundle(&source, &destination).unwrap();
        assert_eq!(
            fs::read(destination.join("executable")).unwrap(),
            b"fixture"
        );
        let protected = fixture.0.join("protected");
        fs::write(&protected, b"keep").unwrap();
        symlink(&protected, source.join("link")).unwrap();
        assert!(copy_bundle(&source, &fixture.0.join("refused")).is_err());
        assert_eq!(fs::read(protected).unwrap(), b"keep");
    }

    #[test]
    fn superseded_selection_refuses_before_helper_launch() {
        let fixture = Fixture::new();
        let target = fixture.0.join("hex.app");
        fs::create_dir(&target).unwrap();
        fs::write(fixture.0.join(".hex-test-build.lock"), b"").unwrap();
        let resources = fixture
            .0
            .join(".hex-pending-update/hex.app/Contents/Resources");
        fs::create_dir_all(&resources).unwrap();
        let receipt = resources.join("test-build.json");
        fs::write(&receipt, b"first").unwrap();
        let selected = selected_receipt(&target).unwrap();
        fs::write(&receipt, b"second").unwrap();
        let error = match prepare(&target, Action::Install, &selected) {
            Ok(_) => panic!("superseded selection must refuse"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("selection changed"));
        assert!(!fixture.0.join(".hex-update-runtime").exists());
    }

    #[test]
    fn installed_candidate_is_not_advertised_on_next_startup() {
        let fixture = Fixture::new();
        let target = fixture.0.join("hex.app");
        let (pending, installed) = receipt_paths(&target).unwrap();
        fs::create_dir_all(pending.parent().unwrap()).unwrap();
        fs::create_dir_all(installed.parent().unwrap()).unwrap();
        fs::write(&pending, b"first candidate").unwrap();
        fs::write(&installed, b"old candidate").unwrap();
        let mut cache = None;
        assert!(cached_availability(&target, &mut cache).unwrap());
        assert!(select_available_receipt(&target).is_ok());
        fs::write(&installed, b"first candidate").unwrap();
        assert!(!cached_availability(&target, &mut cache).unwrap());
        assert!(select_available_receipt(&target).is_err());
        assert_eq!(fs::read(&pending).unwrap(), b"first candidate");
    }

    #[test]
    fn reports_owned_failure_result_without_following_linked_files() {
        let fixture = Fixture::new();
        let target = fixture.0.join("hex.app");
        fs::create_dir(&target).unwrap();
        let uid = fs::metadata(&target).unwrap().uid();
        let root = fixture.0.join(".hex-update-runtime");
        private_directory(&root, uid).unwrap();
        let session = root.join("0123456789abcdef0123456789abcdef");
        private_directory(&session, uid).unwrap();
        let result = session.join("result.json");
        fs::write(&result, br#"{"version":1,"status":"refused"}"#).unwrap();
        assert_eq!(
            last_result(&target),
            Some(("update failed · select it again to retry", true))
        );
        fs::remove_file(&result).unwrap();
        let unrelated = fixture.0.join("user-file");
        fs::write(&unrelated, br#"{"version":1,"status":"installed"}"#).unwrap();
        symlink(&unrelated, result).unwrap();
        assert_eq!(last_result(&target), None);
        assert!(unrelated.exists());
    }

    #[test]
    fn cancellation_reaps_the_helper_group_including_its_child() {
        use std::os::unix::process::CommandExt;
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "sleep 30 & echo ready; wait"])
            .process_group(0)
            .stdout(Stdio::piped());
        let mut child = command.spawn().unwrap();
        let output = child.stdout.take().unwrap();
        let (sender, receiver) = mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let mut reader = BufReader::new(output);
            let mut line = String::new();
            let first = reader.read_line(&mut line);
            let _ = sender.send((first.is_ok(), line));
            let mut tail = Vec::new();
            let _ = sender.send((reader.read_to_end(&mut tail).is_ok(), String::new()));
        });
        let ready = receiver.recv_timeout(Duration::from_secs(30));
        cancel_child_group(&mut child);
        assert_eq!(ready.unwrap(), (true, "ready\n".into()));
        assert!(receiver.recv_timeout(Duration::from_secs(5)).unwrap().0);
    }

    #[test]
    fn supervisor_handle_joins_promptly_on_shutdown_and_channel_drop() {
        let fixture = Fixture::new();
        let target = fixture.0.join("hex.app");
        fs::create_dir(&target).unwrap();

        // Case 1: channel disconnects before shutdown -> immediate join.
        let (client, worker) = hex_ui::update_channel();
        let mut handle = start(target.clone(), client.clone(), worker).unwrap();
        drop(client);
        let started = Instant::now();
        assert!(handle.shutdown());
        assert!(started.elapsed() < Duration::from_millis(500));
        // Repeated shutdown is idempotent.
        assert!(handle.shutdown());

        // Case 2: client remains alive (e.g. still held in GPUI global on macOS quit)
        // -> shutdown wakes recv_timeout immediately without waiting for the 2s interval.
        let (client, worker) = hex_ui::update_channel();
        let mut handle = start(target, client.clone(), worker).unwrap();
        let started = Instant::now();
        assert!(handle.shutdown());
        assert!(started.elapsed() < Duration::from_millis(500));
        drop(client);
    }

    #[test]
    fn supervisor_handle_shutdown_respects_bounded_timeout() {
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let mut handle = ManagedWorker::spawn_with_timeout(
            "hex-update-timeout-test",
            Duration::from_millis(40),
            || {},
            move |_stop| {
                let _ = release_rx.recv();
            },
        )
        .unwrap();
        let started = Instant::now();
        assert!(
            !handle.shutdown(),
            "blocked worker must not hang past bounded timeout"
        );
        assert!(started.elapsed() < Duration::from_millis(400));
        let _ = release_tx.send(());
    }

    #[test]
    fn prepared_approve_write_failure_kills_and_reaps_helper_child() {
        use std::os::unix::process::CommandExt;
        // Close stdin in the child immediately, then sleep so the child stays alive
        // unless Prepared's Drop signals and reaps it on approve() write failure.
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "exec 0<&-; echo closed; sleep 30"])
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = command.spawn().unwrap();
        let pid = nix::unistd::Pid::from_raw(i32::try_from(child.id()).unwrap());
        let input = child.stdin.take().unwrap();
        let output = child.stdout.take().unwrap();
        let mut line = String::new();
        BufReader::new(output).read_line(&mut line).unwrap();
        assert_eq!(line, "closed\n");

        let prepared = Prepared {
            child: Some(child),
            input: Some(input),
        };
        let err = prepared.approve().unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);

        // Drop must have signaled the child group and reaped the child promptly.
        let deadline = Instant::now() + Duration::from_secs(2);
        while nix::sys::signal::kill(pid, None).is_ok() {
            assert!(
                Instant::now() < deadline,
                "helper child {pid} leaked alive after approve() write failure"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn runtime_sessions_pruned_and_last_result_finds_newest_beyond_256_dirs() {
        let fixture = Fixture::new();
        let target = fixture.0.join("hex.app");
        fs::create_dir(&target).unwrap();
        let root = fixture.0.join(".hex-update-runtime");
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();

        let total = 270usize;
        for index in 0..total {
            let name = format!("{index:032x}");
            let session = root.join(&name);
            fs::create_dir(&session).unwrap();
            fs::set_permissions(&session, fs::Permissions::from_mode(0o700)).unwrap();
            if index + 1 == total {
                // Ensure the newest directory has a strictly newer mtime.
                std::thread::sleep(Duration::from_millis(15));
                let result_path = session.join("result.json");
                fs::write(&result_path, r#"{"version":1,"status":"installed"}"#).unwrap();
            }
        }

        // Must find the newest result even with >256 session dirs, and prune stale dirs.
        assert_eq!(last_result(&target), Some(("update installed", false)));
        let remaining: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(remaining.len(), RETAINED_RUNTIME_SESSIONS);
        let newest_name = format!("{:032x}", total - 1);
        assert!(
            remaining.contains(&newest_name),
            "pruning must retain the newest session directory"
        );
    }

    #[test]
    fn startup_handoff_gate_respects_flag_sole_instance_and_receipt_state() {
        let fixture = Fixture::new();
        let target = fixture.0.join("hex.app");
        let (pending, installed) = receipt_paths(&target).unwrap();
        fs::create_dir_all(pending.parent().unwrap()).unwrap();
        fs::create_dir_all(installed.parent().unwrap()).unwrap();
        fs::write(&installed, b"installed-v1").unwrap();

        // No staged pending candidate yet -> NoPendingUpdate.
        assert_eq!(
            try_startup_pending_handoff_with(&target, true, false, |_, _| {
                panic!("handoff must not run without pending update");
            }),
            StartupHandoffOutcome::NoPendingUpdate
        );

        // Stage a newer candidate.
        fs::write(&pending, b"pending-v2").unwrap();
        let expected_digest = receipt_digest(&pending).unwrap();

        // --skip-pending-update opt-out skips handoff.
        assert_eq!(
            try_startup_pending_handoff_with(&target, true, true, |_, _| {
                panic!("handoff must not run when skipped by flag");
            }),
            StartupHandoffOutcome::SkippedByFlag
        );

        // Another Hex instance holds the shared lease -> refuse handoff.
        assert_eq!(
            try_startup_pending_handoff_with(&target, false, false, |_, _| {
                panic!("handoff must not run while another instance holds lease");
            }),
            StartupHandoffOutcome::OtherInstanceRunning
        );

        // Sole instance + newer pending candidate -> invokes handoff with exact digest.
        let mut seen = None;
        let outcome = try_startup_pending_handoff_with(&target, true, false, |t, digest| {
            seen = Some((t.to_path_buf(), digest.to_owned()));
            Ok(())
        });
        assert_eq!(outcome, StartupHandoffOutcome::HandedOff);
        assert_eq!(seen, Some((target.clone(), expected_digest)));

        // Helper error falls back cleanly without panicking.
        let failed = try_startup_pending_handoff_with(&target, true, false, |_, _| {
            Err(invalid("helper verification refused"))
        });
        assert_eq!(
            failed,
            StartupHandoffOutcome::Failed("helper verification refused".into())
        );

        // Once installed receipt matches pending receipt -> NoPendingUpdate (no loop).
        fs::write(&installed, b"pending-v2").unwrap();
        assert_eq!(
            try_startup_pending_handoff_with(&target, true, false, |_, _| {
                panic!("already-installed candidate must not loop");
            }),
            StartupHandoffOutcome::NoPendingUpdate
        );
    }

    #[test]
    fn run_checked_wakes_immediately_on_child_exit_and_honors_cancel_and_timeout() {
        // Starting a process can be slow on a busy machine. This is still well
        // below the 5 s timeout and the 30 s child that a missed wake waits for.
        const PROMPT: Duration = Duration::from_secs(3);
        let stop = AtomicBool::new(false);

        // Fast child exit wakes immediately via pipe POLLHUP without sleeping.
        let started = Instant::now();
        let mut ok_cmd = Command::new("/usr/bin/true");
        run_checked(&mut ok_cmd, Duration::from_secs(5), &stop).unwrap();
        assert!(
            started.elapsed() < PROMPT,
            "fast child exit took {:?}",
            started.elapsed()
        );

        // Non-zero exit maps to InvalidData refusal promptly.
        let started = Instant::now();
        let mut fail_cmd = Command::new("/usr/bin/false");
        let err = run_checked(&mut fail_cmd, Duration::from_secs(5), &stop).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(started.elapsed() < PROMPT);

        // Timeout kills and reaps a long-running child promptly.
        let started = Instant::now();
        let mut slow_cmd = Command::new("/bin/sleep");
        slow_cmd.arg("30");
        let err = run_checked(&mut slow_cmd, Duration::from_millis(25), &stop).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < PROMPT);

        // Stop cancellation kills and reaps promptly even while waiting.
        let stop_arc = Arc::new(AtomicBool::new(false));
        let trigger = Arc::clone(&stop_arc);
        let killer = std::thread::spawn(move || {
            let _ = nix::poll::poll(&mut [], nix::poll::PollTimeout::from(10u16));
            trigger.store(true, Ordering::Release);
        });
        let started = Instant::now();
        let mut cancel_cmd = Command::new("/bin/sleep");
        cancel_cmd.arg("30");
        let err = run_checked(&mut cancel_cmd, Duration::from_secs(5), &stop_arc).unwrap_err();
        killer.join().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        assert!(started.elapsed() < PROMPT);
    }

    #[test]
    fn failed_select_and_prepare_restore_availability_monitoring() {
        use hex_ui::{UpdateAction, UpdateCommand, UpdateStatus};

        let fixture = Fixture::new();
        let target = fixture.0.join("hex.app");
        fs::create_dir(&target).unwrap();
        let (client, worker) = hex_ui::update_channel();
        let mut handle = start_with_interval(
            target.clone(),
            client.clone(),
            worker,
            Duration::from_millis(10),
        )
        .unwrap();

        let wait_for = |pred: &dyn Fn(&UpdateStatus) -> bool| -> UpdateStatus {
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                let status = client.status();
                if pred(&status) {
                    return status;
                }
                assert!(Instant::now() < deadline, "timed out waiting for status");
                std::thread::sleep(Duration::from_millis(2));
            }
        };

        // 1. Failed Select must not disable background availability monitoring.
        client.send(UpdateCommand::Select(1)).unwrap();
        let failed = wait_for(&|s| matches!(s, UpdateStatus::Failed(1, _)));
        assert!(matches!(failed, UpdateStatus::Failed(1, _)));

        let (pending, installed) = receipt_paths(&target).unwrap();
        fs::create_dir_all(pending.parent().unwrap()).unwrap();
        fs::create_dir_all(installed.parent().unwrap()).unwrap();
        fs::write(&installed, b"installed-v1").unwrap();
        fs::write(&pending, b"pending-v2").unwrap();
        let _ = wait_for(&|s| matches!(s, UpdateStatus::Available));

        // 2. Failed Prepare must clear selection and restore background monitoring.
        client.send(UpdateCommand::Select(2)).unwrap();
        let _ = wait_for(&|s| matches!(s, UpdateStatus::Selected(2)));
        fs::write(&pending, b"pending-v3").unwrap();
        client
            .send(UpdateCommand::Prepare {
                id: 2,
                action: UpdateAction::InstallOnQuit,
            })
            .unwrap();
        let _ = wait_for(&|s| matches!(s, UpdateStatus::Failed(2, _)));
        let _ = wait_for(&|s| matches!(s, UpdateStatus::Available));

        // 3. Failed re-Select after a prior successful Select must also restore
        // background availability monitoring instead of wedging on commands.recv().
        client.send(UpdateCommand::Select(3)).unwrap();
        let _ = wait_for(&|s| matches!(s, UpdateStatus::Selected(3)));
        fs::remove_file(&pending).unwrap();
        client.send(UpdateCommand::Select(4)).unwrap();
        let _ = wait_for(&|s| matches!(s, UpdateStatus::Failed(4, _)));
        fs::write(&pending, b"pending-v4").unwrap();
        let _ = wait_for(&|s| matches!(s, UpdateStatus::Available));

        // 4. Cancel after Select emits at most one Idle status and restores monitoring.
        client.send(UpdateCommand::Select(5)).unwrap();
        let _ = wait_for(&|s| matches!(s, UpdateStatus::Selected(5)));
        client.send(UpdateCommand::Cancel(5)).unwrap();
        let _ = wait_for(&|s| matches!(s, UpdateStatus::Idle));

        handle.shutdown();
    }
}
