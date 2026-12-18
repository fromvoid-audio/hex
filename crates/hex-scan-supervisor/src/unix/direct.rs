//! Direct-child supervision strategy and cleanup state for Unix helpers.
use super::*;

/// Direct-child cleanup summary for the enrolled ORIGINAL never-fork Mac
/// profile (no subreaper or descendant observation/reaping claim).
#[derive(Debug, Default, Serialize)]
pub struct DirectCleanup {
    pub direct_reaped: bool,
    pub descendant_policy: String,
    pub group_signals_scoped: bool,
    pub pending: bool,
}

#[derive(Debug, Serialize)]
pub struct DirectOutput {
    pub packet: Vec<u8>,
    pub stdout: String,
    pub stderr: String,
    pub cause: Option<String>,
    pub cleanup: DirectCleanup,
}

pub struct DirectPending {
    pub(super) child: Child,
    pub(super) pid: Option<Pid>,
    pub(super) direct_reaped: bool,
    pub(super) complete: bool,
    pub(super) group_scoped: bool,
    pub(super) custody_lost: bool,
}

impl DirectPending {
    pub fn poll(&mut self) -> Result<bool, String> {
        if self.complete {
            return Ok(true);
        }
        if self.custody_lost {
            return Err("direct child custody lost".into());
        }
        if let Some(pid) = self.pid {
            let state = loop {
                match process::waitid(
                    WaitId::Pid(pid),
                    WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
                ) {
                    Ok(value) => break value,
                    Err(rustix::io::Errno::INTR) => continue,
                    Err(_) => {
                        self.custody_lost = true;
                        return Err("direct child observation failed".into());
                    }
                }
            };
            if state.is_none() {
                return Ok(false);
            }
            loop {
                match self.child.wait() {
                    Ok(_) => break,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => {
                        self.custody_lost = true;
                        return Err("direct child wait failed".into());
                    }
                }
            }
        } else {
            // An unsupported PID never authorizes a group signal or result.
            let status = loop {
                match self.child.try_wait() {
                    Ok(status) => break status,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => {
                        self.custody_lost = true;
                        return Err("unidentified child wait failed".into());
                    }
                }
            };
            if status.is_none() {
                return Ok(false);
            }
        }
        self.direct_reaped = true;
        self.complete = true;
        Ok(true)
    }

    pub fn cleanup(&self) -> DirectCleanup {
        DirectCleanup {
            direct_reaped: self.direct_reaped,
            descendant_policy: "not-applicable-audited-original-never-fork".into(),
            group_signals_scoped: self.group_scoped,
            pending: !self.complete,
        }
    }
}

