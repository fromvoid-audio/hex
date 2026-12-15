//! Bounded macOS Seatbelt (`/usr/bin/sandbox-exec`) containment for CLAP helper
//! processes (`#2524`), with fail-closed pre-launch validation and direct child
//! reaping (`unsafe_code = "forbid"`).
//!
//! This module does not claim App Sandbox/XPC provisioning or hostile same-UID
//! executed-byte binding; it enforces and verifies an explicit Seatbelt profile
//! denying filesystem reads outside allowed roots, all filesystem writes,
//! network sockets, IPC sockets/Mach lookups, and descendant fork/exec escapes.

use crate::hash;
use std::{
    fmt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::{io::Read, time::Instant};

pub const DEFAULT_SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";
pub const MAX_ALLOWED_ROOTS: usize = 16;
pub const MAX_CANARY_OUTPUT_BYTES: usize = 64 * 1024;
pub const MAX_CONTAINMENT_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContainmentError {
    UnsupportedPlatform,
    MissingSandboxBinary(PathBuf),
    InvalidPath(String),
    TooManyAllowedRoots,
    InvalidTimeout,
    SpawnFailed(String),
    TimedOut { direct_reaped: bool },
    OutputLimitExceeded { direct_reaped: bool },
}

impl fmt::Display for ContainmentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedPlatform => {
                write!(f, "macos seatbelt containment is unsupported here")
            }
            Self::MissingSandboxBinary(p) => {
                write!(f, "containment binary unavailable: {}", p.display())
            }
            Self::InvalidPath(msg) => write!(f, "invalid containment path: {msg}"),
            Self::TooManyAllowedRoots => write!(f, "too many allowed containment roots"),
            Self::InvalidTimeout => write!(f, "containment timeout must be positive and bounded"),
            Self::SpawnFailed(msg) => write!(f, "containment spawn failed: {msg}"),
            Self::TimedOut { direct_reaped } => {
                write!(
                    f,
                    "contained child timed out (direct_reaped={direct_reaped})"
                )
            }
            Self::OutputLimitExceeded { direct_reaped } => write!(
                f,
                "contained child exceeded output ceiling (direct_reaped={direct_reaped})"
            ),
        }
    }
}

impl std::error::Error for ContainmentError {}

/// Explicit macOS Seatbelt containment policy for one contained execution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MacosContainmentPolicy {
    pub sandbox_exec: PathBuf,
    pub allowed_read_roots: Vec<PathBuf>,
    pub timeout: Duration,
    pub max_output_bytes: usize,
}

impl MacosContainmentPolicy {
    pub fn new(allowed_read_roots: Vec<PathBuf>) -> Self {
        Self {
            sandbox_exec: PathBuf::from(DEFAULT_SANDBOX_EXEC),
            allowed_read_roots,
            timeout: Duration::from_secs(5),
            max_output_bytes: MAX_CANARY_OUTPUT_BYTES,
        }
    }

    pub fn validate(&self, executable: &Path) -> Result<(PathBuf, Vec<PathBuf>), ContainmentError> {
        if !cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            return Err(ContainmentError::UnsupportedPlatform);
        }
        if self.timeout.is_zero() || self.timeout > MAX_CONTAINMENT_TIMEOUT {
            return Err(ContainmentError::InvalidTimeout);
        }
        if self.allowed_read_roots.len() > MAX_ALLOWED_ROOTS {
            return Err(ContainmentError::TooManyAllowedRoots);
        }
        validate_safe_path(&self.sandbox_exec, "sandbox_exec")?;
        if !self.sandbox_exec.is_file() {
            return Err(ContainmentError::MissingSandboxBinary(
                self.sandbox_exec.clone(),
            ));
        }
        validate_safe_path(executable, "executable")?;
        let canonical_exec = executable
            .canonicalize()
            .map_err(|e| ContainmentError::InvalidPath(format!("executable: {e}")))?;
        validate_safe_path(&canonical_exec, "canonical executable")?;

