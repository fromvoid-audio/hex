//! Build-only qualification for an `sccache` `RUSTC_WRAPPER`.
//!
//! Verifies that `RUSTC_WRAPPER` is `sccache` (not an arbitrary wrapper script
//! or alternate compiler) and that invoking it in front of the already-qualified
//! pinned `rustc` preserves `-Vv` and `--print sysroot` verbatim. Not a
//! security, signature, or runtime-allocator attestation.
use std::path::Path;

pub fn is_sccache_binary(wrapper: &Path) -> bool {
    let Some(name) = wrapper.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    #[cfg(windows)]
    {
        name.eq_ignore_ascii_case("sccache") || name.eq_ignore_ascii_case("sccache.exe")
    }
    #[cfg(not(windows))]
    {
        name == "sccache"
    }
}

pub fn valid_version(output: &str) -> bool {
    let trimmed = output.trim();
    if trimmed.contains('\n') || trimmed.contains('\r') {
        return false;
    }
    let Some(version) = trimmed.strip_prefix("sccache ") else {
        return false;
    };
    let mut chars = version.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_digit()
        && version.contains('.')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '+'))
}

pub fn matching_passthrough(
    compiler_verbose: &str,
    wrapped_verbose: &str,
    wrapped_sysroot: &str,
    root: &Path,
) -> bool {
    wrapped_verbose.trim() == compiler_verbose.trim() && Path::new(wrapped_sysroot.trim()) == root
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_sccache_binary_names() {
        assert!(is_sccache_binary(Path::new("sccache")));
        assert!(is_sccache_binary(Path::new("/usr/local/bin/sccache")));
        #[cfg(windows)]
        {
            assert!(is_sccache_binary(Path::new(
                r"C:\tools\sccache\sccache.exe"
            )));
            assert!(is_sccache_binary(Path::new("SCCACHE.EXE")));
        }
        assert!(!is_sccache_binary(Path::new("unsupported")));
        assert!(!is_sccache_binary(Path::new("rustc")));
        assert!(!is_sccache_binary(Path::new("clippy-driver")));
        assert!(!is_sccache_binary(Path::new("my-sccache")));
        assert!(!is_sccache_binary(Path::new("")));
    }

    #[test]
    fn validates_single_line_sccache_semver() {
        assert!(valid_version("sccache 0.20.1\n"));
        assert!(valid_version("sccache 0.10.0-pre.1+g1234\r\n"));
        assert!(!valid_version("sccache\n"));
        assert!(!valid_version("sccache 0.20.1 extra\n"));
        assert!(!valid_version("sccache 0.20.1\nsecond line\n"));
        assert!(!valid_version("rustc 1.94.0\n"));
        assert!(!valid_version("sccache dev\n"));
    }

    #[test]
    fn verifies_passthrough_verbose_and_sysroot_verbatim() {
        let verbose = "rustc 1.94.0 (4a4ef493e 2026-03-02)\nrelease: 1.94.0\n";
        let root = Path::new("/toolchain/1.94.0");
        assert!(matching_passthrough(
            verbose,
            verbose,
            "/toolchain/1.94.0\n",
            root
        ));
        assert!(!matching_passthrough(
            verbose,
            "rustc 1.95.0\n",
            "/toolchain/1.94.0\n",
            root
        ));
        assert!(!matching_passthrough(
            verbose,
            verbose,
            "/toolchain/other\n",
            root
        ));
    }
}
