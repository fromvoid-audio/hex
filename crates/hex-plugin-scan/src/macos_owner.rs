//! Private standalone Mac process owner. Never linked into GPUI or the library.
use hex_plugin_scan::macos::report::{Cleanup, GroupOutcome, Report};
use hex_plugin_scan::{
    Discovery,
    macos::{
        build_identity::Build,
        identity::Bundle,
        protocol::{self, Attempt},
    },
};
use hex_scan_supervisor::{
    io::{drain_bounded, final_drain_passes},
    signal::SignalGuard,
};
use rustix::process::{self, Pid, Signal, WaitId, WaitIdOptions};
use std::{
    io::Write,
    os::{
        fd::{AsFd, BorrowedFd, OwnedFd},
        unix::{
            net::UnixStream,
            process::{CommandExt, ExitStatusExt},
        },
    },
    process::{Child, Command, Stdio},
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

const DIAGNOSTIC_LIMIT: usize = 64 * 1024;
const CLEANUP_BUDGET: Duration = Duration::from_millis(500);
const CANCEL_POLL_MIN_MS: u64 = 10;
const CANCEL_POLL_MAX_MS_WITHOUT_FD: u64 = 50;
const CANCEL_POLL_MAX_MS_WITH_FD: u64 = 250;

fn next_scan_poll_slice(
    backoff_ms: &mut u64,
    had_activity: bool,
    has_cancel_fd: bool,
    remaining: Option<Duration>,
) -> Duration {
    let cap_ms = if has_cancel_fd {
        CANCEL_POLL_MAX_MS_WITH_FD
    } else {
        CANCEL_POLL_MAX_MS_WITHOUT_FD
    };
    let slice_ms = if had_activity {
        *backoff_ms = CANCEL_POLL_MIN_MS;
        CANCEL_POLL_MIN_MS
    } else {
        let current = (*backoff_ms).clamp(CANCEL_POLL_MIN_MS, cap_ms);
        *backoff_ms = current.saturating_mul(2).min(cap_ms);
        current
    };
    let slice = Duration::from_millis(slice_ms);
    match remaining {
        Some(rem) => rem.min(slice),
        None => slice,
    }
}

fn poll_timespec(duration: Duration) -> rustix::event::Timespec {
    rustix::event::Timespec {
        tv_sec: i64::try_from(duration.as_secs()).unwrap_or(i64::MAX),
        tv_nsec: i64::from(duration.subsec_nanos()),
    }
}

/// Wait up to `grace` for `pid` to exit, waking immediately when `exit_watch`
/// observes peer close/readability (`POLLIN`/`POLLHUP`) or on `SIGCHLD`
/// (`EINTR` from `poll(2)`), without busy-spinning on stale or unread fds.
fn wait_for_exit_or_grace<Fd: AsFd>(
    pid: Pid,
    mut exit_watch: Option<&Fd>,
    grace: Duration,
) -> bool {
    let deadline = Instant::now() + grace;
    let mut post_event_yielded = false;
    loop {
        match observe(pid) {
            Ok(true) | Err(_) => return true,
            Ok(false) => {}
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return false;
        };
        if remaining.is_zero() {
            return false;
        }
        if let Some(fd) = exit_watch {
            let timeout = poll_timespec(remaining);
            let mut fds = [rustix::event::PollFd::new(fd, rustix::event::PollFlags::IN)];
            match rustix::event::poll(&mut fds, Some(&timeout)) {
                Ok(0) => return false,
                Ok(_) => {
                    // Peer closed or became readable without consuming bytes
                    // owned by the final drain; retire the watch fd so we
                    // never busy-spin if the child has not yet exited.
                    exit_watch = None;
                }
                Err(rustix::io::Errno::INTR) => {}
                Err(_) => exit_watch = None,
            }
            continue;
        }
        if !post_event_yielded {
            post_event_yielded = true;
            std::thread::yield_now();
            continue;
        }
        let slice = remaining.min(Duration::from_millis(1));
        let timeout = poll_timespec(slice);
        let _ = rustix::event::poll(&mut [], Some(&timeout));
    }
}

struct ScanIoWait<'a, A: AsFd, B: AsFd, C: AsFd> {
    channel: &'a A,
    read_channel: bool,
    write_channel: bool,
    stdout: &'a B,
    read_stdout: bool,
    stderr: &'a C,
    read_stderr: bool,
    cancel_fd: Option<BorrowedFd<'a>>,
    timeout: Duration,
}

