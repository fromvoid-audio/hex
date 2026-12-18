//! Version-bound declaration selector; not a security/allocator attestation.
use std::ffi::OsStr;

pub fn supported_codegen_flags(flags: Option<&OsStr>) -> bool {
    // Coverage counters do not replace the pinned standard library or
    // change the Arc constructor. Match Cargo's entire argument vector.
    flags.is_none_or(|value| value.is_empty() || value == "-Cinstrument-coverage")
}

pub const COMMIT: &str = "4a4ef493e3a1488c6e321570238084b38948f6db";
pub struct Observation<'a> {
    pub verbose: &'a str,
    pub host: &'a str,
    pub target: &'a str,
    pub ordinary_install: bool,
    pub unsupported_inputs: bool,
}
pub fn decide(observed: Observation<'_>) -> Result<(), &'static str> {
    if observed.unsupported_inputs {
        return Err("unsupported_wrapper_or_ambiguous_flags");
    }
    if !observed.ordinary_install {
        return Err("missing_or_nonstandard_install_metadata");
    }
    if observed.host != observed.target
        || !matches!(
            observed.target,
            "x86_64-unknown-linux-gnu" | "aarch64-apple-darwin" | "x86_64-pc-windows-msvc"
        )
    {
        return Err("unsupported_or_cross_target");
    }
    if field(observed.verbose, "release: ") != Some("1.94.0")
        || field(observed.verbose, "commit-hash: ") != Some(COMMIT)
        || field(observed.verbose, "host: ") != Some(observed.host)
    {
        return Err("unsupported_or_malformed_compiler");
    }
    Ok(())
}
fn field<'a>(value: &'a str, key: &str) -> Option<&'a str> {
    let mut values = value.lines().filter_map(|line| line.strip_prefix(key));
    let first = values.next()?;
    values.next().is_none().then_some(first)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn coverage_does_not_admit_additional_or_ambiguous_codegen_inputs() {
        assert!(supported_codegen_flags(None));
        assert!(supported_codegen_flags(Some(OsStr::new(""))));
        for other in [
            "-Cinstrument-coverage\u{1f}--sysroot=other",
            "-Copt-level=3\u{1f}-Cinstrument-coverage",
            "-Cinstrument-coverage -Ctarget-cpu=native",
            "-Cinstrument-coverage=off",
            "-Zrandomize-layout",
        ] {
            assert!(!supported_codegen_flags(Some(OsStr::new(other))), "{other}");
        }
        assert!(supported_codegen_flags(Some(OsStr::new(
            "-Cinstrument-coverage"
        ))));
    }

    fn check(
        verbose: &str,
        host: &str,
        target: &str,
        installed: bool,
        flags: bool,
    ) -> Result<(), &'static str> {
        decide(Observation {
            verbose,
            host,
            target,
            ordinary_install: installed,
            unsupported_inputs: flags,
        })
    }
    #[test]
    fn ordinary_native_supported_and_every_unsupported_input_refuses() {
        for target in [
            "x86_64-unknown-linux-gnu",
            "aarch64-apple-darwin",
            "x86_64-pc-windows-msvc",
        ] {
            let metadata = format!("release: 1.94.0\ncommit-hash: {COMMIT}\nhost: {target}\n");
            assert!(check(&metadata, target, target, true, false).is_ok());
            assert!(check(&metadata, target, target, false, false).is_err());
            assert!(check(&metadata, target, target, true, true).is_err());
            assert!(check(&metadata, target, "unknown", true, false).is_err());
            assert!(check(&metadata, "other", target, true, false).is_err());
            assert!(
                check(
                    &metadata.replace(COMMIT, "unknown"),
                    target,
                    target,
                    true,
                    false
                )
                .is_err()
            );
            assert!(
                check(
                    &metadata.replace("1.94.0", "1.94.1"),
                    target,
                    target,
                    true,
                    false
                )
                .is_err()
            );
            assert!(
                check(
                    &format!("{metadata}release: 1.94.0\n"),
                    target,
                    target,
                    true,
                    false
                )
                .is_err()
            );
            assert!(check("", target, target, true, false).is_err());
        }
    }
}