impl Drop for DirectPending {
    fn drop(&mut self) {
        if self.custody_lost {
            self.complete = true;
            return;
        }
        if !self.direct_reaped {
            let _ = kill_unreaped_child(&mut self.child);
            loop {
                match self.child.wait() {
                    Ok(_) => break,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            self.direct_reaped = true;
        }
        self.complete = true;
    }
}

fn kill_unreaped_child(child: &mut Child) -> Result<(), String> {
    match child.kill() {
        Ok(()) => Ok(()),
        Err(error) if error.raw_os_error() == Some(rustix::io::Errno::SRCH.raw_os_error()) => {
            Ok(())
        }
        Err(_) => Err("direct child kill failed".into()),
    }
}

pub(super) struct DirectChildStrategy;

fn pgid_still_scoped_to_unreaped_child(pid: Pid) -> bool {
    match process::getpgid(Some(pid)) {
        Ok(pgid) => pgid == pid,
        // On some Unix kernels (e.g. macOS/BSD), `getpgid` returns `ESRCH` once
        // the direct child becomes a zombie even before reaping. Because the
        // direct child has NOT been reaped yet, its PID/PGID cannot be reused,
        // so signaling process group `pid` remains strictly scoped to its
        // surviving descendants.
        Err(rustix::io::Errno::SRCH) => true,
        Err(_) => false,
    }
}

pub(crate) enum TerminationScope {
    NeverFork,
    #[cfg(any(target_os = "linux", test))]
    ProcessGroup {
        leader_exited: bool,
    },
}

/// Return whether group signals stayed scoped to the unreaped child's group.
/// Only an audited never-fork helper can stop escalation on observed exit.
/// Other groups may still contain descendants that ignored SIGTERM.
pub(crate) fn terminate_process_group_before_reap(
    child: &mut Child,
    pid: Pid,
    scope: TerminationScope,
    cause: &mut Option<String>,
) -> bool {
    if !pgid_still_scoped_to_unreaped_child(pid) {
        if let Err(error) = kill_unreaped_child(child) {
            *cause = Some(error);
        }
        return false;
    }
    let term = process::kill_process_group(pid, Signal::TERM);
    let grace = Duration::from_millis(5);
    match scope {
        TerminationScope::NeverFork => {
            // Darwin can return EPERM for a group containing only a zombie.
            // A successful TERM and confirmed exit leave only the direct wait.
            if term.is_ok() && wait_for_exit_or_grace(pid, grace) {
                return true;
            }
        }
        #[cfg(any(target_os = "linux", test))]
        TerminationScope::ProcessGroup { leader_exited } => {
            if !leader_exited {
                let _ = wait_for_exit_or_grace(pid, grace);
            }
        }
    }
    // Identity remains reserved by the unreaped direct child. Revalidate the
    // group before SIGKILL; if the child left its process group (e.g. via
    // `setsid()`/`setpgid()`), escalate directly to `child.kill()` on the
    // unreaped `Child` handle (zero PID-reuse risk).
    let group_scoped = if pgid_still_scoped_to_unreaped_child(pid) {
        let kill = process::kill_process_group(pid, Signal::KILL);
        if kill.is_err() && kill != Err(rustix::io::Errno::SRCH) {
            *cause = Some("scoped kill failed".into());
        }
        true
    } else {
        if let Err(error) = kill_unreaped_child(child) {
            *cause = Some(error);
        }
        false
    };
    if term.is_err() && term != Err(rustix::io::Errno::SRCH) {
        *cause = Some("scoped termination failed".into());
    }
    group_scoped
}

impl SupervisionStrategy for DirectChildStrategy {
    type Cleanup = DirectCleanup;
    type Pending = DirectPending;

    fn prepare_platform(&self) -> Result<(), String> {
        Ok(())
    }

    fn unsupported_pid_pending(&self, child: Child) -> DirectPending {
        DirectPending {
            child,
            pid: None,
            direct_reaped: false,
            complete: false,
            group_scoped: false,
            custody_lost: false,
        }
    }

    fn terminate_and_pending(
        &self,
        mut child: Child,
        pid: Pid,
        exited: bool,
        cause: &mut Option<String>,
    ) -> DirectPending {
        // The direct child has not been reaped: its PID keeps group identity reserved.
        // No group signal is ever issued after direct reaping, preventing PID reuse.
        let group_scoped = if exited {
            // This audited profile has no descendants. Wait follows the observed
            // direct exit; no signals or group-empty inference are needed.
            true
        } else {
            terminate_process_group_before_reap(&mut child, pid, TerminationScope::NeverFork, cause)
        };
        DirectPending {
            child,
            pid: Some(pid),
            direct_reaped: false,
            complete: false,
            group_scoped,
            custody_lost: false,
        }
    }

    fn poll_pending(&self, pending: &mut DirectPending) -> Result<bool, String> {
        pending.poll()
    }

    fn cleanup_of(&self, pending: &DirectPending) -> DirectCleanup {
        pending.cleanup()
    }
}

/// Run one direct-child helper request for the audited never-fork profile
/// with default [`SupervisionOptions`].
pub fn run_direct_child(
    helper: &Path,
    module: &Path,
    request: u64,
    deadline: Duration,
    input: &[u8],
    max_packet: usize,
) -> Result<(DirectOutput, Option<DirectPending>), String> {
    run_direct_child_with_options(
        helper,
        module,
        request,
        deadline,
        input,
        max_packet,
        SupervisionOptions::default(),
    )
}

/// Run one direct-child helper request for the audited never-fork profile
/// with explicit [`SupervisionOptions`].
pub fn run_direct_child_with_options(
    helper: &Path,
    module: &Path,
    request: u64,
    deadline: Duration,
    input: &[u8],
    max_packet: usize,
    options: SupervisionOptions,
) -> Result<(DirectOutput, Option<DirectPending>), String> {
    let (raw, pending) = run_supervised(
        &DirectChildStrategy,
        SupervisedRequest {
            helper,
            module,
            request,
            deadline,
            input,
            max_packet,
            options,
        },
    )?;
    let output = DirectOutput {
        packet: raw.packet,
        stdout: raw.stdout,
        stderr: raw.stderr,
        cause: raw.cause,
        cleanup: raw.cleanup,
    };
    Ok((output, pending))
}
