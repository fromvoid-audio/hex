//! Narrow audited POSIX shared-memory mapping and `SCM_RIGHTS` FD transfer.
//!
//! Safety invariants:
//! - Shared memory is NEVER exposed as `&[u8]` or `&mut [u8]` because a peer
//!   process can mutate mapped pages concurrently.
//! - All reads and writes to the `MAP_SHARED` region go exclusively through
//!   atomic loads/stores (`AtomicU8`, `AtomicU32`, `AtomicU64`).
//! - POSIX shared-memory objects are unlinked immediately after `shm_open` so
//!   no stale `/dev/shm` or macOS Mach shm names survive even `SIGKILL`.
#![allow(unsafe_code)]

use std::{
    ffi::CString,
    io,
    os::{
        fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd},
        unix::net::UnixStream,
    },
    ptr::NonNull,
    sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering},
};

pub(crate) const MAGIC: [u8; 8] = *b"HXSHM001";
pub(crate) const VERSION: u32 = 1;
pub(crate) const SLOT_COUNT: usize = 4;
pub(crate) const SLOT_CAPACITY: usize = 16_384;
pub(crate) const HEADER_BYTES: usize = 4_096;
pub(crate) const REQ_SLOTS_OFFSET: usize = HEADER_BYTES;
pub(crate) const REP_SLOTS_OFFSET: usize = HEADER_BYTES + SLOT_COUNT * SLOT_CAPACITY;
pub(crate) const REGION_BYTES: usize = HEADER_BYTES + 2 * SLOT_COUNT * SLOT_CAPACITY;

pub(crate) const CACHE_LINE_BYTES: usize = 128;

// Header field byte offsets (must match crates/hex-plugin-worker/native/macos_instance_shm.hpp).
// Line 0 (0..128): immutable header validated on attach.
const OFF_MAGIC: usize = 0;
const OFF_VERSION: usize = 8;
const OFF_SLOT_COUNT: usize = 12;
const OFF_SLOT_CAPACITY: usize = 16;
const OFF_RESERVED: usize = 20;

// Line 1 (128..256): Host-written request producer cache line (128 B Apple Silicon).
pub(crate) const OFF_REQ_WRITE_SEQ: usize = 128;
pub(crate) const OFF_REQ_SLOT_LEN: usize = 136;

// Line 2 (256..384): Worker-written request consumer cache line (128 B Apple Silicon).
pub(crate) const OFF_REQ_READ_SEQ: usize = 256;

// Line 3 (384..512): Worker-written reply producer cache line (128 B Apple Silicon).
pub(crate) const OFF_REP_WRITE_SEQ: usize = 384;
pub(crate) const OFF_REP_SLOT_LEN: usize = 392;

// Line 4 (512..640): Host-written reply consumer cache line (128 B Apple Silicon).
pub(crate) const OFF_REP_READ_SEQ: usize = 512;

// Line 5 (640..768): Shared fault indicator cache line (128 B Apple Silicon).
pub(crate) const OFF_FAULT_FLAG: usize = 640;

const _: () = {
    assert!(HEADER_BYTES.is_multiple_of(8));
    assert!(SLOT_CAPACITY.is_multiple_of(8));
    assert!(REQ_SLOTS_OFFSET.is_multiple_of(8));
    assert!(REP_SLOTS_OFFSET.is_multiple_of(8));
    assert!(REGION_BYTES == 135_168);
    assert!(OFF_REQ_WRITE_SEQ.is_multiple_of(CACHE_LINE_BYTES));
    assert!(OFF_REQ_READ_SEQ.is_multiple_of(CACHE_LINE_BYTES));
    assert!(OFF_REP_WRITE_SEQ.is_multiple_of(CACHE_LINE_BYTES));
    assert!(OFF_REP_READ_SEQ.is_multiple_of(CACHE_LINE_BYTES));
    assert!(OFF_FAULT_FLAG.is_multiple_of(CACHE_LINE_BYTES));
    assert!(OFF_REQ_WRITE_SEQ / CACHE_LINE_BYTES != OFF_REQ_READ_SEQ / CACHE_LINE_BYTES);
    assert!(OFF_REP_WRITE_SEQ / CACHE_LINE_BYTES != OFF_REP_READ_SEQ / CACHE_LINE_BYTES);
    assert!(OFF_REQ_SLOT_LEN + SLOT_COUNT * 4 <= OFF_REQ_READ_SEQ);
    assert!(OFF_REP_SLOT_LEN + SLOT_COUNT * 4 <= OFF_REP_READ_SEQ);
    assert!(OFF_FAULT_FLAG + 4 <= HEADER_BYTES);
};

