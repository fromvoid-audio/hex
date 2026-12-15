//! HEXDEV02 = magic, 2..8 length-prefixed HEXDEV01 releases, Ed25519 signature
//! over all preceding bytes. The entire signed file identifies saved state.
use super::*;

pub(super) const MAGIC: &[u8; 8] = b"HEXDEV02";
pub(super) const NO_TARGET: PackageInstallError =
    PackageInstallError::UnsupportedPlatform("no device binary for this host");
const SIGNATURE_BYTES: usize = 64;
const INVALID: PackageInstallError =
    PackageInstallError::MalformedArchive("invalid multi-target device bundle");

pub(super) fn members(bytes: &[u8]) -> Result<Vec<&[u8]>, PackageInstallError> {
    if bytes.len() > MAX_ARCHIVE_BYTES || bytes.len() < MAGIC.len() + SIGNATURE_BYTES {
        return Err(INVALID);
    }
    let mut remaining = &bytes[MAGIC.len()..bytes.len() - SIGNATURE_BYTES];
    let mut members = Vec::new();
    while !remaining.is_empty() {
        let (size, rest) = remaining.split_first_chunk::<4>().ok_or(INVALID)?;
        let (member, tail) = rest
            .split_at_checked(u32::from_le_bytes(*size) as usize)
            .ok_or(INVALID)?;
        if members.len() >= 8 || !member.starts_with(HEXDEVICE_ARCHIVE_MAGIC) {
            return Err(INVALID);
        }
        members.push(member);
        remaining = tail;
    }
    if members.len() < 2 {
        return Err(INVALID);
    }
    Ok(members)
}

fn publisher_key(manifest: &PackageManifest) -> Result<&str, PackageInstallError> {
    match &manifest.provenance {
        PackageProvenance::SignedDistribution {
            publisher_key_id, ..
        } => Ok(publisher_key_id),
        _ => Err(PackageInstallError::UntrustedProvenance(
            "bundle requires signed releases",
        )),
    }
}

fn compatible(a: &PackageManifest, b: &PackageManifest) -> bool {
    a.publisher_id == b.publisher_id
        && a.type_id == b.type_id
        && a.display_name == b.display_name
        && a.versions() == b.versions()
        && a.device_kind == b.device_kind
        && a.capabilities == b.capabilities
        && a.assets == b.assets
        && a.presets == b.presets
        && a.ui_schema_path == b.ui_schema_path
        && a.assets
            .iter()
            .chain(&a.presets)
            .chain(&a.ui_schema_path)
            .all(|path| a.content_digests.get(path) == b.content_digests.get(path))
}

pub(super) fn parse<'a>(
    bytes: &'a [u8],
    policy: &AdmissionPolicy,
) -> Result<ParsedPackage<'a>, PackageInstallError> {
    let parts = members(bytes)?;
    let first = read_header(parts[0])?.0.manifest;
    let key = publisher_key(&first)?;
    let (message, signature) = bytes.split_at(bytes.len() - SIGNATURE_BYTES);
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, decode_sha256_hex(key)?)
        .verify(message, signature)
        .map_err(|_| PackageInstallError::UntrustedProvenance("invalid device bundle signature"))?;
    let mut targets = HashSet::new();
    let mut selected = None;
    for member in parts {
        let manifest = read_header(member)?.0.manifest;
        if !compatible(&first, &manifest) || publisher_key(&manifest)? != key {
            return Err(PackageInstallError::InvalidManifest(
                "incompatible bundle members",
            ));
        }
        let target = (manifest.target_os, manifest.target_arch);
        if !targets.insert(target.clone()) {
            return Err(PackageInstallError::InvalidManifest(
                "duplicate bundle target",
            ));
        }
        let mut member_policy = policy.clone();
        (member_policy.current_os, member_policy.current_arch) = target;
        let parsed = parse_single(member, &member_policy)?;
        if policy.current_os == member_policy.current_os
            && policy.current_arch == member_policy.current_arch
        {
            selected = Some(parsed);
        }
    }
    let mut selected = selected.ok_or(NO_TARGET)?;
    selected.package_sha256 = sha256_hex(bytes);
    Ok(selected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{Ed25519KeyPair, KeyPair};

    fn release(signer: &Ed25519KeyPair, arch: &str, version: u16) -> Vec<u8> {
        let fixture = crate::device_packages::tests::make_valid_archive(
            "example.audio",
            "example.test",
            (1, 0, 0),
            0,
            "",
        );
        let mut manifest = read_header(&fixture).unwrap().0.manifest;
        manifest.target_os = "macos".into();
        manifest.ui_schema_path = None;
        manifest.content_digests.clear();
        manifest.target_arch = arch.into();
        manifest.package_minor = version;
        let mut native = vec![0xcf, 0xfa, 0xed, 0xfe];
        native.extend_from_slice(arch.as_bytes());
        manifest
            .content_digests
            .insert(manifest.native_module_path.clone(), sha256_hex(&native));
        manifest.provenance = PackageProvenance::SignedDistribution {
            publisher_key_id: sha256_bytes_to_hex(signer.public_key().as_ref()),
            signature_hex: String::new(),
        };
        let signature = signer.sign(&signing_message(&manifest).unwrap());
        if let PackageProvenance::SignedDistribution { signature_hex, .. } =
            &mut manifest.provenance
        {
            *signature_hex = sha256_bytes_to_hex(signature.as_ref());
        }
        encode_hexdevice_archive(
            &manifest,
            &[(
                &manifest.native_module_path,
                ArchiveEntryKind::RegularFile,
                ArchiveCompression::Stored,
                native.len(),
                &native,
            )],
        )
        .unwrap()
    }

    #[test]
    fn bundle_authenticates_all_targets_and_pins_one_portable_identity() {
        let signer = Ed25519KeyPair::from_seed_unchecked(&[3; 32]).unwrap();
        let arm = release(&signer, "aarch64", 0);
        let intel = release(&signer, "x86_64", 0);
        let bundle = |other: &[u8]| {
            let mut out = MAGIC.to_vec();
            for member in [arm.as_slice(), other] {
                out.extend_from_slice(&(member.len() as u32).to_le_bytes());
                out.extend_from_slice(member);
            }
            out.extend_from_slice(signer.sign(&out).as_ref());
            out
        };
        let mut policy = AdmissionPolicy::host_default();
        policy.current_os = "macos".into();
        policy.allow_distribution_key(
            "example.audio",
            sha256_bytes_to_hex(signer.public_key().as_ref()),
        );
        let mut bytes = bundle(&intel);
        for arch in ["aarch64", "x86_64"] {
            policy.current_arch = arch.into();
            let parsed = parse_and_validate_archive(&bytes, &policy).unwrap();
            assert!(parsed.files[0].1.ends_with(arch.as_bytes()));
            assert_eq!(parsed.package_sha256, sha256_hex(&bytes));
        }
        assert!(parse_and_validate_archive(&bundle(&arm), &policy).is_err());
        assert!(
            parse_and_validate_archive(&bundle(&release(&signer, "x86_64", 1)), &policy).is_err()
        );
        policy.current_arch = "other".into();
        assert!(matches!(
            parse_and_validate_archive(&bytes, &policy),
            Err(PackageInstallError::UnsupportedPlatform(_))
        ));
        policy.current_arch = "x86_64".into();
        bytes[30] ^= 1;
        assert!(parse_and_validate_archive(&bytes, &policy).is_err());
        for len in [8, 63, 72, 76, bytes.len() - 1] {
            assert!(parse_and_validate_archive(&bytes[..len], &policy).is_err());
        }
    }
}
