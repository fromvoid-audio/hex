//! Child process custody, waitable lease retirement, and bounded shutdown.
use super::*;

fn retry_eintr<T>(mut op: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    loop {
        match op() {
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            other => return other,
        }
    }
}

pub(crate) fn duration_to_ms_u32(duration: Duration) -> u32 {
    u32::try_from(duration.as_millis()).unwrap_or(u32::MAX)
}

pub(super) struct Lease {
    pub(super) child: ChildCustody,
    pub(super) channel: Channel,
    pub(super) cancellation: Cancellation,
    pub(super) shm: Option<Box<hex_shm_ring::HostRing>>,
    pub(super) retirement_ms: u32,
    #[cfg(test)]
    pub(super) reap_probe: Option<Arc<std::sync::atomic::AtomicI32>>,
}
// The process handle is consumed exactly once. Lost custody is terminal: even
// cleanup/Drop must not retry a numeric wait against a potentially reused PID.
pub(super) enum ChildCustody {
    Owned(Child, Option<deadline::Permit>),
    Reaped(ExitStatus),
    Lost(Arc<std::io::Error>),
}
impl ChildCustody {
    pub(super) fn forget_permit(&mut self) {
        if let Self::Owned(_, permit) = self
            && let Some(permit) = permit.take()
        {
            // A wait error or bounded reap timeout cannot prove the other
            // scheduling lane has exited. Keep its scalar reservation until
            // the application exits so permits are never oversubscribed.
            std::mem::forget(permit);
        }
    }

    pub(super) fn lose(&mut self, error: std::io::Error) -> Error {
        self.forget_permit();
        let source = Arc::new(error);
        *self = Self::Lost(Arc::clone(&source));
        Error::Custody(crate::CustodyError::Lost(source))
    }

    pub(super) fn kill(&mut self) {
        if let Self::Owned(child, _) = self {
            let _ = child.kill();
        }
    }

    pub(super) fn observe(&mut self) -> Result<Option<ExitStatus>> {
        let result = match self {
            Self::Owned(child, _) => retry_eintr(|| child.try_wait()),
            Self::Reaped(status) => return Ok(Some(*status)),
            Self::Lost(error) => {
                return Err(Error::Custody(crate::CustodyError::Lost(Arc::clone(error))));
            }
        };
        match result {
            Ok(Some(status)) => {
                *self = Self::Reaped(status);
                Ok(Some(status))
            }
            Ok(None) => Ok(None),
            Err(error) => Err(self.lose(error)),
        }
    }
    #[cfg(all(test, feature = "allocation-probe"))]
    pub(super) fn reap(&mut self) -> Result<ExitStatus> {
        let result = match self {
            Self::Owned(child, _) => retry_eintr(|| child.wait()),
            Self::Reaped(status) => return Ok(*status),
            Self::Lost(error) => {
                return Err(Error::Custody(crate::CustodyError::Lost(Arc::clone(error))));
            }
        };
        match result {
            Ok(status) => {
                *self = Self::Reaped(status);
                Ok(status)
            }
            Err(error) => Err(self.lose(error)),
        }
    }

    /// Wait on a kernel event (`poll(2)` on a piped child fd or explicit exit fd
    /// when present, falling back to a bounded kernel wait slice via
    /// `channel::pause`) instead of fixed sleep polling. Returns `false` if the
    /// watched descriptor reached EOF/`POLLHUP` so the caller stops re-polling a
    /// closed fd.
    #[cfg(unix)]
    fn wait_kernel_step(
        &self,
        watch_exit: bool,
        exit_fd: Option<std::os::fd::BorrowedFd<'_>>,
        until: Instant,
        max_slice: Duration,
    ) -> bool {
        use std::os::fd::AsFd;
        if Instant::now() >= until {
            return watch_exit;
        }
        if watch_exit {
            let watched = match self {
                Self::Owned(child, _) => child
                    .stdout
                    .as_ref()
                    .map(|stdout| (stdout.as_fd(), rustix::event::PollFlags::IN))
                    .or_else(|| exit_fd.map(|fd| (fd, rustix::event::PollFlags::IN))),
                _ => None,
            };
            if let Some(entry) = watched {
                return matches!(
                    crate::channel::wait_fds_slice(&[entry], until, max_slice),
                    crate::channel::FdWaitOutcome::TimedOut
                        | crate::channel::FdWaitOutcome::Interrupted
                );
            }
        }
        pause(until);
        false
    }

    #[cfg(not(unix))]
    fn wait_kernel_step(
        &self,
        _watch_exit: bool,
        _exit_fd: Option<()>,
        until: Instant,
        _max_slice: Duration,
    ) -> bool {
        pause(until);
        false
    }

    pub(super) fn reap_bounded(&mut self, limit: Duration) -> Result<ExitStatus> {
        let kill_grace = limit.clamp(Duration::from_millis(25), Duration::from_millis(250));
        self.reap_bounded_with_grace(limit, kill_grace)
    }

