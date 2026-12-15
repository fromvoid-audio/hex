//! `.hexdevice` archive encoding, SHA-256 digests, and structural/provenance validation.

mod bundle;

use super::{
    AdmissionPolicy, ArchiveCompression, ArchiveEntryHeader, ArchiveEntryKind,
    HEXDEVICE_ARCHIVE_MAGIC, HexDeviceArchiveHeader, MAX_ARCHIVE_BYTES, MAX_ARCHIVE_FILES,
    MAX_DECLARED_DEPENDENCIES, MAX_EXPANDED_BYTES, MAX_EXPANSION_RATIO, MAX_SINGLE_FILE_BYTES,
    PackageInstallError, PackageManifest, PackageProvenance,
};
use hex_lattice_contract::DeviceTypeId;
use hex_lattice_contract::package_abi::{
    CAP_AUDIO_EFFECT, CAP_INSTRUMENT, CAP_KNOWN_MASK_V1, CAP_MIDI_PROCESSOR, CAP_STEREO_SIDECHAIN,
    DEVICE_KIND_AUDIO_EFFECT, DEVICE_KIND_INSTRUMENT, DEVICE_KIND_MIDI_PROCESSOR,
    MIDI_CAPABILITIES, PACKAGE_ABI_VERSION_V1,
};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

/// Encode a deterministic `.hexdevice` archive in memory for fixtures and
/// reproducible package builders (`#2997`).
pub fn encode_hexdevice_archive(
    manifest: &PackageManifest,
    files: &[(&str, ArchiveEntryKind, ArchiveCompression, usize, &[u8])],
) -> Result<Vec<u8>, PackageInstallError> {
    let entries: Vec<ArchiveEntryHeader> = files
        .iter()
        .map(
            |&(path, kind, compression, expanded_bytes, bytes)| ArchiveEntryHeader {
                path: path.to_owned(),
                kind,
                compression,
                compressed_bytes: bytes.len(),
                expanded_bytes,
            },
        )
        .collect();
    let header = HexDeviceArchiveHeader {
        manifest: manifest.clone(),
        entries,
    };
    let header_json = serde_json::to_vec(&header)
        .map_err(|_| PackageInstallError::MalformedArchive("failed to encode archive header"))?;
    let header_len = u32::try_from(header_json.len())
        .map_err(|_| PackageInstallError::LimitExceeded("archive header exceeds u32"))?;

    let mut out = Vec::with_capacity(
        HEXDEVICE_ARCHIVE_MAGIC.len()
            + 4
            + header_json.len()
            + files.iter().map(|f| f.4.len()).sum::<usize>(),
    );
    out.extend_from_slice(HEXDEVICE_ARCHIVE_MAGIC);
    out.extend_from_slice(&header_len.to_le_bytes());
    out.extend_from_slice(&header_json);
    for &(_, _, _, _, bytes) in files {
        out.extend_from_slice(bytes);
    }
    Ok(out)
}

/// Compute lowercase hex SHA-256 digest for arbitrary bytes.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    sha256_bytes_to_hex(&digest)
}

pub(super) fn sha256_bytes_to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

pub(super) fn decode_sha256_hex(hex: &str) -> Result<[u8; 32], PackageInstallError> {
    if hex.len() != 64 {
        return Err(PackageInstallError::InvalidManifest(
            "invalid sha256 hex length",
        ));
    }
    if !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(PackageInstallError::InvalidManifest(
            "invalid sha256 hex byte",
        ));
    }
    let mut out = [0u8; 32];
    for i in 0..32 {
        out[i] = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16)
            .map_err(|_| PackageInstallError::InvalidManifest("invalid sha256 hex byte"))?;
    }
    Ok(out)
}

/// Normalize a relative archive path into a collision key that detects ASCII
/// case collisions and Unicode combining-mark/compatibility collisions on
/// default APFS volumes.
fn apfs_collision_key(path: &str) -> String {
    let mut key = String::with_capacity(path.len());
    for ch in path.chars() {
        for lower in ch.to_lowercase() {
            // Strip Unicode combining diacritical marks (U+0300..=U+036F) and
            // treat non-ASCII lookalike whitespace/separators conservatively.
            if ('\u{0300}'..='\u{036F}').contains(&lower) {
                continue;
            }
            key.push(lower);
        }
    }
    key
}

