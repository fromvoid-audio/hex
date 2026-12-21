//! Isolated VST3 bundle discovery, folder batch scanning, and catalog publication.
mod batch;
#[cfg(test)]
pub(super) use batch::{CachedResult, cached_result, scan_batch};
pub use batch::{
    available_app, refresh_vst3_folders, scan, scan_folders, scan_folders_with_deadline,
    scan_folders_with_mode, scan_standard, scan_standard_with_deadline, scan_with_deadline,
};

use super::*;

pub(super) fn scanner_command(scanner: &Path, module: &Path, deadline: ScanDeadline) -> Command {
    let mut command = Command::new(scanner);
    command
        .args(["--bundled", "--trust-user-code"])
        .arg(module)
        .arg(deadline.millis.to_string());
    if deadline.wait_for_plugin {
        command.arg(WAIT_FOR_PLUGIN_ARG);
    }
    command
}

pub(super) fn discovery_app_path(
    executable: &Path,
    launch_app: Option<&Path>,
) -> Result<PathBuf, String> {
    // `hex-desktop` is the Cargo binary, including in the disposable local
    // bundle. The installed `hex` executable uses its own signed tools.
    if executable
        .file_name()
        .is_none_or(|name| name != "hex-desktop")
        && let Some(contents) = executable.parent().and_then(Path::parent)
        && contents.file_name().and_then(|name| name.to_str()) == Some("Contents")
    {
        return contents
            .parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| "app bundle unavailable".into());
    }
    launch_app
        .filter(|app| app.is_absolute())
        .map(Path::to_path_buf)
        .ok_or_else(|| "packaged vst3 tools unavailable in this build".into())
}

pub(super) fn drain(
    input: &mut UnixStream,
    output: &mut Vec<u8>,
    limit: usize,
) -> Result<hex_plugin_scan::DrainOutcome, String> {
    hex_plugin_scan::drain_bounded(input, output, limit, "scanner output bound exceeded", |e| {
        format!("scanner output unavailable: {e}")
    })
}