/// Event-driven wait on active scan channels plus an optional cancellation fd
/// (parent stdin). Closed/EOF descriptors are excluded so `poll(2)` never
/// busy-spins; `SIGCHLD`/`SIGINT`/`SIGTERM` interrupt the wait immediately with
/// `EINTR`. Returns `true` if `cancel_fd` reported EOF/error without incoming
/// data so callers that tolerate disconnected stdin stop re-polling it.
fn wait_scan_io_event<A: AsFd, B: AsFd, C: AsFd>(wait: ScanIoWait<'_, A, B, C>) -> bool {
    use rustix::event::{PollFd, PollFlags, poll};
    let ScanIoWait {
        channel,
        read_channel,
        write_channel,
        stdout,
        read_stdout,
        stderr,
        read_stderr,
        cancel_fd,
        timeout,
    } = wait;
    if timeout.is_zero() {
        return false;
    }
    let mut channel_flags = PollFlags::empty();
    if read_channel {
        channel_flags |= PollFlags::IN;
    }
    if write_channel {
        channel_flags |= PollFlags::OUT;
    }
    let mut storage = [
        PollFd::new(channel, PollFlags::empty()),
        PollFd::new(channel, PollFlags::empty()),
        PollFd::new(channel, PollFlags::empty()),
        PollFd::new(channel, PollFlags::empty()),
    ];
    let mut count = 0usize;
    if !channel_flags.is_empty() {
        storage[count] = PollFd::new(channel, channel_flags);
        count += 1;
    }
    if read_stdout {
        storage[count] = PollFd::new(stdout, PollFlags::IN);
        count += 1;
    }
    if read_stderr {
        storage[count] = PollFd::new(stderr, PollFlags::IN);
        count += 1;
    }
    let cancel_idx = if let Some(fd) = cancel_fd {
        let idx = count;
        storage[count] = PollFd::from_borrowed_fd(fd, PollFlags::IN);
        count += 1;
        Some(idx)
    } else {
        None
    };
    let ts = poll_timespec(timeout);
    match poll(&mut storage[..count], Some(&ts)) {
        Ok(n) if n > 0 => cancel_idx.is_some_and(|idx| {
            // A final cancellation byte can arrive with HUP. Let the reader
            // distinguish buffered data from EOF before dropping the fd.
            let ready = storage[idx].revents();
            !ready.contains(PollFlags::IN)
                && ready.intersects(PollFlags::HUP | PollFlags::ERR | PollFlags::NVAL)
        }),
        _ => false,
    }
}

pub struct Pending {
    process: NativeChild,
    cleanup: Cleanup,
    _signal: SignalGuard,
}

impl Pending {
    pub fn cleanup_snapshot(&self) -> Cleanup {
        self.cleanup.clone()
    }

    pub fn poll(&mut self) -> Result<bool, String> {
        poll_child(&mut self.process, &mut self.cleanup)
    }