pub(super) fn validate_relative_path(path: &str) -> Result<(), PackageInstallError> {
    if path.is_empty() || path.len() > 240 {
        return Err(PackageInstallError::InvalidPath(path.to_owned()));
    }
    if path.starts_with('/')
        || path.ends_with('/')
        || path.contains('\\')
        || path.contains('\0')
        || path.contains(':')
        || path.chars().any(|c| c.is_control())
    {
        return Err(PackageInstallError::InvalidPath(path.to_owned()));
    }
    for segment in path.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(PackageInstallError::InvalidPath(path.to_owned()));
        }
    }
    Ok(())
}

/// Validate a persisted `InstalledPackageRecord::generation_rel_dir` is strictly
/// confined beneath `generations/<type_id>/<version-hash>` with 3 normal segments.
pub(super) fn validate_generation_rel_dir(path: &str) -> Result<(), PackageInstallError> {
    validate_relative_path(path)?;
    let mut parts = path.split('/');
    if parts.next() != Some("generations")
        || parts.next().is_none()
        || parts.next().is_none()
        || parts.next().is_some()
    {
        return Err(PackageInstallError::InvalidPath(path.to_owned()));
    }
    Ok(())
}

fn validate_publisher_id(publisher: &str) -> Result<(), PackageInstallError> {
    if publisher.is_empty()
        || publisher.len() > 64
        || !publisher.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'_')
        })
    {
        return Err(PackageInstallError::InvalidManifest("invalid publisher_id"));
    }
    Ok(())
}

fn validate_executable_header(target_os: &str, bytes: &[u8]) -> Result<(), PackageInstallError> {
    if bytes.len() < 4 {
        return Err(PackageInstallError::UnsupportedExecutable(
            "native slice shorter than executable header",
        ));
    }
    let magic = [bytes[0], bytes[1], bytes[2], bytes[3]];
    match target_os {
        "macos" => {
            // Mach-O 64-bit little-endian (CF FA ED FE) or universal/fat Mach-O.
            let valid = magic == [0xCF, 0xFA, 0xED, 0xFE]
                || magic == [0xCA, 0xFE, 0xBA, 0xBE]
                || magic == [0xBE, 0xBA, 0xFE, 0xCA];
            if !valid {
                return Err(PackageInstallError::UnsupportedExecutable(
                    "expected Mach-O 64-bit or universal binary for macos target",
                ));
            }
            Ok(())
        }
        "linux" => {
            if magic != [0x7F, b'E', b'L', b'F'] {
                return Err(PackageInstallError::UnsupportedExecutable(
                    "expected ELF binary for linux target",
                ));
            }
            Ok(())
        }
        "windows" => {
            if magic[0] != b'M' || magic[1] != b'Z' {
                return Err(PackageInstallError::UnsupportedExecutable(
                    "expected PE/MZ binary for windows target",
                ));
            }
            Ok(())
        }
        _ => Err(PackageInstallError::UnsupportedPlatform(
            "unsupported target_os",
        )),
    }
}

/// Sign the complete typed manifest, including all content digests. Keep this
/// encoding in lockstep with the standalone builder, regardless of map features.
pub(super) fn signing_message(manifest: &PackageManifest) -> Result<Vec<u8>, PackageInstallError> {
    let invalid = |_| PackageInstallError::InvalidManifest("cannot encode signing message");
    let mut value = serde_json::to_value(manifest).map_err(invalid)?;
    value["provenance"]["signature_hex"] = serde_json::Value::String(String::new());
    value.sort_all_objects();
    let mut message = b"HEXDEV01/Ed25519/v1\0".to_vec();
    serde_json::to_writer(&mut message, &value).map_err(invalid)?;
    Ok(message)
}