/// Discard buffered bytes from an already-overflowed non-blocking stream so a
/// flooded child cannot wedge on a full OS pipe before observing cancellation.
pub(super) fn discard_pending(
    input: &mut UnixStream,
) -> Result<hex_plugin_scan::DrainOutcome, String> {
    let mut scratch = [0_u8; 16 * 1024];
    let mut any_read = false;
    for _ in 0..16 {
        match std::io::Read::read(input, &mut scratch) {
            Ok(0) => {
                return Ok(hex_plugin_scan::DrainOutcome {
                    any_read,
                    eof: true,
                });
            }
            Ok(_) => any_read = true,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                return Ok(hex_plugin_scan::DrainOutcome {
                    any_read,
                    eof: false,
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("scanner output unavailable: {e}")),
        }
    }
    Ok(hex_plugin_scan::DrainOutcome {
        any_read,
        eof: false,
    })
}

// Observe direct-child retirement before deciding that currently empty channels
// are final. A child can publish its last report between two parent operations.
pub(super) fn poll_and_drain<T>(
    exit: &mut Option<T>,
    observe: impl FnOnce() -> std::io::Result<Option<T>>,
    streams: [(&mut UnixStream, &mut Vec<u8>, usize); 2],
    overflowed: &mut [bool; 2],
    eof: &mut [bool; 2],
) -> Result<(bool, Option<String>), String> {
    if exit.is_none() {
        match observe() {
            Ok(status) => *exit = status,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => {
                return Err(format!(
                    "scanner custody lost; cleanup unconfirmed; no further process operations: {e}"
                ));
            }
        }
    }
    let mut received = false;
    let mut error = None;
    for (((stream, bytes, maximum), is_overflowed), is_eof) in streams
        .into_iter()
        .zip(overflowed.iter_mut())
        .zip(eof.iter_mut())
    {
        if *is_eof {
            continue;
        }
        if *is_overflowed {
            match discard_pending(stream) {
                Ok(outcome) => {
                    received |= outcome.any_read;
                    *is_eof = outcome.eof;
                }
                Err(value) => {
                    *is_eof = true;
                    error.get_or_insert(value);
                }
            }
            continue;
        }
        match drain(stream, bytes, maximum) {
            Ok(outcome) => {
                received |= outcome.any_read;
                *is_eof = outcome.eof;
            }
            Err(value) => {
                *is_overflowed = true;
                error.get_or_insert(value);
                match discard_pending(stream) {
                    Ok(outcome) => {
                        received |= outcome.any_read;
                        *is_eof = outcome.eof;
                    }
                    Err(_) => {
                        *is_eof = true;
                    }
                }
            }
        }
    }
    Ok((received, error))
}

/// Wait up to `timeout` for readability on any scanner pipe that has not yet
/// reached EOF. Closed/EOF pipes are excluded so `poll(2)` never busy-spins.
pub(super) fn wait_for_scanner_io(
    output: &UnixStream,
    diagnostic: &UnixStream,
    eof: [bool; 2],
    timeout: Duration,
) {
    #[cfg(unix)]
    {
        use rustix::event::{PollFd, PollFlags, Timespec, poll};
        let mut storage = [
            PollFd::new(output, PollFlags::IN),
            PollFd::new(diagnostic, PollFlags::IN),
        ];
        let wait_fds: &mut [PollFd<'_>] = match eof {
            [false, false] => &mut storage[..],
            [false, true] => &mut storage[..1],
            [true, false] => &mut storage[1..],
            [true, true] => &mut [],
        };
        let ts = Timespec {
            tv_sec: timeout.as_secs().min(i64::MAX as u64) as i64,
            tv_nsec: i64::from(timeout.subsec_nanos()),
        };
        let _ = poll(wait_fds, Some(&ts));
    }
    #[cfg(not(unix))]
    {
        let _ = (output, diagnostic, eof);
        std::thread::sleep(timeout);
    }
}

pub(super) struct DiscoveryOutcome {
    pub(super) result: Result<(Report, String), String>,
    pub(super) chain_retired: bool,
    pub(super) diagnostics: ScanDiagnostics,
    /// Bundle and scan tools inspected before any code ran.
    pub(super) failed_scan: Option<FailedScan>,
}
impl DiscoveryOutcome {
    /// Identity to remember with a failure. Only a failure after the scanner
    /// started this bundle is attributed to it; tool/setup failures before the
    /// launch stay unremembered so the next scan retries them.
    pub(super) fn failure_identity(&self) -> Option<FailedScan> {
        self.failed_scan
            .clone()
            .filter(|_| self.diagnostics.scanner_started)
    }
}
pub(super) fn discover(
    app: &Path,
    path: &Path,
    preinspected: Option<&Package>,
    token: &Token,
    deadline: ScanDeadline,
) -> DiscoveryOutcome {
    token.set_current_module(Some(path));
    let started = Instant::now();
    let mut chain_retired = true; // No child has been started yet.
    let mut failed_scan = None;
    let mut diagnostics = ScanDiagnostics {
        module: path.to_path_buf(),
        ..ScanDiagnostics::default()
    };
    let result = discover_inner(
        app,
        path,
        preinspected,
        token,
        deadline,
        DiscoverOutput {
            chain_retired: &mut chain_retired,
            diagnostics: &mut diagnostics,
            failed_scan: &mut failed_scan,
        },
    );
    diagnostics.elapsed = started.elapsed();
    token.set_current_module(None);
    DiscoveryOutcome {
        result,
        chain_retired,
        diagnostics,
        failed_scan,
    }
}
/// Bounded grace period after requesting outer scanner cancellation (stdin byte)
/// before escalating to `SIGKILL` (`child.kill()`) on the unreaped direct `Child`.
const OUTER_CANCEL_GRACE: Duration = Duration::from_secs(2);

pub(super) struct WaitChildOutcome {
    pub(super) exit: Option<std::process::ExitStatus>,
    pub(super) out: Vec<u8>,
    pub(super) err: Vec<u8>,
    pub(super) cause: Option<String>,
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) killed: bool,
}

pub(super) struct ScannerChildPipes<'a> {
    pub(super) output: &'a mut UnixStream,
    pub(super) diagnostic: &'a mut UnixStream,
    pub(super) cancel: &'a mut UnixStream,
}