    /// Wait up to `timeout` for child exit via the exit watch descriptor
    /// (`POLLIN`/`POLLHUP`) or `SIGCHLD` (`EINTR` from `poll(2)`), retiring the
    /// watch fd on readiness so subsequent waits never busy-spin.
    pub fn wait_event(&mut self, timeout: Duration) {
        if timeout.is_zero() {
            return;
        }
        let ts = poll_timespec(timeout);
        if let Some(ref fd) = self.process.exit_watch {
            let mut fds = [rustix::event::PollFd::new(fd, rustix::event::PollFlags::IN)];
            match rustix::event::poll(&mut fds, Some(&ts)) {
                Ok(n) if n > 0 => {
                    self.process.exit_watch = None;
                }
                Err(rustix::io::Errno::INTR) | Ok(_) => {}
                Err(_) => {
                    self.process.exit_watch = None;
                }
            }
        } else {
            let _ = rustix::event::poll(&mut [], Some(&ts));
        }
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        if !self.cleanup.pending || self.cleanup.custody_lost {
            return;
        }
        let _ = retire_child(&mut self.process, &mut self.cleanup);
        let deadline = Instant::now() + Duration::from_millis(100);
        while !self.cleanup.custody_lost {
            match self.poll() {
                Ok(true) | Err(_) => break,
                Ok(false) => {}
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            if remaining.is_zero() {
                break;
            }
            self.wait_event(remaining.min(Duration::from_millis(20)));
        }
    }
}

trait ChildOperations {
    fn observe(&mut self) -> Result<bool, String>;
    fn group_signal(&mut self, signal: Signal) -> GroupOutcome;
    fn wait_exit_grace(&mut self, grace: Duration);
    fn direct_kill(&mut self) -> String;
    fn reap(&mut self) -> Result<std::process::ExitStatus, String>;
}
struct NativeChild {
    child: Child,
    pid: Pid,
    exit_watch: Option<UnixStream>,
}
impl ChildOperations for NativeChild {
    fn observe(&mut self) -> Result<bool, String> {
        observe(self.pid)
    }
    fn group_signal(&mut self, signal: Signal) -> GroupOutcome {
        signal_group(self.pid, signal)
    }
    fn wait_exit_grace(&mut self, grace: Duration) {
        let _ = wait_for_exit_or_grace(self.pid, self.exit_watch.as_ref(), grace);
    }
    fn direct_kill(&mut self) -> String {
        match self.child.kill() {
            Ok(()) => "requested while direct PID reserved".into(),
            Err(e) => format!("request failed; exit still unproven: {e}"),
        }
    }
    fn reap(&mut self) -> Result<std::process::ExitStatus, String> {
        loop {
            match self.child.wait() {
                Ok(status) => return Ok(status),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(format!("direct reap failed; custody unknown: {e}")),
            }
        }
    }
}
fn lose_custody(cleanup: &mut Cleanup) {
    cleanup.custody_lost = true;
    cleanup.cleanup_unconfirmed = true;
    cleanup.pending = false;
}
fn poll_child(process: &mut impl ChildOperations, cleanup: &mut Cleanup) -> Result<bool, String> {
    if cleanup.direct_reaped {
        return Ok(true);
    }
    if cleanup.custody_lost {
        return Err("child custody lost; no further numeric operations permitted".into());
    }
    match process.observe() {
        Ok(false) => Ok(false),
        Ok(true) => match process.reap() {
            Ok(status) => {
                cleanup.direct_reaped = true;
                cleanup.pending = false;
                cleanup.direct_exit_code = status.code();
                cleanup.direct_exit_signal = status.signal();
                Ok(true)
            }
            Err(error) => {
                lose_custody(cleanup);
                Err(error)
            }
        },
        Err(error) => {
            lose_custody(cleanup);
            Err(error)
        }
    }
}

fn retire_child(process: &mut impl ChildOperations, cleanup: &mut Cleanup) -> Result<(), String> {
    if cleanup.direct_reaped || cleanup.custody_lost {
        return Ok(());
    }
    cleanup.exit_observed_before_signals = match process.observe() {
        Ok(exited) => exited,
        Err(error) => {
            lose_custody(cleanup);
            return Err(error);
        }
    };
    cleanup.original_group_term = Some(process.group_signal(Signal::TERM));
    if !cleanup.exit_observed_before_signals {
        process.wait_exit_grace(Duration::from_millis(5));
    }
    cleanup.original_group_kill = Some(process.group_signal(Signal::KILL));
    if !cleanup.exit_observed_before_signals {
        cleanup.direct_kill = Some(process.direct_kill());
    }
    if [
        cleanup.original_group_term.as_ref(),
        cleanup.original_group_kill.as_ref(),
    ]
    .into_iter()
    .flatten()
    .any(|value| !value.compatible_with_direct_retirement(cleanup.exit_observed_before_signals))
    {
        return Err("scoped group termination failed".into());
    }
    Ok(())
}

fn may_publish(cleanup: &Cleanup) -> bool {
    cleanup.may_publish()
}

fn interruption(
    deadline_started: Option<Instant>,
    deadline: Duration,
    cancelled: &mut impl FnMut() -> Result<bool, String>,
) -> Result<Option<&'static str>, String> {
    if cancelled()? {
        Ok(Some("cancelled"))
    } else if deadline_started.is_some_and(|started| started.elapsed() >= deadline) {
        Ok(Some("deadline exceeded"))
    } else {
        Ok(None)
    }
}

fn publish_candidate(
    candidate: Option<Discovery>,
    cleanup: &Cleanup,
    error: &mut Option<String>,
    stopped: &mut Option<&'static str>,
    mut final_check: impl FnMut() -> Result<Option<&'static str>, String>,
) -> Option<Discovery> {
    if stopped.is_none() {
        match final_check() {
            Ok(Some(reason)) => {
                *stopped = Some(reason);
                error.get_or_insert_with(|| format!("scan {reason}"));
            }
            Ok(None) => {}
            Err(value) => {
                error.get_or_insert(value);
            }
        }
    }
    if error.is_none() && stopped.is_none() && may_publish(cleanup) {
        candidate
    } else {
        None
    }
}

fn observe(pid: Pid) -> Result<bool, String> {
    loop {
        match process::waitid(
            WaitId::Pid(pid),
            WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
        ) {
            Ok(value) => return Ok(value.is_some()),
            Err(rustix::io::Errno::INTR) => continue,
            Err(error) => {
                return Err(format!(
                    "child observation failed; custody unknown: {error}"
                ));
            }
        }
    }
}

fn signal_group(pid: Pid, signal: Signal) -> GroupOutcome {
    match process::kill_process_group(pid, signal) {
        Ok(()) => GroupOutcome::Sent,
        Err(rustix::io::Errno::SRCH) => GroupOutcome::Absent,
        // Darwin's pgrp iteration skips zombies and may return EPERM when no
        // signalable member remains. Keep the actual ambiguous outcome. Only
        // separately observed exit + normal direct reap can qualify metadata;
        // this never establishes group-wide cleanup or changes live EPERM.
        Err(rustix::io::Errno::PERM) => GroupOutcome::PermissionDenied { errno: 1 },
        Err(error) => GroupOutcome::Failed {
            errno: error.raw_os_error(),
            error: error.to_string(),
        },
    }
}