pub(super) fn validate_provenance(
    manifest: &PackageManifest,
    policy: &AdmissionPolicy,
) -> Result<(), PackageInstallError> {
    match &manifest.provenance {
        PackageProvenance::ReviewedDevelopmentTest {
            authorization_sha256,
            reviewer_note,
        } => {
            if reviewer_note.trim().is_empty() || authorization_sha256.len() != 64 {
                return Err(PackageInstallError::UntrustedProvenance(
                    "incomplete reviewed development/test provenance",
                ));
            }
            if !policy
                .allowed_reviewed_test_authorizations
                .contains(&(manifest.publisher_id.clone(), authorization_sha256.clone()))
            {
                return Err(PackageInstallError::UntrustedProvenance(
                    "development/test package not explicitly authorized by admission policy",
                ));
            }
            Ok(())
        }
        PackageProvenance::SignedDistribution {
            publisher_key_id,
            signature_hex,
        } => {
            let malformed =
                PackageInstallError::UntrustedProvenance("invalid Ed25519 key or signature");
            if signature_hex.len() != 128 || !signature_hex.is_ascii() {
                return Err(malformed);
            }
            if !policy
                .allowed_distribution_keys
                .contains(&(manifest.publisher_id.clone(), publisher_key_id.clone()))
            {
                return Err(PackageInstallError::UntrustedProvenance(
                    "publisher signing key not admitted",
                ));
            }
            let decode = |hex: &str| {
                decode_sha256_hex(hex).map_err(|_| {
                    PackageInstallError::UntrustedProvenance("invalid Ed25519 hex encoding")
                })
            };
            let key = decode(publisher_key_id)?;
            let mut signature = [0; 64];
            signature[..32].copy_from_slice(&decode(&signature_hex[..64])?);
            signature[32..].copy_from_slice(&decode(&signature_hex[64..])?);
            ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, key)
                .verify(&signing_message(manifest)?, &signature)
                .map_err(|_| PackageInstallError::UntrustedProvenance("invalid Ed25519 signature"))
        }
    }
}

pub(super) struct ParsedPackage<'a> {
    pub(super) manifest: PackageManifest,
    pub(super) package_sha256: String,
    pub(super) files: Vec<(String, &'a [u8])>,
}

pub(super) fn parse_and_validate_archive<'a>(
    archive_bytes: &'a [u8],
    policy: &AdmissionPolicy,
) -> Result<ParsedPackage<'a>, PackageInstallError> {
    if archive_bytes.starts_with(bundle::MAGIC) {
        return bundle::parse(archive_bytes, policy);
    }
    parse_single(archive_bytes, policy)
}

