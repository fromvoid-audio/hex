//! Static ORIGINAL thin arm64 image validation. No native loader or
//! authentication claim. Delegates to the consolidated audited Mach-O parser
//! in `hex_scan_supervisor::macho`.
use hex_scan_supervisor::macho::{Role, validate_strict_thin_arm64};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageRole {
    Helper,
    Module,
}

pub fn validate(bytes: &[u8], expected: &str, role: ImageRole) -> Result<(), String> {
    let macho_role = match role {
        ImageRole::Helper => Role::Helper,
        ImageRole::Module => Role::Module,
    };
    validate_strict_thin_arm64(bytes, expected, macho_role)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::hash;
    fn image(role: ImageRole) -> Vec<u8> {
        let mut b = vec![0u8; 56];
        for (at, n) in [
            (0, 0xfeedfacf_u32),
            (4, 0x0100000c),
            (12, if role == ImageRole::Helper { 2 } else { 6 }),
            (16, 1),
            (20, 24),
            (32, 0x1b),
            (36, 24),
        ] {
            b[at..at + 4].copy_from_slice(&n.to_le_bytes());
        }
        b[40..56].fill(1);
        b
    }
    #[test]
    fn roles_and_digest_are_closed() {
        let b = image(ImageRole::Helper);
        assert!(validate(&b, &hash(&b), ImageRole::Helper).is_ok());
        assert!(validate(&b, &hash(&b), ImageRole::Module).is_err());
        assert!(validate(&b, &"a".repeat(64), ImageRole::Helper).is_err());
        let b = image(ImageRole::Module);
        assert!(validate(&b, &hash(&b), ImageRole::Module).is_ok());
    }
    #[test]
    fn malformed_headers_and_every_truncation_refuse() {
        let b = image(ImageRole::Helper);
        for n in 0..b.len() {
            assert!(validate(&b[..n], &hash(&b[..n]), ImageRole::Helper).is_err());
        }
        let mut unaligned = b.clone();
        unaligned[36..40].copy_from_slice(&23_u32.to_le_bytes());
        assert_eq!(
            validate(&unaligned, &hash(&unaligned), ImageRole::Helper),
            Err("invalid mach-o load command".into())
        );
        for (at, n) in [
            (0, 0xcafebabe_u32),
            (4, 0x01000007),
            (8, 2),
            (12, 8),
            (16, 0),
            (16, 4097),
            (20, u32::MAX),
            (28, 1),
            (36, 0),
            (36, 7),
            (36, 16),
            (32, 0x1c),
        ] {
            let mut bad = b.clone();
            bad[at..at + 4].copy_from_slice(&n.to_le_bytes());
            assert!(
                validate(&bad, &hash(&bad), ImageRole::Helper).is_err(),
                "{at}:{n}"
            );
        }
    }
}