static SHM_COUNTER: AtomicU64 = AtomicU64::new(1);

pub(crate) struct RawMapping {
    ptr: NonNull<u8>,
}

// SAFETY: All accesses into the mapping are strictly atomic and bounded within
// `REGION_BYTES`. Single-producer / single-consumer slot exclusivity is enforced
// by `HostRing` and `WorkerRing` taking `&mut self`.
unsafe impl Send for RawMapping {}
unsafe impl Sync for RawMapping {}

impl Drop for RawMapping {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` was returned by `mmap` with length `REGION_BYTES`
        // and has not been unmapped yet.
        unsafe {
            let _ = libc::munmap(self.ptr.as_ptr().cast::<libc::c_void>(), REGION_BYTES);
        }
    }
}

impl RawMapping {
    pub(crate) fn create() -> io::Result<(Self, OwnedFd)> {
        let (fd, sealed_memfd) = create_backing_fd()?;
        set_cloexec(fd.as_raw_fd())?;

        // SAFETY: `fd` is a valid writable shared-memory descriptor.
        loop {
            let truncated = unsafe { libc::ftruncate(fd.as_raw_fd(), REGION_BYTES as libc::off_t) };
            if truncated == 0 {
                break;
            }
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(err);
        }

        #[cfg(target_os = "linux")]
        if sealed_memfd {
            // Seal against shrink so a compromised peer cannot truncate the
            // backing file and trigger SIGBUS on the host.
            // SAFETY: `fd` was created with `MFD_ALLOW_SEALING`.
            let sealed =
                unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_ADD_SEALS, libc::F_SEAL_SHRINK) };
            if sealed != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = sealed_memfd;

        let mapping = mmap_fd(fd.as_raw_fd())?;
        mapping.init_header();
        Ok((mapping, fd))
    }

    pub(crate) fn from_fd(fd: OwnedFd) -> io::Result<Self> {
        let mut stat: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `fd` is a valid open descriptor and `stat` is writable.
        if unsafe { libc::fstat(fd.as_raw_fd(), &mut stat) } != 0 {
            return Err(io::Error::last_os_error());
        }
        if stat.st_size < REGION_BYTES as libc::off_t {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "shared-memory region smaller than required layout",
            ));
        }
        let mapping = mmap_fd(fd.as_raw_fd())?;
        // Close `fd` immediately; POSIX `mmap` keeps the VM object alive until `munmap`.
        drop(fd);
        if !mapping.validate_header() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "shared-memory header validation failed",
            ));
        }
        Ok(mapping)
    }

    fn init_header(&self) {
        self.write_bytes_relaxed(OFF_MAGIC, &MAGIC);
        self.atomic_u32(OFF_VERSION)
            .store(VERSION, Ordering::Relaxed);
        self.atomic_u32(OFF_SLOT_COUNT)
            .store(SLOT_COUNT as u32, Ordering::Relaxed);
        self.atomic_u32(OFF_SLOT_CAPACITY)
            .store(SLOT_CAPACITY as u32, Ordering::Relaxed);
        self.atomic_u32(OFF_RESERVED).store(0, Ordering::Relaxed);

        self.req_write_seq().store(0, Ordering::Relaxed);
        self.req_read_seq().store(0, Ordering::Relaxed);
        self.rep_write_seq().store(0, Ordering::Relaxed);
        self.rep_read_seq().store(0, Ordering::Relaxed);
        for slot in 0..SLOT_COUNT {
            self.req_slot_len(slot).store(0, Ordering::Relaxed);
            self.rep_slot_len(slot).store(0, Ordering::Relaxed);
        }
        self.fault_flag().store(0, Ordering::Release);
    }

    fn validate_header(&self) -> bool {
        let mut magic = [0_u8; 8];
        self.read_bytes_relaxed(OFF_MAGIC, &mut magic);
        magic == MAGIC
            && self.atomic_u32(OFF_VERSION).load(Ordering::Acquire) == VERSION
            && self.atomic_u32(OFF_SLOT_COUNT).load(Ordering::Acquire) == SLOT_COUNT as u32
            && self.atomic_u32(OFF_SLOT_CAPACITY).load(Ordering::Acquire) == SLOT_CAPACITY as u32
            && self.atomic_u32(OFF_RESERVED).load(Ordering::Acquire) == 0
    }

    #[inline]
    fn atomic_u32(&self, offset: usize) -> &AtomicU32 {
        debug_assert!(offset.is_multiple_of(4) && offset + 4 <= REGION_BYTES);
        // SAFETY: `self.ptr` is page-aligned (4096+) and `offset` is 4-byte aligned
        // within `REGION_BYTES`.
        unsafe { &*(self.ptr.as_ptr().add(offset).cast::<AtomicU32>()) }
    }

    #[inline]
    fn atomic_u64(&self, offset: usize) -> &AtomicU64 {
        debug_assert!(offset.is_multiple_of(8) && offset + 8 <= REGION_BYTES);
        // SAFETY: `self.ptr` is page-aligned (4096+) and `offset` is 8-byte aligned
        // within `REGION_BYTES`.
        unsafe { &*(self.ptr.as_ptr().add(offset).cast::<AtomicU64>()) }
    }

    #[inline]
    fn atomic_u8(&self, offset: usize) -> &AtomicU8 {
        debug_assert!(offset < REGION_BYTES);
        // SAFETY: `offset < REGION_BYTES` within the live mapping.
        unsafe { &*(self.ptr.as_ptr().add(offset).cast::<AtomicU8>()) }
    }

    #[inline]
    pub(crate) fn req_write_seq(&self) -> &AtomicU64 {
        self.atomic_u64(OFF_REQ_WRITE_SEQ)
    }

    #[inline]
    pub(crate) fn req_read_seq(&self) -> &AtomicU64 {
        self.atomic_u64(OFF_REQ_READ_SEQ)
    }

    #[inline]
    pub(crate) fn req_slot_len(&self, slot: usize) -> &AtomicU32 {
        debug_assert!(slot < SLOT_COUNT);
        self.atomic_u32(OFF_REQ_SLOT_LEN + slot * 4)
    }

    #[inline]
    pub(crate) fn rep_write_seq(&self) -> &AtomicU64 {
        self.atomic_u64(OFF_REP_WRITE_SEQ)
    }

    #[inline]
    pub(crate) fn rep_read_seq(&self) -> &AtomicU64 {
        self.atomic_u64(OFF_REP_READ_SEQ)
    }

    #[inline]
    pub(crate) fn rep_slot_len(&self, slot: usize) -> &AtomicU32 {
        debug_assert!(slot < SLOT_COUNT);
        self.atomic_u32(OFF_REP_SLOT_LEN + slot * 4)
    }

    #[inline]
    pub(crate) fn fault_flag(&self) -> &AtomicU32 {
        self.atomic_u32(OFF_FAULT_FLAG)
    }

    /// Copy `src` into shared memory at 8-byte-aligned `base_offset` using only
    /// relaxed atomic stores (64-bit chunks + 8-bit tail). Caller must publish
    /// with a `Release` store on the ring sequence counter afterward.
    pub(crate) fn write_bytes_relaxed(&self, base_offset: usize, src: &[u8]) {
        debug_assert!(base_offset.is_multiple_of(8));
        debug_assert!(base_offset + src.len() <= REGION_BYTES);
        let mut at = 0;
        let chunks = src.chunks_exact(8);
        let remainder = chunks.remainder();
        for chunk in chunks {
            let word = u64::from_ne_bytes([
                chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
            ]);
            self.atomic_u64(base_offset + at)
                .store(word, Ordering::Relaxed);
            at += 8;
        }
        for &byte in remainder {
            self.atomic_u8(base_offset + at)
                .store(byte, Ordering::Relaxed);
            at += 1;
        }
    }

    /// Copy from shared memory at 8-byte-aligned `base_offset` into `dst` using
    /// only relaxed atomic loads (64-bit chunks + 8-bit tail). Caller must have
    /// synchronized with an `Acquire` load on the ring sequence counter first.
    pub(crate) fn read_bytes_relaxed(&self, base_offset: usize, dst: &mut [u8]) {
        debug_assert!(base_offset.is_multiple_of(8));
        debug_assert!(base_offset + dst.len() <= REGION_BYTES);
        let mut at = 0;
        let mut chunks = dst.chunks_exact_mut(8);
        for chunk in &mut chunks {
            let word = self
                .atomic_u64(base_offset + at)
                .load(Ordering::Relaxed)
                .to_ne_bytes();
            chunk.copy_from_slice(&word);
            at += 8;
        }
        for byte in chunks.into_remainder() {
            *byte = self.atomic_u8(base_offset + at).load(Ordering::Relaxed);
            at += 1;
        }
    }
}

fn set_cloexec(fd: RawFd) -> io::Result<()> {
    // SAFETY: `fd` is a valid open file descriptor.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn mmap_fd(fd: RawFd) -> io::Result<RawMapping> {
    // SAFETY: `fd` is valid and sized to at least `REGION_BYTES`.
    let mapped = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            REGION_BYTES,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED,
            fd,
            0,
        )
    };
    if mapped == libc::MAP_FAILED || mapped.is_null() {
        return Err(io::Error::last_os_error());
    }
    let Some(ptr) = NonNull::new(mapped.cast::<u8>()) else {
        return Err(io::Error::other("mmap returned null pointer"));
    };
    Ok(RawMapping { ptr })
}

const SCM_HANDSHAKE_BYTE: u8 = b'S';

pub(crate) fn send_shm_fd(stream: &UnixStream, fd: BorrowedFd<'_>) -> io::Result<()> {
    let mut dummy = [SCM_HANDSHAKE_BYTE];
    let mut iov = libc::iovec {
        iov_base: dummy.as_mut_ptr().cast::<libc::c_void>(),
        iov_len: dummy.len(),
    };

    // Align ancillary buffer to `cmsghdr`.
    let cmsg_space = unsafe { libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) } as usize;
    let mut cmsg_buf = vec![0_u64; cmsg_space.div_ceil(std::mem::size_of::<u64>())];

    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = cmsg_buf.as_mut_ptr().cast::<libc::c_void>();
    msg.msg_controllen = cmsg_space as _;

    // SAFETY: `msg` points to properly aligned and sized `cmsg_buf`.
    unsafe {
        let cmsg = libc::CMSG_FIRSTHDR(&msg);
        if cmsg.is_null() {
            return Err(io::Error::other("CMSG_FIRSTHDR returned null"));
        }
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        (*cmsg).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<RawFd>() as u32) as _;
        let raw_fd = fd.as_raw_fd();
        std::ptr::copy_nonoverlapping(
            (&raw_fd as *const RawFd).cast::<u8>(),
            libc::CMSG_DATA(cmsg),
            std::mem::size_of::<RawFd>(),
        );
        msg.msg_controllen = (*cmsg).cmsg_len;
    }

    #[cfg(target_os = "linux")]
    const SEND_FLAGS: libc::c_int = libc::MSG_NOSIGNAL;
    #[cfg(not(target_os = "linux"))]
    const SEND_FLAGS: libc::c_int = 0;

    let sent = loop {
        // SAFETY: `stream` is a live Unix domain socket and `msg` is properly initialized.
        let rc = unsafe { libc::sendmsg(stream.as_raw_fd(), &msg, SEND_FLAGS) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        break rc;
    };
    if sent != 1 {
        return Err(io::Error::new(
            io::ErrorKind::WriteZero,
            "short sendmsg on shm fd transfer",
        ));
    }
    Ok(())
}

pub(crate) fn recv_shm_fd(stream: &UnixStream) -> io::Result<OwnedFd> {
    let mut dummy = [0_u8; 1];
    let mut iov = libc::iovec {
        iov_base: dummy.as_mut_ptr().cast::<libc::c_void>(),
        iov_len: dummy.len(),
    };

    let cmsg_space = unsafe { libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) } as usize;
    let mut cmsg_buf = vec![0_u64; cmsg_space.div_ceil(std::mem::size_of::<u64>())];

    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = cmsg_buf.as_mut_ptr().cast::<libc::c_void>();
    msg.msg_controllen = cmsg_space as _;

    let received = loop {
        msg.msg_controllen = cmsg_space as _;
        msg.msg_flags = 0;
        // SAFETY: `stream` is a live Unix domain socket and `msg` buffers are valid.
        let rc = unsafe { libc::recvmsg(stream.as_raw_fd(), &mut msg, 0) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        break rc;
    };
    if received == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "socket closed before shm fd arrived",
        ));
    }

    let extracted = extract_single_scm_rights_fd(&msg);

    if (msg.msg_flags & libc::MSG_CTRUNC) != 0 || dummy[0] != SCM_HANDSHAKE_BYTE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "malformed shm fd control message",
        ));
    }

    let fd = extracted?;
    set_cloexec(fd.as_raw_fd())?;
    Ok(fd)
}

fn create_backing_fd() -> io::Result<(OwnedFd, bool)> {
    #[cfg(target_os = "linux")]
    {
        let c_name = c"hxshm";
        // SAFETY: `c_name` is a static NUL-terminated string.
        let fd_raw = unsafe {
            libc::memfd_create(c_name.as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING)
        };
        if fd_raw >= 0 {
            // SAFETY: `fd_raw` is a fresh memfd descriptor owned exclusively here.
            return Ok((unsafe { OwnedFd::from_raw_fd(fd_raw) }, true));
        }
        let err = io::Error::last_os_error();
        if !matches!(
            err.raw_os_error(),
            Some(libc::ENOSYS | libc::EINVAL | libc::EPERM)
        ) {
            return Err(err);
        }
    }

    let pid = std::process::id();
    let mut fd_raw: RawFd = -1;
    for _ in 0..16 {
        let seq = SHM_COUNTER.fetch_add(1, Ordering::Relaxed);
        // macOS PSHMNAMLEN is 31 bytes (including leading '/').
        // "/hxshm_" (7) + pid (<=10) + "_" (1) + seq hex (<=10) <= 28 bytes.
        let name = format!("/hxshm_{pid}_{seq:x}");
        let Ok(c_name) = CString::new(name) else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid shm name",
            ));
        };
        // SAFETY: `c_name` is a valid NUL-terminated string.
        let opened = loop {
            let res = unsafe {
                libc::shm_open(
                    c_name.as_ptr(),
                    libc::O_RDWR | libc::O_CREAT | libc::O_EXCL,
                    0o600 as libc::c_uint,
                )
            };
            if res >= 0 {
                break Ok(res);
            }
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            break Err(err);
        };
        match opened {
            Ok(opened) => {
                // Immediately unlink so no named shm object leaks even on SIGKILL.
                // SAFETY: `c_name` is the exact name just created above.
                unsafe {
                    let _ = libc::shm_unlink(c_name.as_ptr());
                }
                fd_raw = opened;
                break;
            }
            Err(err) if err.raw_os_error() == Some(libc::EEXIST) => continue,
            Err(err) => return Err(err),
        }
    }
    if fd_raw < 0 {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not allocate unique posix shm name",
        ));
    }
    // SAFETY: `fd_raw` is a fresh open descriptor owned exclusively here.
    Ok((unsafe { OwnedFd::from_raw_fd(fd_raw) }, false))
}

fn extract_single_scm_rights_fd(msg: &libc::msghdr) -> io::Result<OwnedFd> {
    let mut extracted: Option<OwnedFd> = None;
    let mut total_fds: usize = 0;
    let mut truncated = false;
    let control_base = msg.msg_control as usize;
    let control_end = control_base.saturating_add(msg.msg_controllen as usize);

    // SAFETY: Walk ancillary headers returned by kernel (or test buffer) within `msg`,
    // strictly clamped to `[control_base, control_end)`.
    unsafe {
        let mut cmsg = libc::CMSG_FIRSTHDR(msg);
        while !cmsg.is_null() {
            let cmsg_addr = cmsg as usize;
            if cmsg_addr < control_base
                || cmsg_addr >= control_end
                || control_end - cmsg_addr < std::mem::size_of::<libc::cmsghdr>()
            {
                truncated = true;
                break;
            }
            let remaining = control_end - cmsg_addr;
            let raw_cmsg_len = (*cmsg).cmsg_len as usize;
            if raw_cmsg_len < std::mem::size_of::<libc::cmsghdr>() || raw_cmsg_len > remaining {
                truncated = true;
            }
            let clamped_cmsg_len = raw_cmsg_len.min(remaining);
            if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                let data_offset = (libc::CMSG_DATA(cmsg) as usize).saturating_sub(cmsg_addr);
                let data_len = clamped_cmsg_len.saturating_sub(data_offset);
                let fd_count = data_len / std::mem::size_of::<RawFd>();
                for index in 0..fd_count {
                    let mut raw_fd: RawFd = -1;
                    std::ptr::copy_nonoverlapping(
                        libc::CMSG_DATA(cmsg).add(index * std::mem::size_of::<RawFd>()),
                        (&mut raw_fd as *mut RawFd).cast::<u8>(),
                        std::mem::size_of::<RawFd>(),
                    );
                    total_fds = total_fds.saturating_add(1);
                    if raw_fd >= 0 {
                        let owned = OwnedFd::from_raw_fd(raw_fd);
                        if !truncated && total_fds == 1 {
                            extracted = Some(owned);
                        } else {
                            // Refuse extra or truncated descriptors and close them all.
                            extracted = None;
                        }
                    } else {
                        extracted = None;
                    }
                }
            }
            if truncated {
                break;
            }
            cmsg = libc::CMSG_NXTHDR(msg, cmsg);
        }
    }

    if truncated || total_fds != 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "malformed shm fd control message",
        ));
    }

    extracted.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "missing shm fd in control message",
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_single_scm_rights_rejects_three_headers_and_closes_all_fds() {
        // Create 3 real dup'd pipe fds so `OwnedFd` closes each without UB and we
        // can assert every single one was closed after rejection.
        let mut pipe_fds = [-1_i32; 2];
        assert_eq!(unsafe { libc::pipe(pipe_fds.as_mut_ptr()) }, 0);
        let fd1 = pipe_fds[0];
        let fd2 = unsafe { libc::dup(pipe_fds[0]) };
        let fd3 = unsafe { libc::dup(pipe_fds[0]) };
        assert!(fd1 >= 0 && fd2 >= 0 && fd3 >= 0);
        // Close write end immediately; read ends stay open until closed by extractor.
        unsafe { libc::close(pipe_fds[1]) };

        let one_space = unsafe { libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) } as usize;
        let total_space = one_space * 3;
        let mut cmsg_buf = vec![0_u64; total_space.div_ceil(std::mem::size_of::<u64>())];
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_control = cmsg_buf.as_mut_ptr().cast::<libc::c_void>();
        msg.msg_controllen = total_space as _;

        let sent_fds = [fd1, fd2, fd3];
        unsafe {
            let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
            for fd in sent_fds {
                assert!(!cmsg.is_null());
                (*cmsg).cmsg_level = libc::SOL_SOCKET;
                (*cmsg).cmsg_type = libc::SCM_RIGHTS;
                (*cmsg).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<RawFd>() as u32) as _;
                std::ptr::copy_nonoverlapping(
                    (&fd as *const RawFd).cast::<u8>(),
                    libc::CMSG_DATA(cmsg),
                    std::mem::size_of::<RawFd>(),
                );
                cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
            }
        }

        let err = extract_single_scm_rights_fd(&msg)
            .expect_err("three SCM_RIGHTS headers must be rejected");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        for fd in sent_fds {
            assert_eq!(
                unsafe { libc::fcntl(fd, libc::F_GETFD) },
                -1,
                "rejected SCM_RIGHTS fd {fd} must be closed"
            );
        }
    }

    #[test]
    fn extract_single_scm_rights_clamps_truncated_cmsg_len_and_closes_fd() {
        let mut pipe_fds = [-1_i32; 2];
        assert_eq!(unsafe { libc::pipe(pipe_fds.as_mut_ptr()) }, 0);
        let fd1 = pipe_fds[0];
        unsafe { libc::close(pipe_fds[1]) };

        let one_space = unsafe { libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) } as usize;
        let mut cmsg_buf = vec![0_u64; one_space.div_ceil(std::mem::size_of::<u64>())];
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_control = cmsg_buf.as_mut_ptr().cast::<libc::c_void>();
        msg.msg_controllen = one_space as _;

        unsafe {
            let cmsg = libc::CMSG_FIRSTHDR(&msg);
            assert!(!cmsg.is_null());
            (*cmsg).cmsg_level = libc::SOL_SOCKET;
            (*cmsg).cmsg_type = libc::SCM_RIGHTS;
            // Advertise far more bytes than `msg_controllen` holds (simulating MSG_CTRUNC).
            (*cmsg).cmsg_len = libc::CMSG_LEN((16 * std::mem::size_of::<RawFd>()) as u32) as _;
            std::ptr::copy_nonoverlapping(
                (&fd1 as *const RawFd).cast::<u8>(),
                libc::CMSG_DATA(cmsg),
                std::mem::size_of::<RawFd>(),
            );
        }

        let err = extract_single_scm_rights_fd(&msg)
            .expect_err("truncated SCM_RIGHTS cmsg_len must be rejected without OOB read");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert_eq!(
            unsafe { libc::fcntl(fd1, libc::F_GETFD) },
            -1,
            "fd inside truncated SCM_RIGHTS buffer must be closed"
        );
    }

    #[test]
    fn extract_single_scm_rights_rejects_zero_length_header_without_looping() {
        let one_space = unsafe { libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) } as usize;
        let mut cmsg_buf = vec![0_u64; one_space.div_ceil(std::mem::size_of::<u64>())];
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_control = cmsg_buf.as_mut_ptr().cast::<libc::c_void>();
        msg.msg_controllen = one_space as _;

        unsafe {
            let cmsg = libc::CMSG_FIRSTHDR(&msg);
            assert!(!cmsg.is_null());
            (*cmsg).cmsg_level = libc::SOL_SOCKET;
            (*cmsg).cmsg_type = libc::SCM_RIGHTS;
            (*cmsg).cmsg_len = 0;
        }

        let err = extract_single_scm_rights_fd(&msg)
            .expect_err("zero-length cmsg header must be rejected immediately");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }
}
