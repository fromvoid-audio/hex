//! Consolidated bounded Mach-O static inspection for VST3/CLAP helpers and
//! plugin modules (thin arm64 and big-endian universal/fat images).
//!
//! Replaces separate Mach-O parsers previously duplicated across
//! `hex-plugin-scan` and `hex-clap-scan`. Never loads native binaries or
//! executes foreign code.

use crate::common::{MAX_BINARY, digest_hex, hash};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    path::Path,
};

const ARM64: u32 = 0x0100_000c;
const ARM64_SUBTYPE_ALL: u32 = 0;
const ARM64_SUBTYPE_E: u32 = 2;
const X86_64: u32 = 0x0100_0007;
const X86_64_SUBTYPE_ALL: u32 = 3;
const X86_64_SUBTYPE_H: u32 = 8;
const CPU_SUBTYPE_MASK: u32 = 0x00ff_ffff;
const MH_MAGIC_64: u32 = 0xfeed_facf;
const MH_EXECUTE: u32 = 2;
const MH_DYLIB: u32 = 6;
const MH_BUNDLE: u32 = 8;
const LC_UUID: u32 = 0x1b;
const MAX_SLICES: usize = 8;
/// Cap on a single buffered load-command table read so untrusted Mach-O
/// headers cannot trigger unbounded allocations while normal binaries read all
/// load-command framing in one positioned read.
const MAX_BUFFERED_LOAD_COMMANDS: usize = 1024 * 1024;
const HASH_CHUNK_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Helper,
    Module,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Image {
    ThinArm64,
    UniversalArm64,
}

/// Detailed thin-slice facts extracted by the single audited load-command pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ThinSliceFacts {
    cpu: u32,
    subtype: u32,
    filetype: u32,
    sizeofcmds: u64,
    uuid_valid_unique: bool,
}

/// Summary returned by [`inspect_region_detailed`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InspectionSummary {
    pub image: Image,
    /// `true` when the image is a thin arm64 (`subtype == 0`) `MH_DYLIB` with
    /// exactly one non-zero 24-byte `LC_UUID` load command.
    pub strict_thin_arm64_module: bool,
}

#[derive(Clone, Copy)]
enum Input<'a> {
    Bytes(&'a [u8]),
    File(&'a File),
}

#[derive(Clone, Copy)]
struct Region<'a> {
    input: Input<'a>,
    start: u64,
    len: u64,
}

impl<'a> Region<'a> {
    fn slice(self, start: u64, len: u64) -> Result<Self, &'static str> {
        if start > self.len || len > self.len - start {
            return Err("mach-o read outside declared region");
        }
        Ok(Self {
            start: self.start + start,
            len,
            ..self
        })
    }

    fn read<const N: usize>(self, offset: u64) -> Result<[u8; N], &'static str> {
        let start = self.slice(offset, N as u64)?.start;
        let mut result = [0; N];
        match self.input {
            Input::Bytes(bytes) => {
                let start = usize::try_from(start).map_err(|_| "mach-o offset range")?;
                let source = bytes
                    .get(start..)
                    .and_then(|tail| tail.get(..N))
                    .ok_or("truncated mach-o input")?;
                result.copy_from_slice(source);
            }
            Input::File(file) => {
                read_exact_at(file, &mut result, start).map_err(|_| "mach-o file read failed")?
            }
        }
        Ok(result)
    }

    fn read_buffered(self, offset: u64, len: usize) -> Result<Vec<u8>, &'static str> {
        let start = self.slice(offset, len as u64)?.start;
        match self.input {
            Input::Bytes(bytes) => {
                let start = usize::try_from(start).map_err(|_| "mach-o offset range")?;
                let source = bytes
                    .get(start..)
                    .and_then(|tail| tail.get(..len))
                    .ok_or("truncated mach-o input")?;
                Ok(source.to_vec())
            }
            Input::File(file) => {
                let mut result = vec![0; len];
                read_exact_at(file, &mut result, start).map_err(|_| "mach-o file read failed")?;
                Ok(result)
            }
        }
    }

    fn borrow_bytes(self, offset: u64, len: usize) -> Result<Option<&'a [u8]>, &'static str> {
        let start = self.slice(offset, len as u64)?.start;
        match self.input {
            Input::Bytes(bytes) => {
                let start = usize::try_from(start).map_err(|_| "mach-o offset range")?;
                let source = bytes
                    .get(start..)
                    .and_then(|tail| tail.get(..len))
                    .ok_or("truncated mach-o input")?;
                Ok(Some(source))
            }
            Input::File(_) => Ok(None),
        }
    }
}