fn drain(reader: &mut UnixStream, output: &mut Vec<u8>, limit: usize) -> Result<bool, String> {
    drain_bounded(
        reader,
        output,
        limit,
        "scan protocol or diagnostic byte bound exceeded",
        |error| format!("scan channel read failed: {error}"),
    )
    .map(|outcome| outcome.eof)
}

pub use hex_scan_supervisor::unix::stdin_cancellation_status;

pub fn run_with_cancel_fd(
    build: Build,
    bundle: Bundle,
    attempt: Attempt,
    deadline: Duration,
    wait_for_plugin: bool,
    mut cancel_fd: Option<BorrowedFd<'_>>,
    mut cancel_status: impl FnMut() -> Result<(bool, bool), String>,
) -> Result<(Report, Option<Pending>), String> {
    if deadline.is_zero() || deadline > Duration::from_secs(30) {
        return Err("scan deadline must be 1..30000 milliseconds".into());
    }
    let mut deadline_started = Some(Instant::now());
    let mut outgoing = protocol::request(&bundle, attempt)?;
    build.unchanged()?;
    bundle.unchanged()?;
    let (signal, signal_cancelled) = SignalGuard::register_sigchld_and_cancel()?;
    let cancel_disconnected = std::cell::Cell::new(false);
    let mut cancelled = || {
        if signal_cancelled.load(Ordering::Relaxed) {
            return Ok(true);
        }
        if cancel_disconnected.get() && !wait_for_plugin {
            return Ok(false);
        }
        let (is_cancelled, disconnected) = cancel_status()?;
        if disconnected {
            cancel_disconnected.set(true);
        }
        Ok(is_cancelled)
    };
    let (mut channel, peer) =
        UnixStream::pair().map_err(|e| format!("scan protocol unavailable: {e}"))?;
    let (mut stdout, out_peer) =
        UnixStream::pair().map_err(|e| format!("scan stdout unavailable: {e}"))?;
    let (mut stderr, err_peer) =
        UnixStream::pair().map_err(|e| format!("scan stderr unavailable: {e}"))?;
    for socket in [&channel, &stdout, &stderr] {
        socket
            .set_nonblocking(true)
            .map_err(|e| format!("scan nonblocking mode failed: {e}"))?;
    }
    let child = Command::new(&build.helper)
        .env_clear()
        .env("LANG", "C.UTF-8")
        .process_group(0)
        .stdin(Stdio::from(OwnedFd::from(peer)))
        .stdout(Stdio::from(OwnedFd::from(out_peer)))
        .stderr(Stdio::from(OwnedFd::from(err_peer)))
        .spawn()
        .map_err(|e| format!("trusted helper spawn failed: {e}"))?;
    let exit_watch = stdout.try_clone().ok();
    let pid = Pid::from_child(&child);
    let mut owner = Pending {
        process: NativeChild {
            child,
            pid,
            exit_watch,
        },
        cleanup: Cleanup {
            descendants: "unknown".into(),
            pending: true,
            ..Cleanup::default()
        },
        _signal: signal,
    };
    let _ = writeln!(std::io::stderr(), "mac scan: owned helper started");
    let mut sent = 0;
    let mut channel_eof = false;
    let mut stdout_eof = false;
    let mut stderr_eof = false;
    let mut incoming = Vec::new();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let mut executable = None;
    let mut identifier = None;
    let mut terminal_phase = false;
    let mut admission_notified = false;
    let mut staged = None;
    let mut stopped = None;
    let mut cause = None;
    let mut idle_poll_ms = CANCEL_POLL_MIN_MS;

    let work = (|| -> Result<(), String> {
        loop {
            let activity_before = (
                sent,
                incoming.len(),
                out.len(),
                err.len(),
                channel_eof,
                stdout_eof,
                stderr_eof,
                terminal_phase,
            );
            if let Some(reason) = interruption(deadline_started, deadline, &mut cancelled)? {
                stopped = Some(reason);
                return Err(format!("scan {reason}"));
            }
            if sent < outgoing.len() {
                let end = sent.saturating_add(16384).min(outgoing.len());
                match channel.write(&outgoing[sent..end]) {
                    Ok(0) => return Err("scan request channel closed".into()),
                    Ok(count) => sent += count,
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                        ) => {}
                    Err(e) => return Err(format!("scan request write failed: {e}")),
                }
                if terminal_phase && sent == outgoing.len() && !admission_notified {
                    admission_notified = true;
                    // An interactive scan can wait inside the native plug-in
                    // for a modal response. Cancellation still owns the child.
                    if wait_for_plugin {
                        deadline_started = None;
                    }
                    let _ = writeln!(std::io::stderr(), "mac scan: admission sent");
                }
            }
            let eof = drain(&mut channel, &mut incoming, protocol::FRAME_LIMIT)?;
            channel_eof |= eof;
            stdout_eof |= drain(&mut stdout, &mut out, DIAGNOSTIC_LIMIT)?;
            stderr_eof |= drain(&mut stderr, &mut err, DIAGNOSTIC_LIMIT)?;
            if staged.is_some() && !incoming.is_empty() {
                return Err("trailing data after terminal scan frame".into());
            }
            if let Some(length) = protocol::frame_length(&incoming)? {
                if incoming.len() > length {
                    return Err("duplicate or trailing scan frames".into());
                }
                if incoming.len() == length && !terminal_phase {
                    if sent != outgoing.len() {
                        return Err("preflight before complete request".into());
                    }
                    let preflight = protocol::preflight(&incoming, attempt, &bundle)?;
                    if let Some(reason) = interruption(deadline_started, deadline, &mut cancelled)?
                    {
                        stopped = Some(reason);
                        return Err(format!("scan {reason} before admission"));
                    }
                    let admitted = bundle.admit(&preflight.executable)?;
                    if let Some(reason) = interruption(deadline_started, deadline, &mut cancelled)?
                    {
                        stopped = Some(reason);
                        return Err(format!("scan {reason} during admission"));
                    }
                    outgoing = protocol::admission(&bundle, &admitted, attempt)?;
                    sent = 0;
                    executable = Some(admitted);
                    identifier = Some(preflight.identifier);
                    incoming.clear();
                    terminal_phase = true;
                } else if incoming.len() == length {
                    staged = Some(protocol::terminal(&incoming, attempt)?);
                    if wait_for_plugin {
                        deadline_started = Some(Instant::now());
                    }
                    incoming.clear();
                    let _ = writeln!(std::io::stderr(), "mac scan: terminal result received");
                }
            }
            match owner.process.observe() {
                Ok(true) => break,
                Ok(false) => {}
                Err(error) => {
                    lose_custody(&mut owner.cleanup);
                    return Err(error);
                }
            }
            if eof && staged.is_none() && (!terminal_phase || incoming.is_empty()) {
                return Err("scan protocol closed before terminal result".into());
            }
            let remaining = match deadline_started {
                Some(started) => match deadline.checked_sub(started.elapsed()) {
                    None | Some(Duration::ZERO) => continue,
                    Some(rem) => Some(rem),
                },
                None => None,
            };
            let activity_after = (
                sent,
                incoming.len(),
                out.len(),
                err.len(),
                channel_eof,
                stdout_eof,
                stderr_eof,
                terminal_phase,
            );
            let wait_slice = next_scan_poll_slice(
                &mut idle_poll_ms,
                activity_after != activity_before,
                cancel_fd.is_some(),
                remaining,
            );
            if cancel_disconnected.get() && !wait_for_plugin {
                cancel_fd = None;
            }
            let poll_disconnected = wait_scan_io_event(ScanIoWait {
                channel: &channel,
                read_channel: !channel_eof,
                write_channel: sent < outgoing.len(),
                stdout: &stdout,
                read_stdout: !stdout_eof,
                stderr: &stderr,
                read_stderr: !stderr_eof,
                cancel_fd,
                timeout: wait_slice,
            });
            if poll_disconnected && !wait_for_plugin {
                cancel_disconnected.set(true);
                cancel_fd = None;
            }
        }
        Ok(())
    })();
    if let Err(error) = work {
        cause = Some(error);
    }

    // Child PID is still unreaped here. Never signal after a reap/unknown state.
    if let Err(error) = retire_child(&mut owner.process, &mut owner.cleanup) {
        cause.get_or_insert(error);
    }
    let cleanup_deadline = Instant::now() + CLEANUP_BUDGET;
    while !owner.cleanup.custody_lost {
        match owner.poll() {
            Ok(true) => break,
            Ok(false) => {}
            Err(error) => {
                cause.get_or_insert(error);
                break;
            }
        }
        let Some(remaining) = cleanup_deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        if remaining.is_zero() {
            break;
        }
        owner.wait_event(remaining.min(Duration::from_millis(25)));
    }
    // Bounded final drains with early exit; EOF is not a prerequisite or descendant proof.
    for _ in 0..final_drain_passes(protocol::FRAME_LIMIT) {
        let before = (incoming.len(), out.len(), err.len());
        for result in [
            drain(&mut channel, &mut incoming, protocol::FRAME_LIMIT),
            drain(&mut stdout, &mut out, DIAGNOSTIC_LIMIT),
            drain(&mut stderr, &mut err, DIAGNOSTIC_LIMIT),
        ] {
            if let Err(error) = result {
                cause.get_or_insert(error);
            }
        }
        if (incoming.len(), out.len(), err.len()) == before {
            break;
        }
    }
    if owner.cleanup.custody_lost {
        cause.get_or_insert_with(|| {
            "scan custody lost; cleanup unconfirmed; no further signals or reaps".into()
        });
    } else if !owner.cleanup.direct_reaped {
        cause.get_or_insert_with(|| "scan cleanup pending; control owner retained".into());
    }
    if owner.cleanup.direct_exit_code != Some(0) {
        cause.get_or_insert_with(|| "native scan failed or crashed".into());
    }
    for result in [build.unchanged(), bundle.unchanged().map_err(String::from)] {
        if let Err(error) = result {
            cause.get_or_insert(error);
        }
    }
    if let Some(value) = &executable
        && let Err(error) = bundle.executable_unchanged(value)
    {
        cause.get_or_insert(String::from(error));
    }
    if sent != outgoing.len() {
        cause.get_or_insert_with(|| "incomplete scan request/admission".into());
    }
    if staged.is_some() && !incoming.is_empty() {
        cause.get_or_insert_with(|| "trailing data after terminal scan frame".into());
    }
    if staged.is_none() && terminal_phase && cause.is_none() {
        match protocol::terminal(&incoming, attempt) {
            Ok(value) => staged = Some(value),
            Err(error) => {
                cause = Some(error);
            }
        }
    }
    let discovery = publish_candidate(staged, &owner.cleanup, &mut cause, &mut stopped, || {
        interruption(deadline_started, deadline, &mut cancelled)
    });
    if discovery.is_none() && cause.is_none() {
        cause = Some("terminal scan result missing".into());
    }
    let cleanup = owner.cleanup.clone();
    let report = Report {
        profile: "explicit-user-trusted-macos-factory-only".into(),
        request: attempt.request,
        generation: attempt.generation,
        receipt_sha256: build.receipt_sha256,
        helper_sha256: build.helper_sha256,
        bundle,
        executable,
        bundle_identifier: identifier,
        discovery,
        interruption: stopped.map(str::to_owned),
        error: cause,
        stdout: String::from_utf8_lossy(&out).into_owned(),
        stderr: String::from_utf8_lossy(&err).into_owned(),
        cleanup,
    };
    if report.cleanup.pending {
        // Preserve the actual owner and its custody state, not just a report.
        Ok((report, Some(owner)))
    } else {
        Ok((report, None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::ExitStatus;

    struct Kernel {
        events: Vec<&'static str>,
        lost: bool,
        running: bool,
        denied: bool,
    }
    impl ChildOperations for Kernel {
        fn observe(&mut self) -> Result<bool, String> {
            self.events.push("observe");
            if self.lost {
                Err("injected ECHILD".into())
            } else {
                Ok(!self.running)
            }
        }
        fn group_signal(&mut self, signal: Signal) -> GroupOutcome {
            self.events.push(if signal == Signal::TERM {
                "group term"
            } else {
                "group kill"
            });
            if self.denied {
                GroupOutcome::PermissionDenied { errno: 1 }
            } else {
                GroupOutcome::Sent
            }
        }
        fn wait_exit_grace(&mut self, _grace: Duration) {}
        fn direct_kill(&mut self) -> String {
            self.events.push("direct kill");
            "requested".into()
        }
        fn reap(&mut self) -> Result<ExitStatus, String> {
            self.events.push("reap");
            Ok(ExitStatus::from_raw(0))
        }
    }
    #[test]
    fn lost_custody_is_terminal_without_further_pid_operations_or_metadata() {
        let mut kernel = Kernel {
            events: Vec::new(),
            lost: true,
            running: false,
            denied: false,
        };
        let mut cleanup = Cleanup {
            pending: true,
            descendants: "unknown".into(),
            ..Cleanup::default()
        };
        assert!(retire_child(&mut kernel, &mut cleanup).is_err());
        assert!(cleanup.custody_lost && cleanup.cleanup_unconfirmed && !cleanup.pending);
        assert!(!may_publish(&cleanup));
        assert!(retire_child(&mut kernel, &mut cleanup).is_ok());
        assert!(poll_child(&mut kernel, &mut cleanup).is_err());
        assert_eq!(kernel.events, ["observe"]);
    }
    #[test]
    fn reaping_is_exactly_once_and_ends_all_pid_and_group_operations() {
        let mut kernel = Kernel {
            events: Vec::new(),
            lost: false,
            running: false,
            denied: false,
        };
        let mut cleanup = Cleanup {
            pending: true,
            descendants: "unknown".into(),
            ..Cleanup::default()
        };
        retire_child(&mut kernel, &mut cleanup).expect("owned retirement");
        assert!(poll_child(&mut kernel, &mut cleanup).expect("owned reap"));
        assert!(may_publish(&cleanup));
        let trace = kernel.events.clone();
        retire_child(&mut kernel, &mut cleanup).expect("already reaped");
        assert!(poll_child(&mut kernel, &mut cleanup).expect("already reaped"));
        assert_eq!(kernel.events, trace);
        assert_eq!(
            trace,
            ["observe", "group term", "group kill", "observe", "reap"]
        );
    }

    #[test]
    fn zombie_group_denial_is_not_confused_with_live_permission_failure() {
        for running in [false, true] {
            let mut kernel = Kernel {
                events: Vec::new(),
                lost: false,
                running,
                denied: true,
            };
            let mut cleanup = Cleanup {
                pending: true,
                descendants: "unknown".into(),
                ..Cleanup::default()
            };
            assert_eq!(retire_child(&mut kernel, &mut cleanup).is_err(), running);
            kernel.running = false;
            assert!(poll_child(&mut kernel, &mut cleanup).expect("direct normal reap"));
            assert_eq!(may_publish(&cleanup), !running);
            assert!(matches!(
                cleanup.original_group_term,
                Some(GroupOutcome::PermissionDenied { errno: 1 })
            ));
            assert_eq!(cleanup.descendants, "unknown");
            assert_eq!(kernel.events.contains(&"direct kill"), running);
        }
    }

    #[test]
    fn cancellation_at_publication_wins_over_valid_metadata_and_normal_reap() {
        let candidate = Discovery {
            request: 1,
            sdk: hex_plugin_scan::SDK.into(),
            public_sdk: hex_plugin_scan::PUBLIC_SDK.into(),
            platform: "darwin-arm64".into(),
            factory_flags: 0,
            vendor: "original".into(),
            url: String::new(),
            email: String::new(),
            classes: Vec::new(),
        };
        let mut kernel = Kernel {
            events: Vec::new(),
            lost: false,
            running: false,
            denied: false,
        };
        let mut cleanup = Cleanup {
            pending: true,
            descendants: "unknown".into(),
            ..Cleanup::default()
        };
        retire_child(&mut kernel, &mut cleanup).expect("retire");
        assert!(poll_child(&mut kernel, &mut cleanup).expect("reap"));
        let mut error = None;
        let mut stopped = None;
        assert!(
            publish_candidate(Some(candidate), &cleanup, &mut error, &mut stopped, || Ok(
                Some("cancelled")
            ))
            .is_none()
        );
        assert_eq!(stopped, Some("cancelled"));
        assert_eq!(error.as_deref(), Some("scan cancelled"));
        assert!(
            may_publish(&cleanup),
            "the cancellation gate, not a failed reap, refused the record"
        );
    }

    #[test]
    fn retire_child_skips_exit_sleep_when_exit_was_already_observed() {
        let started = Instant::now();
        for _ in 0..8 {
            let mut kernel = Kernel {
                events: Vec::new(),
                lost: false,
                running: false,
                denied: false,
            };
            let mut cleanup = Cleanup {
                pending: true,
                descendants: "unknown".into(),
                ..Cleanup::default()
            };
            retire_child(&mut kernel, &mut cleanup).expect("already exited retire");
            assert!(cleanup.exit_observed_before_signals);
        }
        assert!(
            started.elapsed() < Duration::from_millis(25),
            "8 already-exited retirements should skip the 5 ms sleep (took {:?})",
            started.elapsed()
        );
    }

    #[test]
    fn wait_scan_io_event_and_exit_grace_wake_immediately_without_sleeping() {
        let (channel, channel_peer) = UnixStream::pair().expect("channel pair");
        let (stdout, _stdout_peer) = UnixStream::pair().expect("stdout pair");
        let (stderr, _stderr_peer) = UnixStream::pair().expect("stderr pair");
        let _ = channel_peer.shutdown(std::net::Shutdown::Write);
        drop(channel_peer);

        // Pipe EOF on an active channel wakes `poll(2)` immediately instead of
        // waiting out a long 5 s timeout.
        let started = Instant::now();
        wait_scan_io_event(ScanIoWait {
            channel: &channel,
            read_channel: true,
            write_channel: false,
            stdout: &stdout,
            read_stdout: true,
            stderr: &stderr,
            read_stderr: true,
            cancel_fd: None,
            timeout: Duration::from_secs(5),
        });
        assert!(
            started.elapsed() < Duration::from_millis(100),
            "wait_scan_io_event should wake immediately on channel EOF (took {:?})",
            started.elapsed()
        );

        // `wait_for_exit_or_grace` wakes immediately on child-pipe EOF/POLLIN
        // without sleeping through a 5 s grace window, and preserves unread bytes.
        let (mut watch, child_stdout) = UnixStream::pair().expect("watch pair");
        let mut child = Command::new("/bin/sh")
            .args(["-c", "printf 'unread-before-exit'"])
            .stdin(Stdio::null())
            .stdout(Stdio::from(OwnedFd::from(child_stdout)))
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn child with exit watch");
        let pid = Pid::from_child(&child);
        let started = Instant::now();
        let exited = wait_for_exit_or_grace(pid, Some(&watch), Duration::from_secs(5));
        let elapsed = started.elapsed();
        let _ = child.wait();
        assert!(exited, "child exit should be observed before grace timeout");
        assert!(
            elapsed < Duration::from_millis(250),
            "wait_for_exit_or_grace should wake immediately on child exit (took {elapsed:?})"
        );
        let mut preserved = Vec::new();
        std::io::Read::read_to_end(&mut watch, &mut preserved).expect("read preserved stdout");
        assert_eq!(preserved, b"unread-before-exit");

        // Quiet child that writes nothing still wakes immediately when it exits
        // and the OS closes its inherited socket end.
        let (quiet_watch, quiet_peer) = UnixStream::pair().expect("quiet watch pair");
        let mut quiet_child = Command::new("/usr/bin/true")
            .stdin(Stdio::null())
            .stdout(Stdio::from(OwnedFd::from(quiet_peer)))
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn quiet child");
        let quiet_pid = Pid::from_child(&quiet_child);
        let started = Instant::now();
        let quiet_exited =
            wait_for_exit_or_grace(quiet_pid, Some(&quiet_watch), Duration::from_secs(5));
        let quiet_elapsed = started.elapsed();
        let _ = quiet_child.wait();
        assert!(
            quiet_exited,
            "quiet child exit should be observed immediately"
        );
        assert!(
            quiet_elapsed < Duration::from_millis(250),
            "quiet child wait should wake immediately on pipe EOF (took {quiet_elapsed:?})"
        );
    }

    #[test]
    fn dropping_pending_owner_kills_and_reaps_process_group_helper() {
        let (signal, _) = SignalGuard::register_sigchld_and_cancel().expect("signal guard");
        let (exit_watch, out_peer) = UnixStream::pair().expect("exit watch");
        let child = Command::new("/bin/sleep")
            .arg("30")
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::from(OwnedFd::from(out_peer)))
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn helper");
        let pid = Pid::from_child(&child);
        let pending = Pending {
            process: NativeChild {
                child,
                pid,
                exit_watch: Some(exit_watch),
            },
            cleanup: Cleanup {
                descendants: "unknown".into(),
                pending: true,
                ..Cleanup::default()
            },
            _signal: signal,
        };
        drop(pending);
        assert_eq!(
            rustix::process::test_kill_process(pid),
            Err(rustix::io::Errno::SRCH),
            "dropping Pending must terminate and reap its process-group helper"
        );
    }

    #[test]
    fn wait_scan_io_event_wakes_on_cancel_fd_and_backoff_caps_idle_wakeups() {
        let mut backoff_ms = CANCEL_POLL_MIN_MS;
        let slices: Vec<u64> = (0..6)
            .map(|_| next_scan_poll_slice(&mut backoff_ms, false, true, None).as_millis() as u64)
            .collect();
        assert_eq!(slices, vec![10, 20, 40, 80, 160, 250]);
        assert_eq!(
            next_scan_poll_slice(&mut backoff_ms, true, true, Some(Duration::from_millis(5))),
            Duration::from_millis(5)
        );
        assert_eq!(backoff_ms, CANCEL_POLL_MIN_MS);

        let (ch_a, _ch_b) = UnixStream::pair().unwrap();
        let (out_a, _out_b) = UnixStream::pair().unwrap();
        let (err_a, _err_b) = UnixStream::pair().unwrap();
        for (send, close) in [(true, false), (true, true), (false, true)] {
            let (mut cancel_rx, mut cancel_tx) = UnixStream::pair().unwrap();
            if send {
                cancel_tx.write_all(b"x").unwrap();
            }
            if close {
                drop(cancel_tx);
            }
            let started = Instant::now();
            let disconnected = wait_scan_io_event(ScanIoWait {
                channel: &ch_a,
                read_channel: true,
                write_channel: false,
                stdout: &out_a,
                read_stdout: true,
                stderr: &err_a,
                read_stderr: true,
                cancel_fd: Some(cancel_rx.as_fd()),
                timeout: Duration::from_secs(2),
            });
            assert!(started.elapsed() < Duration::from_millis(100));
            let status = if disconnected {
                (false, true)
            } else {
                hex_scan_supervisor::unix::poll_fd_cancellation(&mut cancel_rx, false).unwrap()
            };
            assert_eq!(status, (send, !send), "send={send} close={close}");
        }
    }
}
