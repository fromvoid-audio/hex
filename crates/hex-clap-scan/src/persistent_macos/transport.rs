//! Bounded-deadline stdin/stdout pipe transport, EOF-sentinel child reaping,
//! and bounded stderr capture for `PersistentClapSession`.

use super::*;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::io::Write;
use std::{
    io::Read,
    process::Child,
    time::{Duration, Instant},
};

impl PersistentClapSession {
    pub(super) fn round_trip(&mut self, frame: Vec<u8>) -> Result<Vec<u8>, PersistentError> {
        let deadline = Instant::now() + self.command_timeout;
        match self.write_all_deadline(&frame, deadline) {
            Ok(()) => {}
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            Err(IoDeadlineErr::TimedOut) => {
                self.kill_and_reap(SessionPhase::TimedOut);
                return Err(PersistentError::TimedOut {
                    direct_reaped: self.direct_reaped,
                    stderr: self.captured_stderr.clone(),
                });
            }
            Err(IoDeadlineErr::Broken) => {
                self.kill_and_reap(SessionPhase::Crashed);
                return Err(PersistentError::Crashed {
                    direct_reaped: self.direct_reaped,
                    exit_code: self.exit_status.and_then(|s| s.code()),
                    stderr: self.captured_stderr.clone(),
                });
            }
        }

        let mut hdr = [0u8; 12];
        match self.read_exact_deadline(&mut hdr, deadline) {
            Ok(()) => {}
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            Err(IoDeadlineErr::TimedOut) => {
                self.kill_and_reap(SessionPhase::TimedOut);
                return Err(PersistentError::TimedOut {
                    direct_reaped: self.direct_reaped,
                    stderr: self.captured_stderr.clone(),
                });
            }
            Err(IoDeadlineErr::Broken) => {
                self.kill_and_reap(SessionPhase::Crashed);
                return Err(PersistentError::Crashed {
                    direct_reaped: self.direct_reaped,
                    exit_code: self.exit_status.and_then(|s| s.code()),
                    stderr: self.captured_stderr.clone(),
                });
            }
        }
        if &hdr[..8] != RESP_MAGIC {
            self.kill_and_reap(SessionPhase::Crashed);
            return Err(PersistentError::Protocol(
                "invalid response frame magic".into(),
            ));
        }
        let len_bytes: [u8; 4] = hdr[8..12]
            .try_into()
            .map_err(|_| PersistentError::Protocol("header width".into()))?;
        let payload_len = u32::from_le_bytes(len_bytes) as usize;
        if !(18..=MAX_FRAME_PAYLOAD).contains(&payload_len) {
            self.kill_and_reap(SessionPhase::Crashed);
            return Err(PersistentError::Protocol(
                "response payload length outside bounds".into(),
            ));
        }

        let mut payload = vec![0u8; payload_len];
        match self.read_exact_deadline(&mut payload, deadline) {
            Ok(()) => Ok(payload),
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            Err(IoDeadlineErr::TimedOut) => {
                self.kill_and_reap(SessionPhase::TimedOut);
                Err(PersistentError::TimedOut {
                    direct_reaped: self.direct_reaped,
                    stderr: self.captured_stderr.clone(),
                })
            }
            Err(IoDeadlineErr::Broken) => {
                self.kill_and_reap(SessionPhase::Crashed);
                Err(PersistentError::Crashed {
                    direct_reaped: self.direct_reaped,
                    exit_code: self.exit_status.and_then(|s| s.code()),
                    stderr: self.captured_stderr.clone(),
                })
            }
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn write_all_deadline(&mut self, data: &[u8], deadline: Instant) -> Result<(), IoDeadlineErr> {
        let Some(stdin) = self.stdin.as_mut() else {
            return Err(IoDeadlineErr::Broken);
        };
        let mut offset = 0usize;
        while offset < data.len() {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Err(IoDeadlineErr::TimedOut);
            };
            let ready = poll_fd(stdin, rustix::event::PollFlags::OUT, remaining)?;
            if ready.contains(rustix::event::PollFlags::ERR)
                || ready.contains(rustix::event::PollFlags::HUP)
                || ready.contains(rustix::event::PollFlags::NVAL)
            {
                return Err(IoDeadlineErr::Broken);
            }
            if !ready.contains(rustix::event::PollFlags::OUT) {
                return Err(IoDeadlineErr::TimedOut);
            }
            let end = (offset + PIPE_CHUNK_LIMIT).min(data.len());
            match stdin.write(&data[offset..end]) {
                Ok(0) => return Err(IoDeadlineErr::Broken),
                Ok(n) => offset += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return Err(IoDeadlineErr::Broken),
            }
        }
        Ok(())
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    fn write_all_deadline(&mut self, _: &[u8], _: Instant) -> Result<(), IoDeadlineErr> {
        Err(IoDeadlineErr::Broken)
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn read_exact_deadline(
        &mut self,
        buf: &mut [u8],
        deadline: Instant,
    ) -> Result<(), IoDeadlineErr> {
        let Some(stdout) = self.stdout.as_mut() else {
            return Err(IoDeadlineErr::Broken);
        };
        let mut offset = 0usize;
        while offset < buf.len() {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Err(IoDeadlineErr::TimedOut);
            };
            let ready = poll_fd(stdout, rustix::event::PollFlags::IN, remaining)?;
            if ready.contains(rustix::event::PollFlags::IN) {
                match stdout.read(&mut buf[offset..]) {
                    Ok(0) => return Err(IoDeadlineErr::Broken),
                    Ok(n) => offset += n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => return Err(IoDeadlineErr::Broken),
                }
            } else if ready.contains(rustix::event::PollFlags::HUP)
                || ready.contains(rustix::event::PollFlags::ERR)
                || ready.contains(rustix::event::PollFlags::NVAL)
            {
                return Err(IoDeadlineErr::Broken);
            } else {
                return Err(IoDeadlineErr::TimedOut);
            }
        }
        Ok(())
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    fn read_exact_deadline(&mut self, _: &mut [u8], _: Instant) -> Result<(), IoDeadlineErr> {
        Err(IoDeadlineErr::Broken)
    }

    pub(super) fn wait_or_kill_and_reap(&mut self, grace: Duration) -> (bool, Option<i32>) {
        let mut stdout = self.stdout.take();
        let Some(mut child) = self.child.take() else {
            return (self.direct_reaped, self.exit_status.and_then(|s| s.code()));
        };
        let status = wait_child_with_eof_sentinel(&mut child, stdout.as_mut(), grace);
        drop(stdout);
        match status {
            Ok(st) => {
                self.direct_reaped = true;
                self.exit_status = Some(st);
            }
            Err(_) => {
                self.direct_reaped = false;
                self.exit_status = None;
            }
        }
        self.collect_stderr();
        (self.direct_reaped, self.exit_status.and_then(|s| s.code()))
    }

    pub(super) fn kill_and_reap(&mut self, terminal: SessionPhase) {
        self.stdin = None;
        self.stdout = None;
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            match wait_child_eintr(&mut child) {
                Ok(st) => {
                    self.direct_reaped = true;
                    self.exit_status = Some(st);
                }
                Err(_) => {
                    self.direct_reaped = false;
                    self.exit_status = None;
                }
            }
        }
        self.collect_stderr();
        self.phase = terminal;
        self.clear_gui_state();
    }

    pub(super) fn collect_stderr(&mut self) {
        if let Some(handle) = self.stderr_reader.take()
            && let Ok(bytes) = handle.join()
        {
            self.captured_stderr = String::from_utf8_lossy(&bytes).into_owned();
        }
    }
}

enum IoDeadlineErr {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    TimedOut,
    Broken,
}

fn wait_child_eintr(child: &mut Child) -> std::io::Result<std::process::ExitStatus> {
    loop {
        match child.wait() {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            other => return other,
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn try_wait_child_eintr(child: &mut Child) -> std::io::Result<Option<std::process::ExitStatus>> {
    loop {
        match child.try_wait() {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            other => return other,
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(super) fn wait_child_with_eof_sentinel<Fd: std::os::fd::AsFd + Read>(
    child: &mut Child,
    mut sentinel: Option<&mut Fd>,
    grace: Duration,
) -> std::io::Result<std::process::ExitStatus> {
    let deadline = Instant::now() + grace;
    let mut sentinel_eof = sentinel.is_none();
    let mut post_eof_yielded = false;
    let mut discard = [0u8; 256];
    loop {
        match try_wait_child_eintr(child) {
            Ok(Some(st)) => return Ok(st),
            Ok(None) => {}
            Err(_) => {
                let _ = child.kill();
                return wait_child_eintr(child);
            }
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            let _ = child.kill();
            return wait_child_eintr(child);
        };
        if remaining.is_zero() {
            let _ = child.kill();
            return wait_child_eintr(child);
        }
        if !sentinel_eof && let Some(fd) = sentinel.as_deref_mut() {
            match poll_fd(fd, rustix::event::PollFlags::IN, remaining) {
                Ok(ready) => {
                    if ready.contains(rustix::event::PollFlags::IN) {
                        match fd.read(&mut discard) {
                            Ok(0) => sentinel_eof = true,
                            Ok(_) => {}
                            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                            Err(_) => sentinel_eof = true,
                        }
                    } else if ready.intersects(
                        rustix::event::PollFlags::HUP
                            | rustix::event::PollFlags::ERR
                            | rustix::event::PollFlags::NVAL,
                    ) {
                        sentinel_eof = true;
                    }
                }
                Err(IoDeadlineErr::TimedOut) => {}
                Err(IoDeadlineErr::Broken) => sentinel_eof = true,
            }
            continue;
        }
        if !post_eof_yielded {
            post_eof_yielded = true;
            std::thread::yield_now();
            continue;
        }
        let slice = remaining.min(Duration::from_millis(1));
        let ts = rustix::event::Timespec {
            tv_sec: i64::try_from(slice.as_secs()).unwrap_or(i64::MAX),
            tv_nsec: i64::from(slice.subsec_nanos()),
        };
        let _ = rustix::event::poll(&mut [], Some(&ts));
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(super) fn wait_child_with_eof_sentinel<Fd>(
    child: &mut Child,
    _sentinel: Option<&mut Fd>,
    _grace: Duration,
) -> std::io::Result<std::process::ExitStatus> {
    let _ = child.kill();
    wait_child_eintr(child)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn poll_fd<Fd: std::os::fd::AsFd>(
    fd: &Fd,
    events: rustix::event::PollFlags,
    timeout: Duration,
) -> Result<rustix::event::PollFlags, IoDeadlineErr> {
    let deadline = Instant::now() + timeout;
    let mut fds = [rustix::event::PollFd::new(fd, events)];
    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or(IoDeadlineErr::TimedOut)?;
        let ts = rustix::event::Timespec {
            tv_sec: remaining.as_secs().min(i64::MAX as u64) as i64,
            tv_nsec: i64::from(remaining.subsec_nanos()),
        };
        match rustix::event::poll(&mut fds, Some(&ts)) {
            Ok(0) => return Err(IoDeadlineErr::TimedOut),
            Ok(_) => return Ok(fds[0].revents()),
            Err(rustix::io::Errno::INTR) => continue,
            Err(_) => return Err(IoDeadlineErr::Broken),
        }
    }
}

pub(super) fn read_bounded_stderr(pipe: Option<&mut impl Read>) -> Vec<u8> {
    let Some(reader) = pipe else {
        return Vec::new();
    };
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                let remaining = MAX_STDERR_BYTES.saturating_sub(buf.len());
                if remaining > 0 {
                    buf.extend_from_slice(&chunk[..n.min(remaining)]);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    buf
}
