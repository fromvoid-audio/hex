//! Child process custody, waitable lease retirement, and bounded shutdown.
use super::*;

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
            Self::Owned(child, _) => child.try_wait(),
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
            Self::Owned(child, _) => child.wait(),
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

    /// Wait on a kernel event (`poll(2)` on a piped child fd when present, or
    /// signal-interruptible kernel `poll` up to `max_slice`) instead of
    /// sleeping via `channel::pause`. Returns `false` if the watched pipe
    /// reached EOF/`POLLHUP` so the caller stops re-polling a closed fd.
    #[cfg(unix)]
    fn wait_kernel_step(&self, watch_stdout: bool, until: Instant, max_slice: Duration) -> bool {
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return watch_stdout;
        }
        let slice = remaining.min(max_slice);
        let timeout = rustix::event::Timespec {
            tv_sec: i64::try_from(slice.as_secs()).unwrap_or(0),
            tv_nsec: i64::from(slice.subsec_nanos()),
        };
        if watch_stdout
            && let Self::Owned(child, _) = self
            && let Some(stdout) = child.stdout.as_ref()
        {
            let mut fds = [rustix::event::PollFd::new(
                stdout,
                rustix::event::PollFlags::IN,
            )];
            if rustix::event::poll(&mut fds, Some(&timeout)).is_ok() {
                let revents = fds[0].revents();
                if revents.contains(rustix::event::PollFlags::HUP)
                    || revents.contains(rustix::event::PollFlags::ERR)
                    || revents.contains(rustix::event::PollFlags::NVAL)
                {
                    return false;
                }
            }
            return true;
        }
        let _ = rustix::event::poll(&mut [], Some(&timeout));
        false
    }

    #[cfg(not(unix))]
    fn wait_kernel_step(&self, _watch_stdout: bool, until: Instant, _max_slice: Duration) -> bool {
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
        if let Some(status) = self.observe()? {
            return Ok(status);
        }
        let until = end_after(limit)?;
        let mut watch_stdout = true;
        loop {
            if let Some(status) = self.observe()? {
                return Ok(status);
            }
            if Instant::now() >= until {
                break;
            }
            watch_stdout = self.wait_kernel_step(watch_stdout, until, Duration::from_millis(5));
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
            watch_stdout =
                self.wait_kernel_step(watch_stdout, kill_until, Duration::from_millis(5));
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
        watch_stdout = child.wait_kernel_step(watch_stdout, until, Duration::from_millis(5));
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        self.cancel_native();
        let reaped = self
            .child
            .reap_bounded(Duration::from_millis(u64::from(self.retirement_ms))); // joining control/worker only; lost custody never retries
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