#[cfg(unix)]
fn read_exact_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    file.read_exact_at(buf, offset)
}

#[cfg(windows)]
fn read_exact_at(file: &File, mut buf: &mut [u8], mut offset: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        match file.seek_read(buf, offset) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "failed to fill whole buffer",
                ));
            }
            Ok(count) => {
                buf = &mut buf[count..];
                offset = offset.checked_add(count as u64).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "offset overflow")
                })?;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn read_exact_at(_file: &File, _buf: &mut [u8], _offset: u64) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "positioned file reads are unsupported on this platform",
    ))
}

fn word(bytes: Region<'_>, offset: u64, big: bool) -> Result<u32, &'static str> {
    let value = bytes.read(offset)?;
    Ok(if big {
        u32::from_be_bytes(value)
    } else {
        u32::from_le_bytes(value)
    })
}

fn wide(bytes: Region<'_>, offset: u64) -> Result<u64, &'static str> {
    Ok(u64::from_be_bytes(bytes.read(offset)?))
}

fn normalized_subtype(subtype: u32) -> u32 {
    subtype & CPU_SUBTYPE_MASK
}

fn is_supported_slice(cpu: u32, subtype: u32) -> bool {
    matches!(
        (cpu, normalized_subtype(subtype)),
        (ARM64, ARM64_SUBTYPE_ALL | ARM64_SUBTYPE_E)
            | (X86_64, X86_64_SUBTYPE_ALL | X86_64_SUBTYPE_H)
    )
}

fn is_runnable_arm64(cpu: u32, subtype: u32) -> bool {
    cpu == ARM64 && normalized_subtype(subtype) == ARM64_SUBTYPE_ALL
}

fn validate_load_commands_slice(table: &[u8], count: usize) -> Result<bool, &'static str> {
    let mut offset = 0_usize;
    let mut uuid_count = 0_usize;
    let mut uuid_valid = true;
    for _ in 0..count {
        let cmd_end = offset.checked_add(4).ok_or("load-command overflow")?;
        let length_end = offset.checked_add(8).ok_or("load-command overflow")?;
        let cmd_bytes: [u8; 4] = table
            .get(offset..cmd_end)
            .and_then(|slice| slice.try_into().ok())
            .ok_or("mach-o command exceeds declared region")?;
        let length_bytes: [u8; 4] = table
            .get(cmd_end..length_end)
            .and_then(|slice| slice.try_into().ok())
            .ok_or("mach-o command exceeds declared region")?;
        let cmd = u32::from_le_bytes(cmd_bytes);
        let length = usize::try_from(u32::from_le_bytes(length_bytes))
            .map_err(|_| "load-command overflow")?;
        // Mach-O command sizes are aligned to eight bytes.
        if length < 8 || length & 7 != 0 {
            return Err("invalid mach-o load command");
        }
        let next = offset.checked_add(length).ok_or("load-command overflow")?;
        if next > table.len() {
            return Err("mach-o command exceeds declared region");
        }
        if cmd == LC_UUID {
            uuid_count += 1;
            if length != 24 || table[offset + 8..offset + 24].iter().all(|&b| b == 0) {
                uuid_valid = false;
            }
        }
        offset = next;
    }
    if offset != table.len() {
        return Err("mach-o command size mismatch");
    }
    Ok(uuid_count == 1 && uuid_valid)
}

fn thin(bytes: Region<'_>, role: Role) -> Result<ThinSliceFacts, &'static str> {
    if bytes.len < 32 {
        return Err("64-bit little-endian mach-o required");
    }
    let header = bytes.read::<32>(0)?;
    let header_word = |offset: usize| -> u32 {
        u32::from_le_bytes([
            header[offset],
            header[offset + 1],
            header[offset + 2],
            header[offset + 3],
        ])
    };
    if header_word(0) != MH_MAGIC_64 {
        return Err("64-bit little-endian mach-o required");
    }
    let cpu = header_word(4);
    let subtype = header_word(8);
    if !is_supported_slice(cpu, subtype) {
        return Err("unsupported mach-o architecture/subtype");
    }
    let kind = header_word(12);
    let expected = match role {
        Role::Helper => kind == MH_EXECUTE,
        Role::Module => matches!(kind, MH_DYLIB | MH_BUNDLE),
    };
    if !expected || header_word(28) != 0 {
        return Err("mach-o binary role refused");
    }
    let count = header_word(16) as usize;
    let size = u64::from(header_word(20));
    let end = 32 + size;
    if count == 0 || count > 4096 || size < count as u64 * 8 || end > bytes.len {
        return Err("mach-o load-command bounds refused");
    }
    if let Ok(table_len) = usize::try_from(size) {
        if let Some(table) = bytes.borrow_bytes(32, table_len)? {
            let uuid_valid_unique = validate_load_commands_slice(table, count)?;
            return Ok(ThinSliceFacts {
                cpu,
                subtype,
                filetype: kind,
                sizeofcmds: size,
                uuid_valid_unique,
            });
        }
        if table_len <= MAX_BUFFERED_LOAD_COMMANDS {
            let table = bytes.read_buffered(32, table_len)?;
            let uuid_valid_unique = validate_load_commands_slice(&table, count)?;
            return Ok(ThinSliceFacts {
                cpu,
                subtype,
                filetype: kind,
                sizeofcmds: size,
                uuid_valid_unique,
            });
        }
    }
    let mut offset = 32_u64;
    let mut uuid_count = 0_usize;
    let mut uuid_valid = true;
    for _ in 0..count {
        let cmd = word(bytes, offset, false)?;
        let length = u64::from(word(bytes, offset + 4, false)?);
        if length < 8 || length & 7 != 0 {
            return Err("invalid mach-o load command");
        }
        let next = offset.checked_add(length).ok_or("load-command overflow")?;
        if next > end {
            return Err("mach-o command exceeds declared region");
        }
        if cmd == LC_UUID {
            uuid_count += 1;
            if length != 24 {
                uuid_valid = false;
            } else {
                let uuid_bytes = bytes.read::<16>(offset + 8)?;
                if uuid_bytes.iter().all(|&b| b == 0) {
                    uuid_valid = false;
                }
            }
        }
        offset = next;
    }
    if offset != end {
        return Err("mach-o command size mismatch");
    }
    Ok(ThinSliceFacts {
        cpu,
        subtype,
        filetype: kind,
        sizeofcmds: size,
        uuid_valid_unique: uuid_count == 1 && uuid_valid,
    })
}

pub fn inspect(bytes: &[u8], role: Role) -> Result<Image, &'static str> {
    inspect_region_detailed(
        Region {
            input: Input::Bytes(bytes),
            start: 0,
            len: bytes.len() as u64,
        },
        role,
    )
    .map(|summary| summary.image)
}

pub fn inspect_file(file: &File, len: u64) -> Result<Image, &'static str> {
    inspect_region_detailed(
        Region {
            input: Input::File(file),
            start: 0,
            len,
        },
        Role::Module,
    )
    .map(|summary| summary.image)
}