    pub(super) fn reap_bounded_with_grace(
        &mut self,
        limit: Duration,
        kill_grace: Duration,
    ) -> Result<ExitStatus> {
        self.reap_bounded_with_grace_and_exit_fd(limit, kill_grace, None)
    }

    #[cfg(unix)]
    fn reap_bounded_with_grace_and_exit_fd(
        &mut self,
        limit: Duration,
        kill_grace: Duration,
        exit_fd: Option<std::os::fd::BorrowedFd<'_>>,
    ) -> Result<ExitStatus> {
        if let Some(status) = self.observe()? {
            return Ok(status);
        }
        let until = end_after(limit)?;
        let mut watch_exit = true;
        loop {
            if let Some(status) = self.observe()? {
                return Ok(status);
            }
            if Instant::now() >= until {
                break;
            }
            watch_exit =
                self.wait_kernel_step(watch_exit, exit_fd, until, Duration::from_millis(5));
        }
        // Escalate to SIGKILL once the bounded retirement window expires,
        // then allow a short bounded kernel reap grace instead of blocking forever.
        self.kill();
        let kill_until = end_after(kill_grace)?;
        loop {
            if let Some(status) = self.observe()? {
                return Ok(status);
            }
            if Instant::now() >= kill_until {
                // Match `ChildCustody::lose`: an unconfirmed child exit must
                // not release its RT deadline permit early.
                self.forget_permit();
                return Err(Error::Timeout);
            }
            watch_exit =
                self.wait_kernel_step(watch_exit, exit_fd, kill_until, Duration::from_millis(5));
        }
    }

    #[cfg(not(unix))]
    fn reap_bounded_with_grace_and_exit_fd(
        &mut self,
        limit: Duration,
        kill_grace: Duration,
        exit_fd: Option<()>,
    ) -> Result<ExitStatus> {
        if let Some(status) = self.observe()? {
            return Ok(status);
        }
        let until = end_after(limit)?;
        let mut watch_exit = true;
        loop {
            if let Some(status) = self.observe()? {
                return Ok(status);
            }
            if Instant::now() >= until {
                break;
            }
            watch_exit =
                self.wait_kernel_step(watch_exit, exit_fd, until, Duration::from_millis(5));
        }
        self.kill();
        let kill_until = end_after(kill_grace)?;
        loop {
            if let Some(status) = self.observe()? {
                return Ok(status);
            }
            if Instant::now() >= kill_until {
                self.forget_permit();
                return Err(Error::Timeout);
            }
            watch_exit =
                self.wait_kernel_step(watch_exit, exit_fd, kill_until, Duration::from_millis(5));
        }
    }
}
impl Lease {
    pub(super) fn cancel_native(&self) {
        self.cancellation.cancel_on_control();
        if let Some(shm) = &self.shm {
            shm.set_fault();
        }
        self.channel.close();
    }

