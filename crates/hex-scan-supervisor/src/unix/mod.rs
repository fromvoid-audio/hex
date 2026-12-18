//! Shared Unix helper supervision, stdin cancellation polling, and direct-child
//! reaping for standalone scanner executables. Never imported by scan libraries.
use crate::{
    framing::FRAME_HEADER,
    io::{drain_bounded, final_drain_passes},
    signal::SignalGuard,
};
use rustix::process::{self, Pid, Signal, WaitId, WaitIdOptions};
use serde::Serialize;
use std::{
    io::{Read, Write},
    os::{
        fd::{AsFd, OwnedFd},
        unix::{net::UnixStream, process::CommandExt},
    },
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

/// Tracks process-group reaping state so `pending()` remains `true` until full
/// completion (both direct child and all process-group descendants reaped).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct GroupCleanupState {
    pub direct_reaped: bool,
    pub complete: bool,
    pub group_scoped: bool,
    pub descendants: usize,
    pub descendant_pids: Vec<i32>,
}

impl GroupCleanupState {
    pub fn new(group_scoped: bool) -> Self {
        Self {
            direct_reaped: false,
            complete: false,
            group_scoped,
            descendants: 0,
            descendant_pids: Vec::new(),
        }
    }

    pub fn record_direct_reaped(&mut self) {
        self.direct_reaped = true;
    }

    pub fn record_descendant(&mut self, pid: i32) {
        self.descendants += 1;
        self.descendant_pids.push(pid);
    }

    pub fn record_complete(&mut self) {
        self.complete = true;
    }

    pub fn is_complete(&self) -> bool {
        self.complete
    }

    pub fn is_pending(&self) -> bool {
        !self.complete
    }
}

/// Options controlling Unix helper supervision behavior.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SupervisionOptions {
    /// When `true`, parent stdin EOF/`POLLHUP` cancels the supervised helper.
    /// When `false` (default), explicit cancel bytes still cancel, while
    /// closed or `/dev/null` parent stdin does not spuriously abort the run.
    pub cancel_on_disconnect: bool,
}

/// Wait up to `grace` for `pid` to exit, waking immediately on `SIGCHLD`
/// (`EINTR` from `poll(2)`) instead of sleeping blindly. Returns `true` if
/// `pid` has already exited (ready to reap) before `grace` elapsed.
pub(crate) fn wait_for_exit_or_grace(pid: Pid, grace: Duration) -> bool {
    let deadline = Instant::now() + grace;
    loop {
        match process::waitid(
            WaitId::Pid(pid),
            WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
        ) {
            Ok(Some(_)) => return true,
            Err(rustix::io::Errno::INTR) => continue,
            Err(_) => return false,
            Ok(None) => {}
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return false;
        };
        if remaining.is_zero() {
            return false;
        }
        let timeout = rustix::event::Timespec {
            tv_sec: i64::try_from(remaining.as_secs()).unwrap_or(i64::MAX),
            tv_nsec: i64::from(remaining.subsec_nanos()),
        };
        // `SignalGuard::register_sigchld` ensures SIGCHLD interrupts `poll`
        // immediately instead of sleeping through the full grace window.
        let _ = rustix::event::poll(&mut [], Some(&timeout));
    }
}

/// Poll a readable file descriptor for cancellation without blocking or
/// mutating its flags. Any available byte (preventing split-read loss of
/// multi-byte words or single-byte cancel writes) or `POLLHUP`/EOF triggers
/// cancellation when `cancel_on_disconnect` is enabled.
///
/// Returns `(cancelled, disconnected)` where `disconnected` is `true` when the
/// descriptor has reached EOF or `POLLHUP`.
pub fn poll_fd_cancellation<Fd: AsFd + Read>(
    reader: &mut Fd,
    cancel_on_disconnect: bool,
) -> Result<(bool, bool), String> {
    let mut descriptors = [rustix::event::PollFd::new(
        &*reader,
        rustix::event::PollFlags::IN,
    )];
    let zero = rustix::event::Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    loop {
        match rustix::event::poll(&mut descriptors, Some(&zero)) {
            Ok(_) => break,
            Err(rustix::io::Errno::INTR) => continue,
            Err(_) => return Err("cancel poll failed".into()),
        }
    }
    let ready = descriptors[0].revents();
    if !ready.contains(rustix::event::PollFlags::IN) {
        let disconnected = ready.contains(rustix::event::PollFlags::HUP)
            || ready.contains(rustix::event::PollFlags::NVAL)
            || ready.contains(rustix::event::PollFlags::ERR);
        return Ok((
            cancel_on_disconnect && ready.contains(rustix::event::PollFlags::HUP),
            disconnected,
        ));
    }
    let mut buffer = [0_u8; 64];
    let count = loop {
        match reader.read(&mut buffer) {
            Ok(n) => break n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Err("cancel read failed".into()),
        }
    };
    // Any byte cancels (single-byte or split multi-byte writes); 0 bytes means
    // EOF/disconnect.
    let disconnected = count == 0;
    Ok((count != 0 || cancel_on_disconnect, disconnected))
}