/// Validate strict thin arm64 (`subtype == 0`) Mach-O image with exact role
/// (`Helper => MH_EXECUTE`, `Module => MH_DYLIB`), unique non-zero `LC_UUID`,
/// bounded load commands (`<= 1 MiB`), and exact SHA-256 digest.
pub fn validate_strict_thin_arm64(
    bytes: &[u8],
    expected_sha256: &str,
    role: Role,
) -> Result<(), String> {
    if bytes.len() < 32 || bytes.len() as u64 > MAX_BINARY {
        return Err("Mach-O image bound refused".into());
    }
    let facts = thin(
        Region {
            input: Input::Bytes(bytes),
            start: 0,
            len: bytes.len() as u64,
        },
        role,
    )
    .map_err(str::to_owned)?;
    let exact_filetype = match role {
        Role::Helper => MH_EXECUTE,
        Role::Module => MH_DYLIB,
    };
    if facts.cpu != ARM64 || facts.subtype != ARM64_SUBTYPE_ALL || facts.filetype != exact_filetype
    {
        return Err("only thin arm64 ORIGINAL image role admitted".into());
    }
    if facts.sizeofcmds > MAX_BUFFERED_LOAD_COMMANDS as u64 {
        return Err("Mach-O load-command capacity".into());
    }
    if !facts.uuid_valid_unique {
        return Err("Mach-O UUID missing/duplicate/size".into());
    }
    if hash(bytes) != expected_sha256 {
        return Err("Mach-O trailing commands/digest changed".into());
    }
    Ok(())
}