        let mut canonical_roots = Vec::with_capacity(self.allowed_read_roots.len());
        for root in &self.allowed_read_roots {
            validate_safe_path(root, "allowed_read_root")?;
            let canon = root
                .canonicalize()
                .map_err(|e| ContainmentError::InvalidPath(format!("allowed_read_root: {e}")))?;
            validate_safe_path(&canon, "canonical allowed_read_root")?;
            canonical_roots.push(canon);
        }
        Ok((canonical_exec, canonical_roots))
    }

    /// Build a deterministic Seatbelt profile denying filesystem writes, reads
    /// outside allowed roots, all network operations, IPC, and descendant forks.
    pub fn render_profile(&self, executable: &Path) -> Result<String, ContainmentError> {
        self.render_profile_with_executable_roots(executable, &[])
    }

    /// Like [`Self::render_profile`], additionally permitting `file-map-executable`
    /// (for in-process `dlopen` of controlled `.clap` modules) solely under
    /// `executable_roots`, each of which must lie within `allowed_read_roots`.
    /// `process-exec` remains limited strictly to `executable`.
    pub fn render_profile_with_executable_roots(
        &self,
        executable: &Path,
        executable_roots: &[PathBuf],
    ) -> Result<String, ContainmentError> {
        self.render_profile_for_canonical(executable, executable_roots)
            .map(|(profile, _)| profile)
    }

    /// Canonicalize `executable` once and return both the rendered Seatbelt
    /// profile and that exact canonical path so callers never re-canonicalize
    /// between profile rendering and `Command::new`.
    pub(crate) fn render_profile_for_canonical(
        &self,
        executable: &Path,
        executable_roots: &[PathBuf],
    ) -> Result<(String, PathBuf), ContainmentError> {
        let (canonical_exec, canonical_roots) = self.validate(executable)?;
        if executable_roots.len() > MAX_ALLOWED_ROOTS {
            return Err(ContainmentError::TooManyAllowedRoots);
        }
        let mut canonical_exec_roots = Vec::with_capacity(executable_roots.len());
        for root in executable_roots {
            validate_safe_path(root, "executable_root")?;
            let canon = root
                .canonicalize()
                .map_err(|e| ContainmentError::InvalidPath(format!("executable_root: {e}")))?;
            validate_safe_path(&canon, "canonical executable_root")?;
            if !canonical_roots
                .iter()
                .any(|allowed| canon.starts_with(allowed))
            {
                return Err(ContainmentError::InvalidPath(
                    "executable_root must lie within allowed_read_roots".into(),
                ));
            }
            canonical_exec_roots.push(canon);
        }
        let mut profile = String::new();
        profile.push_str("(version 1)\n");
        profile.push_str("(deny default)\n");
        profile.push_str("(deny network*)\n");
        profile.push_str("(deny process-fork)\n");
        profile.push_str("(deny ipc-posix-shm*)\n");
        profile.push_str("(deny ipc-sysv*)\n");
        profile.push_str("(deny mach-lookup)\n");
        profile.push_str("(deny file-write*)\n");
        profile.push_str("(allow sysctl-read)\n");
        profile.push_str("(allow process-info* (target self))\n");
        profile.push_str("(allow signal (target self))\n");
        profile.push_str("(allow process-exec (literal \"");
        profile.push_str(&canonical_exec.to_string_lossy());
        profile.push_str("\"))\n");
        profile.push_str("(allow file-read* (literal \"");
        profile.push_str(&canonical_exec.to_string_lossy());
        profile.push_str("\"))\n");
        profile.push_str("(allow file-map-executable (literal \"");
        profile.push_str(&canonical_exec.to_string_lossy());
        profile.push_str("\") (subpath \"/usr/lib\") (subpath \"/System/Library\")");
        for root in &canonical_exec_roots {
            profile.push_str(" (subpath \"");
            profile.push_str(&root.to_string_lossy());
            profile.push_str("\")");
        }
        profile.push_str(")\n");
        profile.push_str(
            "(allow file-read* \
             (literal \"/\") \
             (subpath \"/usr/lib\") \
             (subpath \"/System/Library\") \
             (subpath \"/private/var/db/dyld\") \
             (literal \"/dev/null\") \
             (literal \"/dev/random\") \
             (literal \"/dev/urandom\"))\n",
        );
        // Allow directory traversal metadata along ancestors without granting data reads.
        profile.push_str("(allow file-read-metadata)\n");
        for root in &canonical_roots {
            profile.push_str("(allow file-read* (subpath \"");
            profile.push_str(&root.to_string_lossy());
            profile.push_str("\"))\n");
        }
        Ok((profile, canonical_exec))
    }
}