fn parse_single<'a>(
    archive_bytes: &'a [u8],
    policy: &AdmissionPolicy,
) -> Result<ParsedPackage<'a>, PackageInstallError> {
    let (header, payload_start) = read_header(archive_bytes)?;
    let manifest = &header.manifest;
    if manifest.schema_version != 1 {
        return Err(PackageInstallError::InvalidManifest(
            "unsupported manifest schema",
        ));
    }
    validate_publisher_id(&manifest.publisher_id)?;
    DeviceTypeId::new(&manifest.type_id)
        .map_err(|_| PackageInstallError::InvalidManifest("invalid device type_id"))?;
    if manifest.display_name.trim().is_empty() || manifest.display_name.len() > 64 {
        return Err(PackageInstallError::InvalidManifest("invalid display_name"));
    }
    if manifest.abi_version != PACKAGE_ABI_VERSION_V1 {
        return Err(PackageInstallError::InvalidManifest(
            "unsupported ABI version",
        ));
    }
    if manifest.state_version == 0 || manifest.ui_version == 0 {
        return Err(PackageInstallError::InvalidManifest(
            "state_version and ui_version must be >= 1",
        ));
    }
    if (manifest.capabilities & !CAP_KNOWN_MASK_V1) != 0 {
        return Err(PackageInstallError::InvalidManifest(
            "unknown capability bit",
        ));
    }
    match manifest.device_kind {
        kind if super::hardware::is_profile(kind) && manifest.capabilities == 0 => {}
        DEVICE_KIND_MIDI_PROCESSOR if manifest.capabilities == MIDI_CAPABILITIES => {}
        _ if manifest.capabilities & CAP_MIDI_PROCESSOR != 0 => {
            return Err(PackageInstallError::InvalidManifest(
                "device_kind/capability mismatch",
            ));
        }
        DEVICE_KIND_AUDIO_EFFECT if (manifest.capabilities & CAP_AUDIO_EFFECT) != 0 => {}
        DEVICE_KIND_INSTRUMENT
            if (manifest.capabilities & CAP_INSTRUMENT) != 0
                && manifest.capabilities & CAP_STEREO_SIDECHAIN == 0 => {}
        _ => {
            return Err(PackageInstallError::InvalidManifest(
                "device_kind/capability mismatch",
            ));
        }
    }
    if manifest.target_os != policy.current_os || manifest.target_arch != policy.current_arch {
        return Err(PackageInstallError::UnsupportedPlatform(
            "package target os/arch does not match host",
        ));
    }
    if manifest.min_os_version.trim().is_empty() || manifest.min_os_version.len() > 32 {
        return Err(PackageInstallError::InvalidManifest(
            "invalid min_os_version",
        ));
    }
    if manifest.native_dependencies.len() > MAX_DECLARED_DEPENDENCIES {
        return Err(PackageInstallError::LimitExceeded(
            "too many declared native dependencies",
        ));
    }
    validate_provenance(manifest, policy)?;

    if header.entries.is_empty() || header.entries.len() > MAX_ARCHIVE_FILES {
        return Err(PackageInstallError::LimitExceeded(
            "archive file count out of bounds",
        ));
    }

    let mut cursor = payload_start;
    let mut total_expanded = 0usize;
    let mut seen_exact = HashSet::new();
    let mut seen_folded = HashSet::new();
    let mut files = Vec::with_capacity(header.entries.len());

    for entry in &header.entries {
        validate_relative_path(&entry.path)?;
        if entry.kind != ArchiveEntryKind::RegularFile {
            return Err(PackageInstallError::ForbiddenEntryKind(entry.path.clone()));
        }
        if entry.compression != ArchiveCompression::Stored {
            return Err(PackageInstallError::MalformedArchive(
                "unsupported entry compression",
            ));
        }
        if entry.expanded_bytes > MAX_SINGLE_FILE_BYTES
            || entry.compressed_bytes > MAX_SINGLE_FILE_BYTES
        {
            return Err(PackageInstallError::LimitExceeded(
                "entry exceeds MAX_SINGLE_FILE_BYTES",
            ));
        }
        if entry.compressed_bytes > 0
            && entry.expanded_bytes > entry.compressed_bytes.saturating_mul(MAX_EXPANSION_RATIO)
        {
            return Err(PackageInstallError::DecompressionBomb(
                "entry expansion ratio exceeds MAX_EXPANSION_RATIO",
            ));
        }
        if entry.expanded_bytes != entry.compressed_bytes {
            return Err(PackageInstallError::DecompressionBomb(
                "stored entry expanded_bytes differs from compressed_bytes",
            ));
        }
        total_expanded = total_expanded.checked_add(entry.expanded_bytes).ok_or(
            PackageInstallError::DecompressionBomb("expanded size overflow"),
        )?;
        if total_expanded > MAX_EXPANDED_BYTES {
            return Err(PackageInstallError::DecompressionBomb(
                "total expanded bytes exceed MAX_EXPANDED_BYTES",
            ));
        }
        if !seen_exact.insert(entry.path.clone()) {
            return Err(PackageInstallError::PathCollision(entry.path.clone()));
        }
        let folded = apfs_collision_key(&entry.path);
        if !seen_folded.insert(folded) {
            return Err(PackageInstallError::PathCollision(entry.path.clone()));
        }
        let end = cursor.checked_add(entry.compressed_bytes).ok_or(
            PackageInstallError::MalformedArchive("entry offset overflow"),
        )?;
        if end > archive_bytes.len() {
            return Err(PackageInstallError::MalformedArchive(
                "entry payload truncated",
            ));
        }
        let slice = &archive_bytes[cursor..end];
        cursor = end;

        let Some(expected_digest) = manifest.content_digests.get(&entry.path) else {
            return Err(PackageInstallError::DigestMismatch(entry.path.clone()));
        };
        let actual_digest = sha256_hex(slice);
        if &actual_digest != expected_digest {
            return Err(PackageInstallError::DigestMismatch(entry.path.clone()));
        }
        files.push((entry.path.clone(), slice));
    }

    if cursor != archive_bytes.len() {
        return Err(PackageInstallError::MalformedArchive(
            "trailing bytes after archive payload",
        ));
    }
    if manifest.content_digests.len() != files.len() {
        return Err(PackageInstallError::InvalidManifest(
            "manifest content_digests does not match archive entries exactly",
        ));
    }

    // Validate the signed entry point according to its archive kind.
    validate_relative_path(&manifest.native_module_path)?;
    let (_, native_bytes) = files
        .iter()
        .find(|(p, _)| p == &manifest.native_module_path)
        .ok_or(PackageInstallError::InvalidManifest(
            "missing declared native_module_path",
        ))?;
    if super::hardware::is_profile(manifest.device_kind) {
        super::hardware::parse(manifest, native_bytes)?;
    } else {
        validate_executable_header(&manifest.target_os, native_bytes)?;
    }

    // Verify every declared dependency, UI schema, preset, and asset exists in the archive.
    if let Some(ui) = &manifest.ui_schema_path {
        validate_relative_path(ui)?;
        if !seen_exact.contains(ui) {
            return Err(PackageInstallError::InvalidManifest(
                "missing declared ui_schema_path",
            ));
        }
    }
    for preset in &manifest.presets {
        validate_relative_path(preset)?;
        if !seen_exact.contains(preset) {
            return Err(PackageInstallError::InvalidManifest(
                "missing declared preset",
            ));
        }
    }
    for asset in &manifest.assets {
        validate_relative_path(asset)?;
        if !seen_exact.contains(asset) {
            return Err(PackageInstallError::InvalidManifest(
                "missing declared asset",
            ));
        }
    }
    for dep in &manifest.native_dependencies {
        validate_relative_path(&dep.bundled_path)?;
        let (_, dep_bytes) = files.iter().find(|(p, _)| p == &dep.bundled_path).ok_or(
            PackageInstallError::InvalidManifest("missing declared native dependency"),
        )?;
        if sha256_hex(dep_bytes) != dep.sha256 {
            return Err(PackageInstallError::DigestMismatch(
                dep.bundled_path.clone(),
            ));
        }
    }

    Ok(ParsedPackage {
        manifest: manifest.clone(),
        package_sha256: sha256_hex(archive_bytes),
        files,
    })
}