pub(super) fn wait_scanner_child(
    child: &mut std::process::Child,
    pipes: ScannerChildPipes<'_>,
    token: &Token,
    deadline: ScanDeadline,
    cancel_grace: Duration,
    diagnostics: &mut ScanDiagnostics,
) -> Result<WaitChildOutcome, String> {
    let ScannerChildPipes {
        output,
        diagnostic,
        cancel,
    } = pipes;
    let started = Instant::now();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let mut overflowed = [false; 2];
    let mut eof = [false; 2];
    let mut cause = None;
    let mut cancel_sent = false;
    let mut cancel_requested_at: Option<Instant> = None;
    let mut kill_sent_at: Option<Instant> = None;
    let mut exit = None;
    // Direct Child handle operations only (try_wait / kill); never numeric PID
    // or process-group signals. After cancellation or deadline expiry, give the
    // outer scanner a bounded grace window to retire cleanly before escalating
    // to SIGKILL on the unreaped direct Child.
    loop {
        let polled = poll_and_drain(
            &mut exit,
            || child.try_wait(),
            [
                (output, &mut out, OUTPUT_LIMIT),
                (diagnostic, &mut err, ERROR_LIMIT),
            ],
            &mut overflowed,
            &mut eof,
        );
        diagnostics.scanner_exit = exit;
        let (received, error) = match polled {
            Ok(value) => value,
            Err(error) => {
                diagnostics.report = out;
                diagnostics.stderr = err;
                return Err(error);
            }
        };
        if let Some(error) = error {
            cause.get_or_insert(error);
        }
        if (token.cancelled() || cause.is_some() || deadline.expired(started.elapsed()))
            && !cancel_sent
        {
            cause.get_or_insert_with(|| {
                if token.cancelled() {
                    "scan cancelled".into()
                } else {
                    "scanner deadline exceeded; cleanup retained".into()
                }
            });
            cancel_requested_at.get_or_insert_with(Instant::now);
            match cancel.write(&[1]) {
                Ok(1) => {
                    cancel_sent = true;
                    let _ = cancel.shutdown(std::net::Shutdown::Write);
                }
                Ok(_) => {}
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => cancel_sent = true,
            }
        }
        if exit.is_none()
            && kill_sent_at.is_none()
            && cancel_requested_at.is_some_and(|at| at.elapsed() >= cancel_grace)
        {
            let _ = cancel.shutdown(std::net::Shutdown::Write);
            let _ = child.kill();
            kill_sent_at = Some(Instant::now());
            cause.get_or_insert_with(|| "scanner hung after cancellation; terminated".into());
        }
        if exit.is_some() && !received {
            break;
        }
        if kill_sent_at.is_some_and(|at| at.elapsed() >= cancel_grace) {
            // Final bounded reap attempt in case the child exited right at the boundary.
            if exit.is_none()
                && let Ok(status) = child.try_wait()
            {
                exit = status;
                diagnostics.scanner_exit = exit;
            }
            break;
        }
        if !received {
            wait_for_scanner_io(output, diagnostic, eof, Duration::from_millis(10));
        }
    }
    Ok(WaitChildOutcome {
        exit,
        out,
        err,
        cause,
        killed: kill_sent_at.is_some(),
    })
}

pub(super) struct DiscoverOutput<'a> {
    pub(super) chain_retired: &'a mut bool,
    pub(super) diagnostics: &'a mut ScanDiagnostics,
    pub(super) failed_scan: &'a mut Option<FailedScan>,
}

