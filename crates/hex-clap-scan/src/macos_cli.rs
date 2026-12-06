//! Binary-private Mac deadline and retained direct-child cleanup. No entry dispatch.
#[path = "supervisor_macos.rs"]
pub(super) mod supervisor;
use std::time::Duration;
pub(super) fn deadline(args: &[std::ffi::OsString], at: usize) -> Result<Duration, String> {
    hex_scan_supervisor::cli::parse_deadline_duration(args.get(at).map(AsRef::as_ref))
}
pub(super) fn finish(
    mut output: supervisor::Output,
    mut pending: Option<supervisor::Pending>,
) -> Result<supervisor::Output, Box<(String, supervisor::Output)>> {
    if let Some(lease) = pending.as_mut() {
        output.packet.clear();
        eprintln!("cleanup incomplete: direct-child owner retained; no successful result");
        let _sigchld = hex_scan_supervisor::signal::SignalGuard::register_sigchld();
        let timeout = rustix::event::Timespec {
            tv_sec: 0,
            tv_nsec: 20_000_000,
        };
        loop {
            match lease.poll() {
                Ok(true) => break,
                Ok(false) => {}
                Err(e) => {
                    eprintln!("cleanup retained: {e}");
                    output.cleanup = lease.cleanup();
                    return Err(Box::new((
                        format!("cleanup failed after retained lease: {e}"),
                        output,
                    )));
                }
            };
            // Event-driven wait: SIGCHLD wakes `poll(2)` immediately with EINTR.
            let _ = rustix::event::poll(&mut [], Some(&timeout));
        }
        output.cleanup = lease.cleanup();
        return Err(Box::new((
            "cleanup completed after retained failure".into(),
            output,
        )));
    }
    Ok(output)
}
