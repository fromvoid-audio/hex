//! Linux-only standalone executable ownership; never imported by a scan library.
use crate::unix::{
    GroupCleanupState, SupervisedRequest, SupervisionOptions, SupervisionStrategy,
    TerminationScope, run_supervised, terminate_process_group_before_reap,
};
use rustix::process::{self, Pid, Signal, WaitId, WaitIdOptions, WaitOptions};
use serde::Serialize;
use std::{path::Path, process::Child, time::Duration};

#[derive(Debug, Default, Serialize)]
pub struct Cleanup {
    pub direct_reaped: bool,
    pub descendants_reaped: usize,
    pub descendant_pids: Vec<i32>,
    pub group_signals_scoped: bool,
    pub pending: bool,
}

#[derive(Debug, Serialize)]
pub struct Output {
    pub packet: Vec<u8>,
    pub stdout: String,
    pub stderr: String,
    pub cause: Option<String>,
    pub cleanup: Cleanup,
}

pub struct Pending {
    child: Child,
    pid: Option<Pid>,
    state: GroupCleanupState,
    custody_lost: bool,
}

impl Pending {
    pub fn poll(&mut self) -> Result<bool, String> {
        if self.state.is_complete() {
            return Ok(true);
        }
        if self.custody_lost {
            return Err("child custody lost".into());
        }
        let Some(pid) = self.pid else {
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
            self.state.record_direct_reaped();
            self.state.record_complete();
            return Ok(true);
        };
        if !self.state.direct_reaped {
            let state = loop {
                match process::waitid(
                    WaitId::Pid(pid),
                    WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
                ) {
                    Ok(value) => break value,
                    Err(rustix::io::Errno::INTR) => continue,
                    Err(_) => {
                        self.custody_lost = true;
                        return Err("child observation failed".into());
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
                        return Err("direct reap failed".into());
                    }
                }
            }
            self.state.record_direct_reaped();
        }
        loop {
            match process::waitpgid(pid, WaitOptions::NOHANG) {
                Ok(Some((pid, _))) => {
                    self.state.record_descendant(pid.as_raw_nonzero().get());
                }
                Ok(None) => return Ok(false),
                Err(rustix::io::Errno::INTR) => continue,
                Err(rustix::io::Errno::CHILD) => {
                    self.state.record_complete();
                    return Ok(true);
                }
                Err(_) => {
                    self.custody_lost = true;
                    return Err("descendant reap failed".into());
                }
            }
        }
    }

    pub fn cleanup(&self) -> Cleanup {
        Cleanup {
            direct_reaped: self.state.direct_reaped,
            descendants_reaped: self.state.descendants,
            descendant_pids: self.state.descendant_pids.clone(),
            group_signals_scoped: self.state.group_scoped,
            pending: self.state.is_pending(),
        }
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        if self.state.is_complete() {
            return;
        }
        if self.custody_lost {
            self.state.record_complete();
            return;
        }
        if !self.state.direct_reaped {
            // Issue any group kill only while the direct child is still
            // unreaped so its PID retains process-group ownership.
            if let Some(pid) = self.pid {
                let _ = process::kill_process_group(pid, Signal::KILL);
            }
            let _ = self.child.kill();
            loop {
                match self.child.wait() {
                    Ok(_) => break,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            self.state.record_direct_reaped();
        }
        if let Some(pid) = self.pid {
            loop {
                match process::waitpgid(pid, WaitOptions::NOHANG) {
                    Ok(Some((descendant, _))) => {
                        self.state
                            .record_descendant(descendant.as_raw_nonzero().get());
                    }
                    Err(rustix::io::Errno::INTR) => continue,
                    Ok(None) | Err(_) => break,
                }
            }
        }
        self.state.record_complete();
    }
}

struct LinuxSubreaperStrategy;

impl SupervisionStrategy for LinuxSubreaperStrategy {
    type Cleanup = Cleanup;
    type Pending = Pending;

    fn prepare_platform(&self) -> Result<(), String> {
        // This function exists only in this single-request dedicated executable.
        process::set_child_subreaper(Some(Pid::INIT)).map_err(|_| "subreaper unavailable")?;
        if process::child_subreaper().map_err(|_| "subreaper query failed")? != Some(Pid::INIT) {
            return Err("subreaper verification failed".into());
        }
        Ok(())
    }

    fn unsupported_pid_pending(&self, child: Child) -> Pending {
        Pending {
            child,
            pid: None,
            state: GroupCleanupState::new(false),
            custody_lost: false,
        }
    }

    fn terminate_and_pending(
        &self,
        mut child: Child,
        pid: Pid,
        exited: bool,
        cause: &mut Option<String>,
    ) -> Pending {
        // The direct child has not been reaped: its PID keeps group identity reserved.
        // Always escalate to process-group SIGKILL before direct reaping (even if the
        // direct child already exited or died on SIGTERM) so SIGTERM-ignoring descendants
        // cannot survive as subreaped orphans.
        let group_scoped = terminate_process_group_before_reap(
            &mut child,
            pid,
            TerminationScope::ProcessGroup {
                leader_exited: exited,
            },
            cause,
        );
        Pending {
            child,
            pid: Some(pid),
            state: GroupCleanupState::new(group_scoped),
            custody_lost: false,
        }
    }

    fn poll_pending(&self, pending: &mut Pending) -> Result<bool, String> {
        pending.poll()
    }

    fn cleanup_of(&self, pending: &Pending) -> Cleanup {
        pending.cleanup()
    }
}

/// Run one controlled helper request to completion and reap its process group.
/// `max_packet` is the caller format's protocol payload bound; the request and
/// the captured reply may each add the 12-byte frame header to it.
pub fn run(
    helper: &Path,
    module: &Path,
    request: u64,
    deadline: Duration,
    input: &[u8],
    max_packet: usize,
) -> Result<(Output, Option<Pending>), String> {
    run_with_options(
        helper,
        module,
        request,
        deadline,
        input,
        max_packet,
        SupervisionOptions::default(),
    )
}

/// Run one controlled helper request with explicit [`SupervisionOptions`].
pub fn run_with_options(
    helper: &Path,
    module: &Path,
    request: u64,
    deadline: Duration,
    input: &[u8],
    max_packet: usize,
    options: SupervisionOptions,
) -> Result<(Output, Option<Pending>), String> {
    let (raw, pending) = run_supervised(
        &LinuxSubreaperStrategy,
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
    let output = Output {
        packet: raw.packet,
        stdout: raw.stdout,
        stderr: raw.stderr,
        cause: raw.cause,
        cleanup: raw.cleanup,
    };
    Ok((output, pending))
}