pub fn fd_cancelled<Fd: AsFd + Read>(
    reader: &mut Fd,
    cancel_on_disconnect: bool,
) -> Result<bool, String> {
    poll_fd_cancellation(reader, cancel_on_disconnect).map(|(cancelled, _)| cancelled)
}

/// Poll stdin for cancellation, returning `(cancelled, disconnected)`.
/// When `disconnected` is `true`, stdin has reached EOF or `POLLHUP` and
/// callers that tolerate disconnected stdin should stop polling it.
pub fn stdin_cancellation_status(cancel_on_disconnect: bool) -> Result<(bool, bool), String> {
    let mut input = std::io::stdin();
    poll_fd_cancellation(&mut input, cancel_on_disconnect)
}

/// Poll stdin for cancellation. A terminal is optional; readiness polling never
/// changes its file flags.
pub fn stdin_cancelled(cancel_on_disconnect: bool) -> Result<bool, String> {
    stdin_cancellation_status(cancel_on_disconnect).map(|(cancelled, _)| cancelled)
}

pub(crate) fn drain(
    reader: &mut impl Read,
    bytes: &mut Vec<u8>,
    limit: usize,
) -> Result<crate::io::DrainOutcome, String> {
    drain_bounded(
        reader,
        bytes,
        limit,
        "IPC or diagnostic bound exceeded",
        |_| "pipe read failed".into(),
    )
}

struct HelperStream {
    stream: UnixStream,
    bytes: Vec<u8>,
    limit: usize,
    eof: bool,
}

impl HelperStream {
    fn new(stream: UnixStream, limit: usize) -> Self {
        Self {
            stream,
            bytes: Vec::new(),
            limit,
            eof: false,
        }
    }

    fn drain_into(&mut self, cause: &mut Option<String>) {
        if self.eof {
            return;
        }
        match drain(&mut self.stream, &mut self.bytes, self.limit) {
            Ok(outcome) => {
                if outcome.eof {
                    self.eof = true;
                }
            }
            Err(error) => *cause = Some(error),
        }
    }
}

fn wait_for_helper_activity(
    protocol: &HelperStream,
    stdout: &HelperStream,
    stderr: &HelperStream,
    need_write: bool,
    stdin: Option<&std::io::Stdin>,
    timeout: &rustix::event::Timespec,
) {
    use rustix::event::{PollFd, PollFlags};
    let mut wait_fds = [
        PollFd::new(&protocol.stream, PollFlags::empty()),
        PollFd::new(&protocol.stream, PollFlags::empty()),
        PollFd::new(&protocol.stream, PollFlags::empty()),
        PollFd::new(&protocol.stream, PollFlags::empty()),
    ];
    let mut count = 0_usize;
    let mut proto_flags = PollFlags::empty();
    if !protocol.eof {
        proto_flags |= PollFlags::IN;
    }
    if need_write {
        proto_flags |= PollFlags::OUT;
    }
    if !proto_flags.is_empty() {
        wait_fds[count] = PollFd::new(&protocol.stream, proto_flags);
        count += 1;
    }
    if !stdout.eof {
        wait_fds[count] = PollFd::new(&stdout.stream, PollFlags::IN);
        count += 1;
    }
    if !stderr.eof {
        wait_fds[count] = PollFd::new(&stderr.stream, PollFlags::IN);
        count += 1;
    }
    if let Some(stdin) = stdin {
        wait_fds[count] = PollFd::new(stdin, PollFlags::IN);
        count += 1;
    }
    let _ = rustix::event::poll(&mut wait_fds[..count], Some(timeout));
}