pub(super) fn discover_inner(
    app: &Path,
    path: &Path,
    preinspected: Option<&Package>,
    token: &Token,
    deadline: ScanDeadline,
    out: DiscoverOutput<'_>,
) -> Result<(Report, String), String> {
    let DiscoverOutput {
        chain_retired,
        diagnostics,
        failed_scan,
    } = out;
    if token.cancelled() {
        return Err("scan cancelled".into());
    }
    let owned_package;
    let package = match preinspected {
        Some(existing) => existing,
        None => {
            owned_package = Package::inspect(app)?;
            &owned_package
        }
    };
    let initial = Bundle::inspect(path)?;
    *failed_scan = Some(FailedScan {
        bundle: initial.clone(),
        tools_sha256: package.scan_sha256.clone(),
    });
    let (mut output, child_output) =
        UnixStream::pair().map_err(|e| format!("scanner output channel failed: {e}"))?;
    let (mut diagnostic, child_diagnostic) =
        UnixStream::pair().map_err(|e| format!("scanner diagnostic channel failed: {e}"))?;
    let (mut cancel, child_cancel) =
        UnixStream::pair().map_err(|e| format!("scanner cancel channel failed: {e}"))?;
    for stream in [&output, &diagnostic, &cancel] {
        stream
            .set_nonblocking(true)
            .map_err(|e| format!("scanner channel setup failed: {e}"))?;
    }
    let mut child = scanner_command(&package.scanner, path, deadline)
        .stdin(Stdio::from(OwnedFd::from(child_cancel)))
        .stdout(Stdio::from(OwnedFd::from(child_output)))
        .stderr(Stdio::from(OwnedFd::from(child_diagnostic)))
        .spawn()
        .map_err(|e| format!("scanner start failed: {e}"))?;
    *chain_retired = false;
    diagnostics.scanner_started = true;
    token.0.scanner_started.store(true, Ordering::Release);
    let WaitChildOutcome {
        exit,
        out,
        err,
        mut cause,
        killed: _,
    } = wait_scanner_child(
        &mut child,
        ScannerChildPipes {
            output: &mut output,
            diagnostic: &mut diagnostic,
            cancel: &mut cancel,
        },
        token,
        deadline,
        OUTER_CANCEL_GRACE,
        diagnostics,
    )?;
    let decoded = serde_json::from_slice::<Report>(&out);
    diagnostics.report = out;
    diagnostics.stderr = err;
    diagnostics.native_cleanup = decoded.as_ref().ok().map(|r| r.cleanup.clone());
    *chain_retired = decoded.as_ref().is_ok_and(|report| {
        report.cleanup.direct_reaped
            && !report.cleanup.pending
            && !report.cleanup.custody_lost
            && !report.cleanup.cleanup_unconfirmed
    });
    if token.cancelled() {
        cause.get_or_insert_with(|| "scan cancelled".into());
    }
    if let Some(error) = cause {
        return Err(error);
    }
    if !exit.is_some_and(|s| s.success()) {
        let detail = decoded
            .as_ref()
            .ok()
            .and_then(|r| r.error.as_deref())
            .map(std::borrow::Cow::Borrowed)
            .unwrap_or_else(|| String::from_utf8_lossy(&diagnostics.stderr));
        let detail = detail
            .chars()
            .filter(|c| !c.is_control())
            .take(128)
            .collect::<String>();
        return Err(if detail.is_empty() {
            "scanner failed; last good catalog retained".into()
        } else {
            format!("scan failed · {detail}")
        });
    }
    let report = decoded.map_err(|_| "scanner returned malformed or incomplete metadata")?;
    validate_report(&report)?;
    if report.bundle != initial
        || report.receipt_sha256 != package.build.receipt_sha256
        || report.helper_sha256 != package.build.helper_sha256
    {
        return Err("scanner result differs from its selected input/tool identity".into());
    }
    let verified_executable = report
        .executable
        .as_ref()
        .ok_or("scanner executable identity missing")?;
    let pre_snapshot = crate::fingerprint::capture_vst3_snapshot(&initial, verified_executable);
    if let Err(error) = initial
        .unchanged()
        .and_then(|()| initial.verify_catalog_executable(verified_executable))
    {
        crate::fingerprint::invalidate(&initial.supplied_path);
        return Err(error.into());
    }
    crate::fingerprint::record_vst3_verified(&initial, verified_executable, pre_snapshot);
    // `Package::inspect` already verifies the sealed manifest, scanner binary,
    // native receipt, and helper build identity in one pass.
    let fresh = Package::inspect(app)?;
    if fresh.source != package.source
        || fresh.scan_sha256 != package.scan_sha256
        || fresh.build.receipt_sha256 != package.build.receipt_sha256
        || fresh.build.helper_sha256 != package.build.helper_sha256
    {
        return Err("discovery package changed during scan".into());
    }
    Ok((report, package.source.clone()))
}