    /// Wait up to 1 ms (capped at `until`) while a controller metadata query is
    /// `Pending`, waking immediately on socket readability or peer/child exit
    /// (`POLLHUP`/`POLLERR`) rather than fixed sleep polling. Returns `false`
    /// once a watched descriptor closes so callers stop re-polling a closed fd.
    pub(super) fn wait_pending_step(&self, watch_exit: bool, until: Instant) -> bool {
        #[cfg(unix)]
        {
            use std::os::fd::AsFd;
            if Instant::now() >= until {
                return watch_exit;
            }
            if !watch_exit {
                pause(until);
                return false;
            }
            let mut exit_fds = [
                self.cancellation.stream.as_fd(),
                self.cancellation.stream.as_fd(),
            ];
            let mut exit_count = 1usize;
            if let ChildCustody::Owned(child, _) = &self.child
                && let Some(stdout) = child.stdout.as_ref()
            {
                exit_fds[1] = stdout.as_fd();
                exit_count = 2;
            }
            crate::channel::wait_channel_and_exit_fds(
                self.channel.as_fd(),
                &exit_fds[..exit_count],
                until,
                Duration::from_millis(1),
            ) != crate::channel::FdWaitOutcome::Closed
        }
        #[cfg(not(unix))]
        {
            let _ = watch_exit;
            pause(until);
            false
        }
    }
}
pub(super) fn wait(
    child: &mut ChildCustody,
    until: Instant,
    check: &mut impl FnMut() -> Result<()>,
) -> Result<ExitStatus> {
    let mut watch_stdout = true;
    loop {
        check()?;
        match child.observe() {
            Ok(Some(s)) => return Ok(s),
            Ok(None) => {}
            Err(e) => return Err(e),
        }
        if Instant::now() >= until {
            return Err(Error::Timeout);
        }
        watch_stdout = child.wait_kernel_step(watch_stdout, None, until, Duration::from_millis(5));
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        self.cancel_native();
        let limit = Duration::from_millis(u64::from(self.retirement_ms));
        let kill_grace = limit.clamp(Duration::from_millis(25), Duration::from_millis(250));
        #[cfg(unix)]
        let reaped = {
            use std::os::fd::AsFd;
            // Bound draining of stale nonblocking shortcut bytes queued before drop
            // so an adversarial peer streaming continuously cannot stall `Drop` or
            // bypass bounded SIGKILL. On overflow, fall back to `exit_fd = None`.
            const MAX_CANCEL_DRAIN_READS: usize = 64;
            let mut drain = [0_u8; 16];
            let mut drained_cleanly = false;
            for _ in 0..MAX_CANCEL_DRAIN_READS {
                match self.cancellation.stream.as_ref().read(&mut drain) {
                    Ok(0) => {
                        drained_cleanly = true;
                        break;
                    }
                    Ok(_) => continue,
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        drained_cleanly = true;
                        break;
                    }
                    Err(_) => break,
                }
            }
            let exit_fd = drained_cleanly.then(|| self.cancellation.stream.as_fd());
            self.child
                .reap_bounded_with_grace_and_exit_fd(limit, kill_grace, exit_fd)
        };
        #[cfg(not(unix))]
        let reaped = self.child.reap_bounded_with_grace(limit, kill_grace);
        #[cfg(test)]
        if let Some(probe) = &self.reap_probe {
            let code = match &reaped {
                Ok(status) => status.code().unwrap_or(-1),
                Err(_) => -2,
            };
            probe.store(code, Ordering::Release);
        }
        let _ = reaped;
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::process::ExitStatusExt;

    fn dummy_lease() -> (Lease, UnixStream, UnixStream) {
        let (host_stream, peer_stream) = UnixStream::pair().unwrap();
        let channel = Channel::new(host_stream).unwrap();
        let PreparationCancellation { token, receiver } =
            PreparationCancellation::new_on_control().unwrap();
        let lease = Lease {
            child: ChildCustody::Reaped(ExitStatus::from_raw(0)),
            channel,
            cancellation: token,
            shm: None,
            retirement_ms: 20,
            reap_probe: None,
        };
        (lease, peer_stream, receiver)
    }

    #[test]
    fn wait_pending_step_wakes_on_channel_readiness_and_exit_fd_close() {
        let (lease, mut peer_stream, cancel_peer) = dummy_lease();

        // Bounded timeout while both peer descriptors remain open and silent.
        let timeout_start = Instant::now();
        let keep_watching = lease.wait_pending_step(true, timeout_start + Duration::from_millis(5));
        assert!(keep_watching);
        assert!(timeout_start.elapsed() < Duration::from_millis(100));

        // Immediate wakeup when the audio socket receives data.
        peer_stream.write_all(&[1_u8]).unwrap();
        let ready_start = Instant::now();
        let still_live = lease.wait_pending_step(true, ready_start + Duration::from_secs(2));
        assert!(still_live);
        assert!(
            ready_start.elapsed() < Duration::from_millis(100),
            "channel readability must wake wait_pending_step immediately"
        );

        // Immediate wakeup and dead-fd disarm when the peer exit/cancellation socket closes.
        let (lease2, _peer2, cancel_peer2) = dummy_lease();
        drop(cancel_peer2);
        let close_start = Instant::now();
        let watch_after_close =
            lease2.wait_pending_step(true, close_start + Duration::from_secs(2));
        assert!(
            !watch_after_close,
            "peer exit_fd close must return false so callers stop re-polling a dead fd"
        );
        assert!(
            close_start.elapsed() < Duration::from_millis(100),
            "peer exit_fd close must wake wait_pending_step immediately"
        );

        drop(cancel_peer);
    }

    #[test]
    fn dropping_probe_preparation_failure_kills_and_reaps_child_without_zombie() {
        let child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = rustix::process::Pid::from_raw(child.id() as i32).unwrap();
        let failure = PreparationFailure::probe(
            Error::Cancelled,
            ChildCustody::Owned(child, None),
            Duration::from_millis(200),
        );
        // Dropping `PreparationFailure` directly (without `finish_on_control`) must
        // kill and reap the probe child instead of leaving a zombie process behind.
        drop(failure);
        assert_eq!(
            rustix::process::test_kill_process(pid),
            Err(rustix::io::Errno::SRCH),
            "dropped ChildCustody must reap its probe child (no zombie remaining)"
        );
    }

    #[test]
    fn retry_eintr_retries_interrupted_and_propagates_terminal_errors() {
        let mut attempts = 0usize;
        let ok = retry_eintr(|| {
            attempts += 1;
            if attempts < 3 {
                Err(std::io::Error::from(std::io::ErrorKind::Interrupted))
            } else {
                Ok(42_u32)
            }
        });
        assert_eq!(ok.unwrap(), 42);
        assert_eq!(attempts, 3);

        let err = retry_eintr::<u32>(|| {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "denied",
            ))
        })
        .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn lease_drop_completes_promptly_when_cancellation_peer_floods_stream() {
        let (lease, _peer_channel, mut cancel_peer) = dummy_lease();
        // Queue more than MAX_CANCEL_DRAIN_READS * 16 bytes into the peer stream
        // so the drain cap triggers instead of looping unboundedly.
        let payload = [0xAA_u8; 4096];
        let _ = cancel_peer.write(&payload);
        let started = Instant::now();
        drop(lease);
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "Lease::drop must remain bounded when cancellation socket is flooded"
        );
    }
}