/// Platform-specific reaping and output strategy for the unified Unix
/// supervision loop.
pub(crate) trait SupervisionStrategy {
    type Cleanup;
    type Pending;

    fn prepare_platform(&self) -> Result<(), String>;
    fn unsupported_pid_pending(&self, child: Child) -> Self::Pending;
    fn terminate_and_pending(
        &self,
        child: Child,
        pid: Pid,
        exited: bool,
        cause: &mut Option<String>,
    ) -> Self::Pending;
    fn poll_pending(&self, pending: &mut Self::Pending) -> Result<bool, String>;
    fn cleanup_of(&self, pending: &Self::Pending) -> Self::Cleanup;
}

/// Captured streams, termination cause, and cleanup report returned by the
/// shared Unix helper runner.
pub(crate) struct RawOutput<C> {
    pub packet: Vec<u8>,
    pub stdout: String,
    pub stderr: String,
    pub cause: Option<String>,
    pub cleanup: C,
}

pub(crate) type SupervisedResult<C, P> = Result<(RawOutput<C>, Option<P>), String>;

pub(crate) struct SupervisedRequest<'a> {
    pub helper: &'a Path,
    pub module: &'a Path,
    pub request: u64,
    pub deadline: Duration,
    pub input: &'a [u8],
    pub max_packet: usize,
    pub options: SupervisionOptions,
}