/// Retained outcome of one directly-reaped contained child process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MacosContainmentReceipt {
    pub profile_sha256: String,
    pub exit_code: Option<i32>,
    pub success: bool,
    pub direct_reaped: bool,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Launch `executable` inside macOS Seatbelt (`sandbox-exec`), enforce bounded
/// wall-clock and output ceilings, and directly wait/reap the child process.
pub fn run_contained(
    policy: &MacosContainmentPolicy,
    executable: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
) -> Result<MacosContainmentReceipt, ContainmentError> {
    let (profile, canonical_exec) = policy.render_profile_for_canonical(executable, &[])?;
    let profile_sha256 = hash(profile.as_bytes());

    let mut cmd = Command::new(&policy.sandbox_exec);
    cmd.env_clear()
        .arg("-p")
        .arg(&profile)
        .arg(&canonical_exec)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    for (k, v) in envs {
        cmd.env(k, v);
    }

    let child = cmd
        .spawn()
        .map_err(|e| ContainmentError::SpawnFailed(e.to_string()))?;
    let (status, stdout, stderr, overflow) =
        run_child_with_poll(child, policy.max_output_bytes, policy.timeout)?;
    if overflow {
        return Err(ContainmentError::OutputLimitExceeded {
            direct_reaped: true,
        });
    }

    Ok(MacosContainmentReceipt {
        profile_sha256,
        exit_code: status.code(),
        success: status.success(),
        direct_reaped: true,
        stdout,
        stderr,
    })
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn retry_eintr<T>(mut op: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    loop {
        match op() {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            other => return other,
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
struct PipeCapture<R> {
    pipe: Option<R>,
    buf: Vec<u8>,
    overflow: bool,
    eof: bool,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
impl<R: Read> PipeCapture<R> {
    fn new(pipe: Option<R>) -> Self {
        let eof = pipe.is_none();
        Self {
            pipe,
            buf: Vec::new(),
            overflow: false,
            eof,
        }
    }

    fn drain_event(&mut self, revents: rustix::event::PollFlags, chunk: &mut [u8], limit: usize) {
        if let Some(pipe) = self.pipe.as_mut() {
            drain_one_poll_event(
                pipe,
                revents,
                chunk,
                &mut self.buf,
                limit,
                &mut self.overflow,
                &mut self.eof,
            );
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn run_child_with_poll(
    mut child: std::process::Child,
    cap: usize,
    timeout: Duration,
) -> Result<(std::process::ExitStatus, Vec<u8>, Vec<u8>, bool), ContainmentError> {
    use rustix::event::{Timespec, poll};

    let mut stdout = PipeCapture::new(child.stdout.take());
    let mut stderr = PipeCapture::new(child.stderr.take());
    let mut post_eof_yielded = false;
    let mut chunk = [0u8; 16 * 1024];

    let deadline = Instant::now() + timeout;
    let status = loop {
        match retry_eintr(|| child.try_wait()) {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(e) => {
                let _ = child.kill();
                let _ = retry_eintr(|| child.wait());
                return Err(ContainmentError::SpawnFailed(e.to_string()));
            }
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            let _ = child.kill();
            let reaped = retry_eintr(|| child.wait()).is_ok();
            return Err(ContainmentError::TimedOut {
                direct_reaped: reaped,
            });
        };
        if remaining.is_zero() {
            let _ = child.kill();
            let reaped = retry_eintr(|| child.wait()).is_ok();
            return Err(ContainmentError::TimedOut {
                direct_reaped: reaped,
            });
        }

        if stdout.eof && stderr.eof {
            // Both pipes have closed; yield once to catch an immediately
            // completing exit, then wait in bounded poll slices without
            // busy-spinning on stale closed descriptors.
            if !post_eof_yielded {
                post_eof_yielded = true;
                std::thread::yield_now();
                continue;
            }
            let slice = remaining.min(Duration::from_millis(1));
            let ts = Timespec {
                tv_sec: i64::try_from(slice.as_secs()).unwrap_or(i64::MAX),
                tv_nsec: i64::from(slice.subsec_nanos()),
            };
            let _ = poll(&mut [], Some(&ts));
            continue;
        }

        let slice = remaining.min(Duration::from_millis(25));
        let ts = Timespec {
            tv_sec: i64::try_from(slice.as_secs()).unwrap_or(i64::MAX),
            tv_nsec: i64::from(slice.subsec_nanos()),
        };
        let (out_revents, err_revents) = match poll_pipe_pair(
            stdout.pipe.as_ref().filter(|_| !stdout.eof),
            stderr.pipe.as_ref().filter(|_| !stderr.eof),
            &ts,
        ) {
            PollPipePair::Empty | PollPipePair::Timeout | PollPipePair::Interrupted => continue,
            PollPipePair::Ready(out_r, err_r) => (out_r, err_r),
            PollPipePair::Error => {
                stdout.eof = true;
                stderr.eof = true;
                continue;
            }
        };

        if let Some(revents) = out_revents {
            stdout.drain_event(revents, &mut chunk, cap);
        }
        if let Some(revents) = err_revents {
            stderr.drain_event(revents, &mut chunk, cap);
        }
        if stdout.overflow || stderr.overflow {
            let _ = child.kill();
            let reaped = retry_eintr(|| child.wait()).is_ok();
            return Err(ContainmentError::OutputLimitExceeded {
                direct_reaped: reaped,
            });
        }
    };

    // Bounded nonblocking post-exit pipe drain: avoids blocking forever if a
    // descendant inherited the pipe write end while still collecting buffered
    // output written just before exit.
    let post_exit_deadline = Instant::now()
        + deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(50));
    drain_pipes_bounded(
        &mut stdout,
        &mut stderr,
        &mut chunk,
        cap,
        post_exit_deadline,
    );

    Ok((
        status,
        stdout.buf,
        stderr.buf,
        stdout.overflow || stderr.overflow,
    ))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn run_child_with_poll(
    mut child: std::process::Child,
    _cap: usize,
    _timeout: Duration,
) -> Result<(std::process::ExitStatus, Vec<u8>, Vec<u8>, bool), ContainmentError> {
    let _ = child.kill();
    let _ = child.wait();
    Err(ContainmentError::UnsupportedPlatform)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn drain_one_poll_event(
    pipe: &mut impl Read,
    revents: rustix::event::PollFlags,
    chunk: &mut [u8],
    buf: &mut Vec<u8>,
    limit: usize,
    overflow: &mut bool,
    eof: &mut bool,
) {
    use rustix::event::PollFlags;
    if revents.contains(PollFlags::IN) {
        match pipe.read(chunk) {
            Ok(0) => *eof = true,
            Ok(n) => append_bounded(buf, &chunk[..n], limit, overflow),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => *eof = true,
        }
    } else if revents.intersects(PollFlags::HUP | PollFlags::ERR | PollFlags::NVAL) {
        *eof = true;
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn append_bounded(buf: &mut Vec<u8>, data: &[u8], limit: usize, overflow: &mut bool) {
    if buf.len().saturating_add(data.len()) > limit {
        *overflow = true;
        let remaining = limit.saturating_sub(buf.len());
        buf.extend_from_slice(&data[..remaining]);
    } else {
        buf.extend_from_slice(data);
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
enum PollPipePair {
    Empty,
    Timeout,
    Interrupted,
    Ready(
        Option<rustix::event::PollFlags>,
        Option<rustix::event::PollFlags>,
    ),
    Error,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn poll_pipe_pair(
    stdout: Option<&std::process::ChildStdout>,
    stderr: Option<&std::process::ChildStderr>,
    ts: &rustix::event::Timespec,
) -> PollPipePair {
    use rustix::event::{PollFd, PollFlags, poll};
    match (stdout, stderr) {
        (Some(out_p), Some(err_p)) => {
            let mut fds = [
                PollFd::new(out_p, PollFlags::IN),
                PollFd::new(err_p, PollFlags::IN),
            ];
            match poll(&mut fds, Some(ts)) {
                Ok(0) => PollPipePair::Timeout,
                Err(rustix::io::Errno::INTR) => PollPipePair::Interrupted,
                Ok(_) => PollPipePair::Ready(Some(fds[0].revents()), Some(fds[1].revents())),
                Err(_) => PollPipePair::Error,
            }
        }
        (Some(out_p), None) => {
            let mut fds = [PollFd::new(out_p, PollFlags::IN)];
            match poll(&mut fds, Some(ts)) {
                Ok(0) => PollPipePair::Timeout,
                Err(rustix::io::Errno::INTR) => PollPipePair::Interrupted,
                Ok(_) => PollPipePair::Ready(Some(fds[0].revents()), None),
                Err(_) => PollPipePair::Error,
            }
        }
        (None, Some(err_p)) => {
            let mut fds = [PollFd::new(err_p, PollFlags::IN)];
            match poll(&mut fds, Some(ts)) {
                Ok(0) => PollPipePair::Timeout,
                Err(rustix::io::Errno::INTR) => PollPipePair::Interrupted,
                Ok(_) => PollPipePair::Ready(None, Some(fds[0].revents())),
                Err(_) => PollPipePair::Error,
            }
        }
        (None, None) => PollPipePair::Empty,
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn drain_pipes_bounded(
    stdout: &mut PipeCapture<std::process::ChildStdout>,
    stderr: &mut PipeCapture<std::process::ChildStderr>,
    chunk: &mut [u8],
    cap: usize,
    deadline: Instant,
) {
    use rustix::event::Timespec;

    while (!stdout.eof || !stderr.eof) && !stdout.overflow && !stderr.overflow {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let ts = Timespec {
            tv_sec: i64::try_from(remaining.as_secs()).unwrap_or(i64::MAX),
            tv_nsec: i64::from(remaining.subsec_nanos()),
        };
        let (out_revents, err_revents) = match poll_pipe_pair(
            stdout.pipe.as_ref().filter(|_| !stdout.eof),
            stderr.pipe.as_ref().filter(|_| !stderr.eof),
            &ts,
        ) {
            PollPipePair::Empty | PollPipePair::Timeout | PollPipePair::Error => break,
            PollPipePair::Interrupted => continue,
            PollPipePair::Ready(out_r, err_r) => (out_r, err_r),
        };
        if let Some(revents) = out_revents {
            stdout.drain_event(revents, chunk, cap);
        }
        if let Some(revents) = err_revents {
            stderr.drain_event(revents, chunk, cap);
        }
    }
}

fn validate_safe_path(path: &Path, label: &str) -> Result<(), ContainmentError> {
    if !path.is_absolute() {
        return Err(ContainmentError::InvalidPath(format!(
            "{label} must be absolute"
        )));
    }
    let text = path
        .to_str()
        .ok_or_else(|| ContainmentError::InvalidPath(format!("{label} must be valid UTF-8")))?;
    if text.is_empty()
        || text.len() > 2048
        || text
            .bytes()
            .any(|b| b < 32 || b == 127 || b == b'"' || b == b'\\')
    {
        return Err(ContainmentError::InvalidPath(format!(
            "{label} contains forbidden Seatbelt characters"
        )));
    }
    Ok(())
}

#[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
mod tests {
    use super::*;
    use crate::test_temp::TestTempDir;
    use std::{
        fs,
        io::Write,
        net::{TcpListener, UdpSocket},
        os::unix::net::UnixListener,
    };

    const CANARY_ENV: &str = "HEX_CLAP_SEATBELT_CANARY_MODE";

    fn run_canary_child_if_requested() -> bool {
        let Ok(mode) = std::env::var(CANARY_ENV) else {
            return false;
        };
        match mode.as_str() {
            "read_allowed" => {
                let target = std::env::var("HEX_CLAP_CANARY_PATH").unwrap();
                let bytes = fs::read(target).expect("allowed root read must succeed");
                print!("ok:{}", bytes.len());
            }
            "read_denied" => {
                let target = std::env::var("HEX_CLAP_CANARY_PATH").unwrap();
                match fs::read(target) {
                    Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                        print!("denied");
                    }
                    other => panic!("expected PermissionDenied for outside read, got {other:?}"),
                }
            }
            "write_denied" => {
                let target = std::env::var("HEX_CLAP_CANARY_PATH").unwrap();
                match fs::write(target, b"escape") {
                    Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                        print!("denied");
                    }
                    other => panic!("expected PermissionDenied for write, got {other:?}"),
                }
            }
            "network_denied" => {
                let tcp = TcpListener::bind("127.0.0.1:0");
                let udp = UdpSocket::bind("127.0.0.1:0");
                match (tcp, udp) {
                    (Err(e1), Err(e2))
                        if e1.kind() == std::io::ErrorKind::PermissionDenied
                            && e2.kind() == std::io::ErrorKind::PermissionDenied =>
                    {
                        print!("denied");
                    }
                    other => panic!("expected PermissionDenied for TCP/UDP, got {other:?}"),
                }
            }
            "fork_denied" => match Command::new("/usr/bin/true").status() {
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                    print!("denied");
                }
                Err(e) if e.raw_os_error() == Some(1) => {
                    print!("denied");
                }
                other => panic!("expected fork/exec denial, got {other:?}"),
            },
            "ipc_denied" => {
                let sock = std::env::var("HEX_CLAP_CANARY_PATH").unwrap();
                match UnixListener::bind(sock) {
                    Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                        print!("denied");
                    }
                    other => panic!("expected PermissionDenied for Unix IPC socket, got {other:?}"),
                }
            }
            "flood_output" => {
                let chunk = vec![b'X'; 4096];
                let mut stdout = std::io::stdout().lock();
                for _ in 0..32 {
                    let _ = stdout.write_all(&chunk);
                }
                let _ = stdout.flush();
                // Sleep after flooding so the parent must kill immediately on
                // overflow instead of waiting for normal exit or timeout.
                std::thread::sleep(Duration::from_secs(10));
            }
            "check_env_cleared" => {
                // `run_contained` calls `env_clear()`, so parent variables like
                // PATH/HOME must not leak into the contained child.
                let leaked = std::env::var("HOME").is_ok() || std::env::var("PATH").is_ok();
                print!("{}", if leaked { "leaked" } else { "clean" });
            }
            "hang" => {
                std::thread::sleep(Duration::from_secs(10));
            }
            other => panic!("unknown canary mode: {other}"),
        }
        true
    }

    #[test]
    fn seatbelt_containment_enforces_fs_network_fork_ipc_ceilings_and_reaping() {
        if run_canary_child_if_requested() {
            return;
        }
        let exe = std::env::current_exe().unwrap();
        let allowed_dir = TestTempDir::new("clap-seatbelt-allowed");
        let denied_dir = TestTempDir::new("clap-seatbelt-denied");
        let allowed_file = allowed_dir.join("fixture.txt");
        let denied_file = denied_dir.join("secret.txt");
        let write_target = allowed_dir.join("write-escape.txt");
        let ipc_sock = PathBuf::from(format!("/tmp/hx-sb-{}.sock", std::process::id()));
        let _ = fs::remove_file(&ipc_sock);
        fs::write(&allowed_file, b"clap-allowed-payload").unwrap();
        fs::write(&denied_file, b"outside-root-secret").unwrap();

        // Negative controls (unconfined parent): outside read, TCP bind, fork, IPC succeed.
        assert_eq!(fs::read(&denied_file).unwrap(), b"outside-root-secret");
        assert!(TcpListener::bind("127.0.0.1:0").is_ok());
        assert!(Command::new("/usr/bin/true").status().unwrap().success());
        {
            let _listener = UnixListener::bind(&ipc_sock).unwrap();
            let _ = fs::remove_file(&ipc_sock);
        }

        // Fail-closed pre-launch checks: missing sandbox binary and unsafe paths refuse.
        let mut missing_policy = MacosContainmentPolicy::new(vec![allowed_dir.to_path_buf()]);
        missing_policy.sandbox_exec = PathBuf::from("/nonexistent/sandbox-exec");
        assert!(matches!(
            run_contained(&missing_policy, &exe, &[], &[]),
            Err(ContainmentError::MissingSandboxBinary(_))
        ));
        let bad_root = MacosContainmentPolicy::new(vec![PathBuf::from("relative/root")]);
        assert!(matches!(
            bad_root.render_profile(&exe),
            Err(ContainmentError::InvalidPath(_))
        ));

        let policy = MacosContainmentPolicy::new(vec![allowed_dir.to_path_buf()]);
        let test_name = "containment_macos::tests::seatbelt_containment_enforces_fs_network_fork_ipc_ceilings_and_reaping";
        let args = ["--exact", test_name, "--nocapture"];

        // 1. Positive filesystem read inside allowed root succeeds.
        let r = run_contained(
            &policy,
            &exe,
            &args,
            &[
                (CANARY_ENV, "read_allowed"),
                ("HEX_CLAP_CANARY_PATH", allowed_file.to_str().unwrap()),
            ],
        )
        .unwrap();
        assert!(r.success && r.direct_reaped, "{r:?}");
        assert!(String::from_utf8_lossy(&r.stdout).contains("ok:20"));

        // 2. Negative filesystem read outside allowed root is denied by Seatbelt.
        let r = run_contained(
            &policy,
            &exe,
            &args,
            &[
                (CANARY_ENV, "read_denied"),
                ("HEX_CLAP_CANARY_PATH", denied_file.to_str().unwrap()),
            ],
        )
        .unwrap();
        assert!(r.success && r.direct_reaped, "{r:?}");
        assert!(String::from_utf8_lossy(&r.stdout).contains("denied"));

        // 3. Filesystem write even inside allowed root is denied by Seatbelt.
        let r = run_contained(
            &policy,
            &exe,
            &args,
            &[
                (CANARY_ENV, "write_denied"),
                ("HEX_CLAP_CANARY_PATH", write_target.to_str().unwrap()),
            ],
        )
        .unwrap();
        assert!(r.success && r.direct_reaped, "{r:?}");
        assert!(String::from_utf8_lossy(&r.stdout).contains("denied"));
        assert!(!write_target.exists());

        // 4. Network TCP & UDP denied by Seatbelt.
        let r = run_contained(&policy, &exe, &args, &[(CANARY_ENV, "network_denied")]).unwrap();
        assert!(r.success && r.direct_reaped, "{r:?}");
        assert!(String::from_utf8_lossy(&r.stdout).contains("denied"));

        // 5. Descendant fork/exec escape denied by Seatbelt.
        let r = run_contained(&policy, &exe, &args, &[(CANARY_ENV, "fork_denied")]).unwrap();
        assert!(r.success && r.direct_reaped, "{r:?}");
        assert!(String::from_utf8_lossy(&r.stdout).contains("denied"));

        // 6. Unix IPC socket creation denied by Seatbelt.
        let r = run_contained(
            &policy,
            &exe,
            &args,
            &[
                (CANARY_ENV, "ipc_denied"),
                ("HEX_CLAP_CANARY_PATH", ipc_sock.to_str().unwrap()),
            ],
        )
        .unwrap();
        assert!(r.success && r.direct_reaped, "{r:?}");
        assert!(String::from_utf8_lossy(&r.stdout).contains("denied"));

        // 7. Resource ceiling: bounded output cap enforces immediate overflow kill + direct reap.
        let mut capped = policy.clone();
        capped.max_output_bytes = 8 * 1024;
        capped.timeout = Duration::from_secs(5);
        let overflow_started = Instant::now();
        assert!(matches!(
            run_contained(&capped, &exe, &args, &[(CANARY_ENV, "flood_output")]),
            Err(ContainmentError::OutputLimitExceeded {
                direct_reaped: true
            })
        ));
        assert!(
            overflow_started.elapsed() < Duration::from_secs(2),
            "output overflow must terminate and reap child immediately, not wait for exit/timeout"
        );

        // 7b. Environment hygiene: parent environment does not leak into contained child.
        let r = run_contained(&policy, &exe, &args, &[(CANARY_ENV, "check_env_cleared")]).unwrap();
        assert!(r.success && r.direct_reaped, "{r:?}");
        assert!(String::from_utf8_lossy(&r.stdout).contains("clean"));

        // 8. Resource ceiling: bounded timeout kills and directly reaps hanging child.
        let mut short = policy.clone();
        short.timeout = Duration::from_millis(120);
        assert!(matches!(
            run_contained(&short, &exe, &args, &[(CANARY_ENV, "hang")]),
            Err(ContainmentError::TimedOut {
                direct_reaped: true
            })
        ));
    }

    #[test]
    fn run_child_with_poll_wakes_immediately_on_exit_and_eof_without_sleeping() {
        let child = Command::new("/bin/sh")
            .args(["-c", "printf 'fast-exit'"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn fast child");
        let started = Instant::now();
        let (status, stdout, stderr, overflow) =
            run_child_with_poll(child, 4096, Duration::from_secs(5)).expect("poll fast child");
        let elapsed = started.elapsed();
        assert!(status.success());
        assert_eq!(stdout, b"fast-exit");
        assert!(stderr.is_empty());
        assert!(!overflow);
        assert!(
            elapsed < Duration::from_millis(250),
            "event-driven poll should wake immediately on child exit (took {elapsed:?})"
        );
    }

    #[test]
    fn post_exit_pipe_drain_is_bounded_when_descendant_holds_pipe_open() {
        let child = Command::new("/bin/sh")
            .args(["-c", "printf 'hi'; (sleep 2 &)"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn child with lingering pipe holder");
        let started = Instant::now();
        let (status, stdout, _stderr, overflow) =
            run_child_with_poll(child, 4096, Duration::from_secs(5))
                .expect("bounded post-exit drain");
        let elapsed = started.elapsed();
        assert!(status.success());
        assert_eq!(stdout, b"hi");
        assert!(!overflow);
        assert!(
            elapsed < Duration::from_millis(750),
            "post-exit pipe drain must not hang for descendant lifetime (took {elapsed:?})"
        );
    }
}