/// Validate thin or universal/fat arm64 Mach-O headers via positioned reads and
/// compute the executable's SHA-256 in a single 64 KiB streaming pass (handling
/// binaries larger than `MAX_BINARY` without full-file RAM allocation).
///
/// Returns `(executable_sha256, strict_thin_arm64_module)`.
pub fn inspect_file_and_stream_sha256(path: &Path) -> Result<(String, bool), String> {
    let mut file = crate::common::open_regular_nofollow(path)
        .map_err(|e| format!("mach-o executable open failed: {e}"))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("mach-o executable metadata failed: {e}"))?;
    if !meta.is_file() {
        return Err("mach-o executable is not a regular file".into());
    }
    let file_len = meta.len();
    let summary = inspect_region_detailed(
        Region {
            input: Input::File(&file),
            start: 0,
            len: file_len,
        },
        Role::Module,
    )
    .map_err(str::to_owned)?;

    file.seek(SeekFrom::Start(0))
        .map_err(|e| format!("mach-o executable rewind failed: {e}"))?;
    let mut hasher = Sha256::new();
    let mut buf = [0_u8; HASH_CHUNK_BYTES];
    let mut total_read = 0_u64;
    loop {
        let n = match file.read(&mut buf) {
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("mach-o executable read failed: {e}")),
        };
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total_read = total_read
            .checked_add(n as u64)
            .ok_or("mach-o executable size overflow")?;
    }
    if total_read != file_len {
        return Err("mach-o executable size changed during hashing".into());
    }
    Ok((
        digest_hex(hasher.finalize().into()),
        summary.strict_thin_arm64_module,
    ))
}