/// Unified Unix helper supervision loop shared between Linux subreaper
/// supervision and macOS direct-child supervision.
pub(crate) fn run_supervised<S: SupervisionStrategy>(
    strategy: &S,
    req: SupervisedRequest<'_>,
) -> SupervisedResult<S::Cleanup, S::Pending> {
    let SupervisedRequest {
        helper,
        module,
        request,
        deadline,
        input,
        max_packet,
        options,
    } = req;
    let frame_limit = max_packet
        .checked_add(FRAME_HEADER)
        .ok_or("packet bound overflow")?;
    if input.len() > frame_limit {
        return Err("request capacity refused".into());
    }
    if deadline.is_zero() || deadline > Duration::from_secs(30) {
        return Err("deadline outside controlled bound".into());
    }
    // Re-establish waitable children even if our launcher inherited SIG_IGN or
    // SA_NOCLDWAIT. Audited safe flag registration installs a SIGCHLD handler
    // without NOCLDWAIT; no workspace unsafe or signal callback allocation.
    let _sigchld =
        SignalGuard::register_sigchld().map_err(|_| "waitable child disposition unavailable")?;
    strategy.prepare_platform()?;
    let (protocol, writer) = UnixStream::pair().map_err(|_| "protocol pair failed")?;
    let (stdout, out_writer) = UnixStream::pair().map_err(|_| "stdout pair failed")?;
    let (stderr, err_writer) = UnixStream::pair().map_err(|_| "stderr pair failed")?;
    for reader in [&protocol, &stdout, &stderr] {
        reader
            .set_nonblocking(true)
            .map_err(|_| "capture flags failed")?;
    }
    let started = Instant::now();
    let child = Command::new(helper)
        .arg(module)
        .arg(request.to_string())
        .env_clear()
        .env("LANG", "C.UTF-8")
        .process_group(0)
        .stdin(Stdio::from(OwnedFd::from(writer)))
        .stdout(Stdio::from(OwnedFd::from(out_writer)))
        .stderr(Stdio::from(OwnedFd::from(err_writer)))
        .spawn()
        .map_err(|_| "helper spawn failed")?;
    let pid = i32::try_from(child.id())
        .ok()
        .filter(|p| *p > 1)
        .and_then(Pid::from_raw);
    let Some(pid) = pid else {
        let pending = strategy.unsupported_pid_pending(child);
        let cleanup = strategy.cleanup_of(&pending);
        let output = RawOutput {
            packet: Vec::new(),
            stdout: String::new(),
            stderr: String::new(),
            cause: Some("unsupported child PID; owned lease retained".into()),
            cleanup,
        };
        return Ok((output, Some(pending)));
    };
    eprintln!("scanner: controlled helper started");
    let mut sent = 0;
    // Always close the child's write half once `input` has been sent,
    // including when `input.is_empty()`, so EOF-waiting helpers never hang.
    let mut write_closed = false;
    let mut stdin_disconnected = false;
    let mut protocol = HelperStream::new(protocol, frame_limit);
    let mut stdout = HelperStream::new(stdout, 64 * 1024);
    let mut stderr = HelperStream::new(stderr, 64 * 1024);
    let mut cause = None;
    let mut exited = false;
    let mut idle_poll_ms = IDLE_POLL_MIN_MS;
    loop {
        let activity_before = (
            sent,
            write_closed,
            protocol.bytes.len(),
            protocol.eof,
            stdout.bytes.len(),
            stdout.eof,
            stderr.bytes.len(),
            stderr.eof,
        );
        if sent < input.len() {
            let end = (sent + 16384).min(input.len());
            match protocol.stream.write(&input[sent..end]) {
                Ok(0) => cause = Some("request write closed".into()),
                Ok(n) => sent += n,
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => cause = Some(format!("request write failed: {e}")),
            }
        }
        if sent == input.len() && !write_closed {
            match protocol.stream.shutdown(std::net::Shutdown::Write) {
                Ok(()) => {}
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::NotConnected | std::io::ErrorKind::BrokenPipe
                    ) => {}
                Err(_) => cause = Some("request close failed".into()),
            }
            write_closed = true;
        }
        protocol.drain_into(&mut cause);
        stdout.drain_into(&mut cause);
        stderr.drain_into(&mut cause);
        if !stdin_disconnected {
            let mut stdin = std::io::stdin();
            match poll_fd_cancellation(&mut stdin, options.cancel_on_disconnect) {
                Ok((true, _)) => cause = Some("cancelled".into()),
                Ok((false, disconnected)) => {
                    if disconnected {
                        stdin_disconnected = true;
                    }
                }
                Err(error) => cause = Some(error),
            }
        }
        let remaining = deadline.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            cause = Some("deadline exceeded".into());
        }
        if cause.is_some() {
            break;
        }
        let waited = loop {
            match process::waitid(
                WaitId::Pid(pid),
                WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
            ) {
                Err(rustix::io::Errno::INTR) => continue,
                other => break other,
            }
        };
        match waited {
            Ok(Some(status)) => {
                exited = true;
                if sent != input.len() {
                    cause = Some("incomplete request refused".into());
                }
                if !status.exited() || status.exit_status() != Some(0) {
                    cause = Some("native helper failed or crashed".into());
                }
                break;
            }
            Ok(None) => {}
            Err(_) => {
                cause = Some("native observation failed".into());
                break;
            }
        }
        // Wait via `poll(2)` with bounded exponential backoff (2 ms -> 25 ms,
        // clamped to remaining deadline) so helper output, socket/pipe EOF,
        // stdin cancel, or SIGCHLD (`EINTR`) wakes the loop immediately while
        // idle slow scans avoid 500 Hz polling. Streams that already reached
        // EOF are excluded so closed pipes never cause `poll(2)` to busy-spin.
        let activity_after = (
            sent,
            write_closed,
            protocol.bytes.len(),
            protocol.eof,
            stdout.bytes.len(),
            stdout.eof,
            stderr.bytes.len(),
            stderr.eof,
        );
        let wait_slice = next_idle_poll_slice(
            &mut idle_poll_ms,
            activity_after != activity_before,
            remaining,
        );
        let timeout = rustix::event::Timespec {
            tv_sec: i64::try_from(wait_slice.as_secs()).unwrap_or(i64::MAX),
            tv_nsec: i64::from(wait_slice.subsec_nanos()),
        };
        let stdin = (!stdin_disconnected).then(std::io::stdin);
        wait_for_helper_activity(
            &protocol,
            &stdout,
            &stderr,
            sent < input.len(),
            stdin.as_ref(),
            &timeout,
        );
    }
    let mut pending = strategy.terminate_and_pending(child, pid, exited, &mut cause);
    let cleanup_deadline = Instant::now() + Duration::from_millis(500);
    let mut complete = false;
    loop {
        match strategy.poll_pending(&mut pending) {
            Ok(true) => {
                complete = true;
                break;
            }
            Ok(false) => {}
            Err(error) => {
                cause = Some(error);
                break;
            }
        }
        let Some(remaining) = cleanup_deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        if remaining.is_zero() {
            break;
        }
        let wait_slice = remaining.min(Duration::from_millis(25));
        let timeout = rustix::event::Timespec {
            tv_sec: i64::try_from(wait_slice.as_secs()).unwrap_or(i64::MAX),
            tv_nsec: i64::from(wait_slice.subsec_nanos()),
        };
        // Event-driven wait: SIGCHLD wakes `poll(2)` immediately with EINTR.
        let _ = rustix::event::poll(&mut [], Some(&timeout));
    }
    // Termination/reaping precedes final drain, including inherited pipes.
    for _ in 0..final_drain_passes(frame_limit) {
        let before = (protocol.bytes.len(), stdout.bytes.len(), stderr.bytes.len());
        protocol.drain_into(&mut cause);
        stdout.drain_into(&mut cause);
        stderr.drain_into(&mut cause);
        if (protocol.bytes.len(), stdout.bytes.len(), stderr.bytes.len()) == before {
            break;
        }
    }
    let cleanup = strategy.cleanup_of(&pending);
    if !complete {
        cause = Some("cleanup incomplete: owned lease retained".into());
    }
    let output = RawOutput {
        packet: protocol.bytes,
        stdout: String::from_utf8_lossy(&stdout.bytes).into_owned(),
        stderr: String::from_utf8_lossy(&stderr.bytes).into_owned(),
        cause,
        cleanup,
    };
    Ok((output, (!complete).then_some(pending)))
}

