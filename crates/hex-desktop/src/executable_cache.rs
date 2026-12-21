//! Best-effort macOS read-ahead for cold audio code. A fresh APFS clone can
//! otherwise fetch executable pages during the first render after Play.

use nix::fcntl::{FcntlArg, fcntl};
use std::fs::File;
use std::io;

// The arm64 desktop's text segment is near the start of the image. Bound
// speculative I/O even for large development builds with debug information.
const MAX_READ_AHEAD: u64 = 64 * 1024 * 1024;

/// Issue one advisory request on startup. This neither pins pages nor waits
/// for the full range to become resident. Audio admission never depends on it.
pub(super) fn prefetch() -> io::Result<()> {
    let executable = File::open(std::env::current_exe()?)?;
    let request = read_ahead_request(executable.metadata()?.len());
    fcntl(&executable, FcntlArg::F_RDADVISE(request))?;
    Ok(())
}

fn read_ahead_request(file_len: u64) -> nix::libc::radvisory {
    nix::libc::radvisory {
        ra_offset: 0,
        ra_count: file_len.min(MAX_READ_AHEAD) as i32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_ahead_covers_only_the_bounded_executable_prefix() {
        for (size, expected) in [(0, 0), (12_345, 12_345), (u64::MAX, 64 * 1024 * 1024)] {
            let request = read_ahead_request(size);
            assert_eq!(request.ra_offset, 0);
            assert_eq!(request.ra_count, expected);
        }
    }
}