fn inspect_region_detailed(
    bytes: Region<'_>,
    role: Role,
) -> Result<InspectionSummary, &'static str> {
    let magic = word(bytes, 0, true)?;
    if magic == 0xcffa_edfe {
        let facts = thin(bytes, role)?;
        if !is_runnable_arm64(facts.cpu, facts.subtype) {
            return Err("native arm64 slice required; no translation fallback");
        }
        let strict_thin_arm64_module = facts.subtype == ARM64_SUBTYPE_ALL
            && facts.filetype == MH_DYLIB
            && facts.uuid_valid_unique;
        return Ok(InspectionSummary {
            image: Image::ThinArm64,
            strict_thin_arm64_module,
        });
    }
    let large = match magic {
        0xcafe_babe => false,
        0xcafe_babf => true,
        _ => return Err("unsupported mach-o container"),
    };
    let count = word(bytes, 4, true)? as usize;
    if count == 0 || count > MAX_SLICES {
        return Err("fat mach-o slice count refused");
    }
    let width = if large { 32 } else { 20 };
    let header_end = 8 + count as u64 * width;
    if header_end > bytes.len {
        return Err("truncated fat mach-o table");
    }
    let mut regions = [(0_u64, 0_u64); MAX_SLICES];
    let mut architectures = [(0_u32, 0_u32); MAX_SLICES];
    let mut arm64 = false;
    for index in 0..count {
        let base = 8 + index as u64 * width;
        let cpu = word(bytes, base, true)?;
        let subtype = word(bytes, base + 4, true)?;
        let (offset, size, alignment) = if large {
            if word(bytes, base + 28, true)? != 0 {
                return Err("fat mach-o reserved field refused");
            }
            (
                wide(bytes, base + 8)?,
                wide(bytes, base + 16)?,
                word(bytes, base + 24, true)?,
            )
        } else {
            (
                u64::from(word(bytes, base + 8, true)?),
                u64::from(word(bytes, base + 12, true)?),
                word(bytes, base + 16, true)?,
            )
        };
        let align = 1_u64
            .checked_shl(alignment)
            .ok_or("fat alignment overflow")?;
        let end = offset.checked_add(size).ok_or("fat slice overflow")?;
        if offset < header_end || size < 32 || offset % align != 0 || end > bytes.len {
            return Err("fat mach-o slice range refused");
        }
        let slice = bytes.slice(offset, size)?;
        let facts = thin(slice, role)?;
        let declared = (cpu, normalized_subtype(subtype));
        let actual = (facts.cpu, normalized_subtype(facts.subtype));
        if actual != declared || architectures[..index].contains(&declared) {
            return Err("fat slice architecture mismatch or duplicate");
        }
        architectures[index] = declared;
        regions[index] = (offset, end);
        arm64 |= is_runnable_arm64(facts.cpu, facts.subtype);
    }
    let regions = &mut regions[..count];
    regions.sort_unstable();
    if regions.windows(2).any(|pair| pair[0].1 > pair[1].0) || !arm64 {
        return Err("overlapping slices or absent native arm64 slice");
    }
    Ok(InspectionSummary {
        image: Image::UniversalArm64,
        strict_thin_arm64_module: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(cpu: u32, subtype: u32, kind: u32) -> Vec<u8> {
        [0xfeed_facf, cpu, subtype, kind, 1, 8, 0, 0, 0, 8]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect()
    }

    fn fat() -> Vec<u8> {
        let mut result = [
            0xcafe_babe_u32,
            2,
            ARM64,
            0,
            64,
            40,
            3,
            X86_64,
            3,
            104,
            40,
            3,
        ]
        .into_iter()
        .flat_map(u32::to_be_bytes)
        .collect::<Vec<_>>();
        result.resize(64, 0);
        result.extend(image(ARM64, 0, 8));
        result.extend(image(X86_64, 3, 8));
        result
    }

    #[test]
    fn native_and_universal_slices_require_actual_matching_roles() {
        assert_eq!(
            inspect(&image(ARM64, 0, 8), Role::Module),
            Ok(Image::ThinArm64)
        );
        assert_eq!(inspect(&fat(), Role::Module), Ok(Image::UniversalArm64));
        assert!(inspect(&image(X86_64, 3, 8), Role::Module).is_err());
        assert!(inspect(&fat(), Role::Helper).is_err());
        let mut mismatched = fat();
        mismatched[104 + 4..104 + 8].copy_from_slice(&ARM64.to_le_bytes());
        assert!(inspect(&mismatched, Role::Module).is_err());
    }

    #[test]
    fn malformed_slice_tables_and_load_commands_refuse() {
        for (offset, value) in [(4, 9_u32), (16, 32), (20, u32::MAX), (40, 64)] {
            let mut bytes = fat();
            bytes[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
            assert!(inspect(&bytes, Role::Module).is_err(), "offset {offset}");
        }
        let mut bytes = image(ARM64, 0, 8);
        bytes[36..40].copy_from_slice(&16_u32.to_le_bytes());
        assert!(inspect(&bytes, Role::Module).is_err());
        bytes[36..40].copy_from_slice(&9_u32.to_le_bytes());
        assert_eq!(
            inspect(&bytes, Role::Module),
            Err("invalid mach-o load command")
        );
        for end in [0, 4, 8, 31, 32, 39] {
            assert!(inspect(&bytes[..end], Role::Module).is_err());
        }
    }

    #[test]
    fn positioned_file_inspection_reads_fat_slices_and_refuses_truncated_files() {
        let bytes = fat();
        let temp = crate::test_temp::TestTempFile::write("hex-macho-file", ".bin", &bytes);
        let file = File::open(&*temp).unwrap();
        assert_eq!(
            inspect_file(&file, bytes.len() as u64),
            Ok(Image::UniversalArm64)
        );
        drop(file);
        std::fs::write(&*temp, &bytes[..bytes.len() - 4]).unwrap();
        let truncated = File::open(&*temp).unwrap();
        assert_eq!(
            inspect_file(&truncated, bytes.len() as u64),
            Err("mach-o file read failed")
        );
    }

    fn fat_with_slices(slices: &[(u32, u32, u32)]) -> Vec<u8> {
        let mut header = [0xcafe_babe_u32, slices.len() as u32]
            .into_iter()
            .flat_map(u32::to_be_bytes)
            .collect::<Vec<_>>();
        let header_size = 8 + slices.len() * 20;
        let first_offset = (header_size + 7) & !7;
        let mut body = Vec::new();
        let mut cursor = first_offset;
        for &(cpu, subtype, kind) in slices {
            let slice = image(cpu, subtype, kind);
            let slice_len = slice.len();
            header.extend(
                [cpu, subtype, cursor as u32, slice_len as u32, 3]
                    .into_iter()
                    .flat_map(u32::to_be_bytes),
            );
            body.extend(slice);
            cursor += slice_len;
        }
        header.resize(first_offset, 0);
        header.extend(body);
        header
    }

    #[test]
    fn universal_binaries_with_arm64e_and_x86_64h_slices_admit_when_arm64_present() {
        const ARM64E_PTRAUTH: u32 = 0x8000_0000 | ARM64_SUBTYPE_E;
        let universal = fat_with_slices(&[
            (ARM64, ARM64_SUBTYPE_ALL, 8),
            (ARM64, ARM64E_PTRAUTH, 8),
            (X86_64, X86_64_SUBTYPE_H, 8),
        ]);
        assert_eq!(inspect(&universal, Role::Module), Ok(Image::UniversalArm64));

        let plain_arm64e = fat_with_slices(&[
            (ARM64, ARM64_SUBTYPE_ALL, 8),
            (ARM64, ARM64_SUBTYPE_E, 8),
            (X86_64, X86_64_SUBTYPE_ALL, 8),
        ]);
        assert_eq!(
            inspect(&plain_arm64e, Role::Module),
            Ok(Image::UniversalArm64)
        );

        assert!(inspect(&image(ARM64, ARM64E_PTRAUTH, 8), Role::Module).is_err());
        let no_runnable_arm64 =
            fat_with_slices(&[(ARM64, ARM64E_PTRAUTH, 8), (X86_64, X86_64_SUBTYPE_H, 8)]);
        assert!(inspect(&no_runnable_arm64, Role::Module).is_err());

        let duplicate_arm64e = fat_with_slices(&[
            (ARM64, ARM64_SUBTYPE_ALL, 8),
            (ARM64, ARM64_SUBTYPE_E, 8),
            (ARM64, ARM64E_PTRAUTH, 8),
        ]);
        assert!(inspect(&duplicate_arm64e, Role::Module).is_err());
    }

    #[test]
    fn buffered_load_command_validation_checks_multi_command_file_slices() {
        let command_count = 64_u32;
        let command_size = 16_u32;
        let table_size = command_count * command_size;
        let mut bytes = [
            0xfeed_facf,
            ARM64,
            ARM64_SUBTYPE_ALL,
            8,
            command_count,
            table_size,
            0,
            0,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect::<Vec<_>>();
        for idx in 0..command_count {
            bytes.extend(idx.to_le_bytes());
            bytes.extend(command_size.to_le_bytes());
            bytes.extend([0_u8; 8]);
        }
        let temp = crate::test_temp::TestTempFile::write("hex-macho-multi-cmd", ".bin", &bytes);
        let file = File::open(&*temp).unwrap();
        assert_eq!(
            inspect_file(&file, bytes.len() as u64),
            Ok(Image::ThinArm64)
        );
    }

    #[cfg(unix)]
    #[test]
    fn inspect_file_and_stream_sha256_refuses_symlinks() {
        let target = crate::test_temp::TestTempFile::write("hex-macho-sym-target", ".bin", b"data");
        let link_path = target.with_extension("symlink");
        std::os::unix::fs::symlink(&*target, &link_path).unwrap();
        let result = inspect_file_and_stream_sha256(&link_path);
        let _ = std::fs::remove_file(&link_path);
        let err = result.expect_err("symlink must be refused by O_NOFOLLOW");
        assert!(err.contains("symlink"), "unexpected error: {err}");
    }
}