const IDLE_POLL_MIN_MS: u64 = 2;
const IDLE_POLL_MAX_MS: u64 = 25;

/// Compute the next `poll(2)` timeout for the supervision loop, resetting to
/// `IDLE_POLL_MIN_MS` whenever I/O progress occurs and doubling up to
/// `IDLE_POLL_MAX_MS` while idle, always clamped to `remaining`.
fn next_idle_poll_slice(
    idle_poll_ms: &mut u64,
    had_activity: bool,
    remaining: Duration,
) -> Duration {
    let slice_ms = if had_activity {
        *idle_poll_ms = IDLE_POLL_MIN_MS;
        IDLE_POLL_MIN_MS
    } else {
        let current = *idle_poll_ms;
        *idle_poll_ms = current.saturating_mul(2).min(IDLE_POLL_MAX_MS);
        current
    };
    remaining.min(Duration::from_millis(slice_ms))
}

mod direct;
pub use direct::{
    DirectCleanup, DirectOutput, DirectPending, run_direct_child, run_direct_child_with_options,
};
#[cfg(target_os = "linux")]
pub(crate) use direct::{TerminationScope, terminate_process_group_before_reap};

#[cfg(test)]
mod tests {
    use super::direct::{DirectChildStrategy, terminate_process_group_before_reap};
    use super::*;

    #[test]
    fn group_cleanup_state_stays_pending_after_direct_reap_until_descendants_complete() {
        let mut state = GroupCleanupState::new(true);
        assert!(state.is_pending());
        assert!(!state.direct_reaped);

        // Direct child exited and was reaped, but descendants in the process
        // group are still running (`waitpgid` returned `Ok(None)`).
        state.record_direct_reaped();
        assert!(state.direct_reaped);
        assert!(
            state.is_pending(),
            "cleanup must stay pending while process-group descendants remain unreaped"
        );

        // One descendant reaped, more still alive.
        state.record_descendant(4242);
        assert_eq!(state.descendants, 1);
        assert_eq!(state.descendant_pids, vec![4242]);
        assert!(state.is_pending());

        // `waitpgid` finally returned `ECHILD` — cleanup is now complete.
        state.record_complete();
        assert!(state.is_complete());
        assert!(!state.is_pending());
    }

    #[test]
    fn fd_cancelled_handles_single_byte_split_word_and_eof_disconnect() {
        // Quiet open channel does not cancel.
        let (mut reader, mut writer) = UnixStream::pair().unwrap();
        assert!(!fd_cancelled(&mut reader, true).unwrap());

        // Single-byte cancel signal (e.g. hex-plugin-catalog worker `&[1]`) cancels.
        writer.write_all(&[1]).unwrap();
        assert!(fd_cancelled(&mut reader, true).unwrap());
        assert!(!fd_cancelled(&mut reader, true).unwrap());

        // Fragmented first half of "cancel" ("can") cancels immediately instead
        // of draining stdin and losing cancellation.
        writer.write_all(b"can").unwrap();
        assert!(fd_cancelled(&mut reader, true).unwrap());

        // Closing the peer (POLLHUP / EOF) cancels when `cancel_on_disconnect`
        // is true, and stays false when `cancel_on_disconnect` is false.
        // Shut down the write half explicitly so parallel subprocess-spawning
        // tests cannot delay EOF during a transient fork-before-exec window.
        let _ = writer.shutdown(std::net::Shutdown::Write);
        drop(writer);
        assert!(!fd_cancelled(&mut reader, false).unwrap());
        assert!(fd_cancelled(&mut reader, true).unwrap());
    }