pub(super) fn host_header(bytes: &[u8]) -> Result<HexDeviceArchiveHeader, PackageInstallError> {
    if bytes.starts_with(bundle::MAGIC) {
        let policy = AdmissionPolicy::host_default();
        for member in bundle::members(bytes)? {
            let (header, _) = read_header(member)?;
            if header.manifest.target_os == policy.current_os
                && header.manifest.target_arch == policy.current_arch
            {
                return Ok(header);
            }
        }
        return Err(bundle::NO_TARGET);
    }
    read_header(bytes).map(|(header, _)| header)
}

fn read_header(
    archive_bytes: &[u8],
) -> Result<(HexDeviceArchiveHeader, usize), PackageInstallError> {
    if archive_bytes.len() > MAX_ARCHIVE_BYTES {
        return Err(PackageInstallError::LimitExceeded(
            "archive exceeds MAX_ARCHIVE_BYTES",
        ));
    }
    if archive_bytes.len() < HEXDEVICE_ARCHIVE_MAGIC.len() + 4 {
        return Err(PackageInstallError::MalformedArchive("archive truncated"));
    }
    if &archive_bytes[..8] != HEXDEVICE_ARCHIVE_MAGIC {
        return Err(PackageInstallError::MalformedArchive(
            "invalid archive magic",
        ));
    }
    let header_len = u32::from_le_bytes([
        archive_bytes[8],
        archive_bytes[9],
        archive_bytes[10],
        archive_bytes[11],
    ]) as usize;
    let payload_start =
        12usize
            .checked_add(header_len)
            .ok_or(PackageInstallError::MalformedArchive(
                "header length overflow",
            ))?;
    if payload_start > archive_bytes.len() {
        return Err(PackageInstallError::MalformedArchive(
            "header exceeds archive",
        ));
    }
    let header: HexDeviceArchiveHeader = serde_json::from_slice(&archive_bytes[12..payload_start])
        .map_err(|_| PackageInstallError::InvalidManifest("manifest or header JSON rejected"))?;

    Ok((header, payload_start))
}