    #[test]
    fn fd_cancelled_retries_interrupted_read_without_failing_scan() {
        struct InterruptedOnce {
            inner: UnixStream,
            remaining_interrupts: usize,
        }

        impl AsFd for InterruptedOnce {
            fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
                self.inner.as_fd()
            }
        }

        impl Read for InterruptedOnce {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.remaining_interrupts > 0 {
                    self.remaining_interrupts -= 1;
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::Interrupted,
                        "simulated SIGCHLD EINTR",
                    ));
                }
                self.inner.read(buf)
            }
        }

        let (reader, mut writer) = UnixStream::pair().unwrap();
        writer.write_all(&[1]).unwrap();
        let mut flaky = InterruptedOnce {
            inner: reader,
            remaining_interrupts: 2,
        };
        assert!(fd_cancelled(&mut flaky, true).unwrap());
        assert_eq!(flaky.remaining_interrupts, 0);
    }

    #[test]
    fn detached_pgid_child_is_killed_and_reaped_promptly() {
        // Spawn a child that leaves its own process group (joining its parent's
        // process group via `setpgid(0, getpgid(getppid()))`, mirroring a
        // plugin/helper that detaches via `setpgid`/`setsid`) and then sleeps.
        // `DirectChildStrategy::terminate_and_pending` must escalate to direct
        // `child.kill()` on the unreaped `Child` handle instead of leaving it
        // alive forever.
        let mut child = Command::new("/usr/bin/python3")
            .arg("-c")
            .arg("import os, sys, time; os.setpgid(0, os.getpgid(os.getppid())); sys.stdout.write('ready\\n'); sys.stdout.flush(); time.sleep(30)")
            .process_group(0)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn python3 helper");
        let pid = Pid::from_raw(i32::try_from(child.id()).unwrap()).unwrap();
        let mut line = [0_u8; 6];
        child
            .stdout
            .as_mut()
            .expect("stdout pipe")
            .read_exact(&mut line)
            .expect("wait for detached child ready");
        assert_eq!(&line, b"ready\n");
        assert_ne!(
            process::getpgid(Some(pid)),
            Ok(pid),
            "test child must have left its initial process group"
        );

        let mut cause = Some("deadline exceeded".to_string());
        let mut pending = DirectChildStrategy.terminate_and_pending(child, pid, false, &mut cause);
        assert_eq!(cause.as_deref(), Some("deadline exceeded"));
        assert!(!pending.cleanup().group_signals_scoped);

        let start = Instant::now();
        let mut reaped = false;
        while start.elapsed() < Duration::from_millis(500) {
            if pending.poll().unwrap() {
                reaped = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(
            reaped,
            "detached-pgid child must be killed and reaped promptly"
        );
        assert!(pending.cleanup().direct_reaped);
        assert!(!pending.cleanup().pending);
    }

    #[test]
    fn direct_pending_drop_kills_and_reaps_unreaped_child() {
        let child = Command::new("/bin/sleep")
            .arg("30")
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sleep child");
        let pid = Pid::from_raw(i32::try_from(child.id()).unwrap()).unwrap();
        let pending = DirectPending {
            child,
            pid: Some(pid),
            direct_reaped: false,
            complete: false,
            group_scoped: true,
            custody_lost: false,
        };
        drop(pending);
        // After Drop completes, the direct child has been killed and reaped, so
        // waiting on its PID must fail with ECHILD.
        let wait_result = process::waitid(
            WaitId::Pid(pid),
            WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
        );
        assert!(
            matches!(wait_result, Err(rustix::io::Errno::CHILD)),
            "expected ECHILD after DirectPending::drop reaped child"
        );
    }

    #[test]
    fn empty_input_closes_child_write_half_for_immediate_eof() {
        use std::os::unix::fs::PermissionsExt;

        let dir = crate::test_temp::TestTempDir::new("hex-scan-supervisor-eof");
        let helper = dir.join("eof-helper.sh");
        std::fs::write(&helper, "#!/bin/sh\nexec /bin/cat >/dev/null\n").unwrap();
        let mut perms = std::fs::metadata(&helper).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&helper, perms).unwrap();

        // With `input.is_empty()`, the supervisor must still shut down the
        // write half of the protocol socket so an EOF-waiting child exits
        // immediately instead of hanging until deadline, and default
        // `cancel_on_disconnect: false` must not spuriously abort under a
        // closed or `/dev/null` parent stdin.
        let started = Instant::now();
        let (output, pending) = run_direct_child_with_options(
            &helper,
            Path::new("unused"),
            1,
            Duration::from_secs(2),
            &[],
            1024,
            SupervisionOptions::default(),
        )
        .expect("run empty-input helper");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "empty-input helper hung instead of receiving immediate EOF"
        );
        assert_eq!(output.cause, None, "unexpected failure: {:?}", output.cause);
        assert!(pending.is_none());
        assert!(output.cleanup.direct_reaped);
    }

    #[test]
    fn fast_exiting_helper_ignores_not_connected_on_write_shutdown() {
        use std::os::unix::fs::PermissionsExt;

        let dir = crate::test_temp::TestTempDir::new("hex-scan-supervisor-fast-exit");
        let helper = dir.join("fast-exit.sh");
        // Write reply directly to stdin (UnixStream::pair is full-duplex) and exit
        // immediately so the peer closes before or right as the parent calls
        // `protocol.shutdown(Shutdown::Write)`.
        std::fs::write(
            &helper,
            "#!/bin/sh\n/usr/bin/python3 -c 'import os; os.write(0, b\"ok\")'\n",
        )
        .unwrap();
        let mut perms = std::fs::metadata(&helper).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&helper, perms).unwrap();

        let (output, pending) = run_direct_child_with_options(
            &helper,
            Path::new("unused"),
            1,
            Duration::from_secs(2),
            &[],
            1024,
            SupervisionOptions::default(),
        )
        .expect("run fast-exiting helper");
        assert_eq!(output.cause, None, "unexpected failure: {:?}", output.cause);
        assert_eq!(output.packet, b"ok");
        assert!(pending.is_none());
        assert!(output.cleanup.direct_reaped);
    }

    #[test]
    fn cancellation_survives_direct_exit_during_term_grace() {
        let child = Command::new("/bin/sleep")
            .arg("30")
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pid = Pid::from_raw(i32::try_from(child.id()).unwrap()).unwrap();
        let mut cause = Some("cancelled".to_owned());
        let mut pending = DirectChildStrategy.terminate_and_pending(child, pid, false, &mut cause);
        assert!(wait_for_exit_or_grace(pid, Duration::from_millis(500)));
        assert!(pending.poll().unwrap());
        let cleanup = pending.cleanup();
        assert!(cleanup.direct_reaped && cleanup.group_signals_scoped && !cleanup.pending);
        assert_eq!(cause.as_deref(), Some("cancelled"));
    }

    #[test]
    fn direct_pending_latches_custody_lost_and_skips_kill_on_drop() {
        let mut child = Command::new("/usr/bin/true")
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn true child");
        let pid = Pid::from_raw(i32::try_from(child.id()).unwrap()).unwrap();
        let _ = child.wait().expect("reap externally to force ECHILD");

        assert!(!wait_for_exit_or_grace(pid, Duration::ZERO));
        let mut pending = DirectPending {
            child,
            pid: Some(pid),
            direct_reaped: false,
            complete: false,
            group_scoped: true,
            custody_lost: false,
        };
        let first = pending.poll();
        assert!(first.is_err());
        assert!(pending.custody_lost);
        assert_eq!(pending.poll().unwrap_err(), "direct child custody lost");
        // Drop must return cleanly without signaling a lost/recycled PID.
        drop(pending);
    }

    #[test]
    fn process_group_sigkill_terminates_sigterm_ignoring_descendant_after_direct_child_exits() {
        // Spawn a direct child in its own process group that spawns a grandchild
        // ignoring SIGTERM, reports the grandchild PID, and exits immediately.
        let mut child = Command::new("/usr/bin/python3")
            .arg("-c")
            .arg(
                "import os, subprocess, sys\n\
                 p = subprocess.Popen(\
                 ['/usr/bin/python3', '-c', \
                 'import signal, time; signal.signal(signal.SIGTERM, signal.SIG_IGN); time.sleep(30)'], \
                 stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)\n\
                 sys.stdout.write(f'{p.pid}\\n'); sys.stdout.flush()\n\
                 os._exit(0)\n",
            )
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn direct child");
        let pid = Pid::from_raw(i32::try_from(child.id()).unwrap()).unwrap();
        let mut raw_pid = String::new();
        child
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut raw_pid)
            .unwrap();
        let grandchild_raw: i32 = raw_pid.trim().parse().expect("grandchild pid");
        let grandchild = Pid::from_raw(grandchild_raw).unwrap();

        // Wait until direct child has definitely exited (still unreaped!).
        assert!(wait_for_exit_or_grace(pid, Duration::from_millis(500)));

        // terminate_process_group_before_reap must STILL send SIGKILL to the process group
        // even though the direct child already exited, killing the SIGTERM-ignoring grandchild.
        let mut cause = None;
        let scoped = terminate_process_group_before_reap(
            &mut child,
            pid,
            direct::TerminationScope::ProcessGroup {
                leader_exited: true,
            },
            &mut cause,
        );
        assert!(scoped);
        assert_eq!(cause, None);

        // Grandchild must terminate promptly (no orphan surviving SIGTERM).
        let deadline = Instant::now() + Duration::from_millis(500);
        let mut gone = false;
        while Instant::now() < deadline {
            if process::test_kill_process(grandchild) == Err(rustix::io::Errno::SRCH) {
                gone = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = child.wait();
        assert!(
            gone,
            "SIGTERM-ignoring descendant must be killed by group SIGKILL"
        );
    }

    #[test]
    fn poll_wait_skips_eof_streams_instead_of_spinning() {
        let (protocol_fd, proto_peer) = UnixStream::pair().unwrap();
        let (stdout_fd, out_peer) = UnixStream::pair().unwrap();
        let (stderr_fd, err_peer) = UnixStream::pair().unwrap();
        drop(out_peer);
        drop(err_peer);

        let mut protocol = HelperStream::new(protocol_fd, 1024);
        let mut stdout = HelperStream::new(stdout_fd, 1024);
        let mut stderr = HelperStream::new(stderr_fd, 1024);
        stdout.eof = true;
        stderr.eof = true;

        let timeout = rustix::event::Timespec {
            tv_sec: 0,
            tv_nsec: 15_000_000,
        };
        let started = Instant::now();
        wait_for_helper_activity(&protocol, &stdout, &stderr, false, None, &timeout);
        assert!(
            started.elapsed() >= Duration::from_millis(10),
            "closed stdout/stderr must not wake poll immediately (elapsed {:?})",
            started.elapsed()
        );

        // When all streams are EOF, poll still honors the bounded timeout without busy-spinning.
        drop(proto_peer);
        protocol.eof = true;
        let started_all_eof = Instant::now();
        wait_for_helper_activity(&protocol, &stdout, &stderr, false, None, &timeout);
        assert!(
            started_all_eof.elapsed() >= Duration::from_millis(10),
            "all-EOF poll must sleep for the bounded timeout (elapsed {:?})",
            started_all_eof.elapsed()
        );
    }

    #[test]
    fn idle_poll_backoff_grows_to_cap_resets_on_activity_and_clamps_to_deadline() {
        let mut backoff = IDLE_POLL_MIN_MS;
        let long = Duration::from_secs(10);
        assert_eq!(
            next_idle_poll_slice(&mut backoff, false, long),
            Duration::from_millis(2)
        );
        assert_eq!(
            next_idle_poll_slice(&mut backoff, false, long),
            Duration::from_millis(4)
        );
        assert_eq!(
            next_idle_poll_slice(&mut backoff, false, long),
            Duration::from_millis(8)
        );
        assert_eq!(
            next_idle_poll_slice(&mut backoff, false, long),
            Duration::from_millis(16)
        );
        assert_eq!(
            next_idle_poll_slice(&mut backoff, false, long),
            Duration::from_millis(25)
        );
        assert_eq!(
            next_idle_poll_slice(&mut backoff, false, long),
            Duration::from_millis(25)
        );
        // Clamp to remaining deadline.
        assert_eq!(
            next_idle_poll_slice(&mut backoff, false, Duration::from_millis(7)),
            Duration::from_millis(7)
        );
        // Reset on activity.
        assert_eq!(
            next_idle_poll_slice(&mut backoff, true, long),
            Duration::from_millis(2)
        );
        assert_eq!(backoff, IDLE_POLL_MIN_MS);
    }
}
