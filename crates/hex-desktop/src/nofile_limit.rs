//! Startup `RLIMIT_NOFILE` floor for `hex-desktop`.
//!
//! macOS `launchd` starts GUI applications and default sessions with a soft
//! `RLIMIT_NOFILE` of 256 while allowing a higher hard limit (`RLIM_INFINITY`
//! / `OPEN_MAX = 10240`). A project with dozens of live VST3 workers (3 sockets
//! each), offline export VST3 workers (3 sockets each), bounded audio stream
//! reader pools, stem writers, and GPUI/CoreAudio descriptors legitimately
//! exceeds 256 open file descriptors and fails during export with `EMFILE`
//! (`Too many open files`, os error 24).
//!
//! Raising the soft limit once at process startup—before acquiring leases,
//! opening logs, or spawning workers—keeps the process well above Hex's
//! designed concurrent descriptor budget while respecting the OS hard limit
//! and never lowering an already higher limit.

/// Target soft open-file limit (`OPEN_MAX` on macOS per `setrlimit(2)`).
pub(crate) const TARGET_NOFILE: u64 = 10_240;

/// Minimum soft open-file limit expected for large projects and VST3 exports.
/// Below this threshold, startup records a diagnostic warning.
pub(crate) const MIN_RECOMMENDED_NOFILE: u64 = 1_024;

/// Descending targets attempted when a platform caps `setrlimit(RLIMIT_NOFILE)`
/// below [`TARGET_NOFILE`] (for example a lower `kern.maxfilesperproc`).
const FALLBACK_TARGETS: [u64; 4] = [TARGET_NOFILE, 4_096, 2_048, MIN_RECOMMENDED_NOFILE];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LimitValue {
    Finite(u64),
    Unlimited,
}

impl std::fmt::Display for LimitValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Finite(value) => write!(f, "{value}"),
            Self::Unlimited => f.write_str("unlimited"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NofileLimitReport {
    pub(crate) previous_soft: Option<LimitValue>,
    pub(crate) effective_soft: Option<LimitValue>,
    pub(crate) hard: Option<LimitValue>,
    pub(crate) raised: bool,
    pub(crate) error: Option<String>,
}

impl NofileLimitReport {
    pub(crate) fn effective_soft_u64(&self) -> Option<u64> {
        match self.effective_soft? {
            LimitValue::Finite(value) => Some(value),
            LimitValue::Unlimited => Some(u64::MAX),
        }
    }

    /// Lowercase single-field diagnostic summary for the startup log line.
    pub(crate) fn summary(&self) -> String {
        match (self.effective_soft, self.hard) {
            (Some(soft), Some(hard)) if self.raised => match self.previous_soft {
                Some(prev) => format!("nofile={soft}/{hard} (raised from {prev})"),
                None => format!("nofile={soft}/{hard}"),
            },
            (Some(soft), Some(hard)) => format!("nofile={soft}/{hard}"),
            _ => "nofile=unavailable".to_owned(),
        }
    }

    /// Lowercase startup warning when the limit could not be raised or remains
    /// below [`MIN_RECOMMENDED_NOFILE`].
    pub(crate) fn warning(&self) -> Option<String> {
        if let Some(error) = &self.error {
            let detail = match (self.effective_soft, self.hard) {
                (Some(soft), Some(hard)) => format!(" (effective={soft}, hard={hard})"),
                _ => String::new(),
            };
            return Some(format!(
                "failed to raise open-file limit{detail}: {}",
                error.to_ascii_lowercase()
            ));
        }
        if let Some(LimitValue::Finite(soft)) = self.effective_soft
            && soft < MIN_RECOMMENDED_NOFILE
        {
            let hard = self
                .hard
                .map_or_else(|| "unknown".to_owned(), |value| value.to_string());
            return Some(format!(
                "open-file limit is low (soft={soft}, hard={hard}); large projects or exports may fail with too many open files"
            ));
        }
        None
    }
}

/// Raise the current process's soft `RLIMIT_NOFILE` up to [`TARGET_NOFILE`]
/// (clamped to the current hard limit) without ever lowering an existing limit.
pub(crate) fn raise_process_nofile_limit() -> NofileLimitReport {
    #[cfg(unix)]
    {
        use nix::sys::resource::{RLIM_INFINITY, Resource, getrlimit, setrlimit};

        let decode = |value: nix::sys::resource::rlim_t| {
            if value == RLIM_INFINITY {
                LimitValue::Unlimited
            } else {
                LimitValue::Finite(value)
            }
        };
        let encode = |value: LimitValue| -> Result<nix::sys::resource::rlim_t, String> {
            match value {
                LimitValue::Unlimited => Ok(RLIM_INFINITY),
                LimitValue::Finite(raw) => nix::sys::resource::rlim_t::try_from(raw)
                    .map_err(|_| "open-file limit exceeds platform rlim_t".to_owned()),
            }
        };

        raise_nofile_limit_with(
            || {
                getrlimit(Resource::RLIMIT_NOFILE)
                    .map(|(soft, hard)| (decode(soft), decode(hard)))
                    .map_err(|err| err.to_string())
            },
            |soft, hard| {
                let soft_raw = encode(soft)?;
                let hard_raw = encode(hard)?;
                setrlimit(Resource::RLIMIT_NOFILE, soft_raw, hard_raw)
                    .map_err(|err| err.to_string())
            },
        )
    }

    #[cfg(not(unix))]
    {
        NofileLimitReport {
            previous_soft: None,
            effective_soft: None,
            hard: None,
            raised: false,
            error: None,
        }
    }
}

fn raise_nofile_limit_with(
    mut get_limit: impl FnMut() -> Result<(LimitValue, LimitValue), String>,
    mut set_limit: impl FnMut(LimitValue, LimitValue) -> Result<(), String>,
) -> NofileLimitReport {
    let (soft, hard) = match get_limit() {
        Ok(limits) => limits,
        Err(error) => {
            return NofileLimitReport {
                previous_soft: None,
                effective_soft: None,
                hard: None,
                raised: false,
                error: Some(error),
            };
        }
    };

    let LimitValue::Finite(current_soft) = soft else {
        return NofileLimitReport {
            previous_soft: Some(soft),
            effective_soft: Some(soft),
            hard: Some(hard),
            raised: false,
            error: None,
        };
    };

    if current_soft >= TARGET_NOFILE {
        return NofileLimitReport {
            previous_soft: Some(soft),
            effective_soft: Some(soft),
            hard: Some(hard),
            raised: false,
            error: None,
        };
    }

    let mut last_attempted: Option<u64> = None;
    let mut last_error: Option<String> = None;
    for candidate in FALLBACK_TARGETS {
        let desired = match hard {
            LimitValue::Unlimited => candidate,
            LimitValue::Finite(hard_limit) => candidate.min(hard_limit),
        };
        if desired <= current_soft || last_attempted == Some(desired) {
            continue;
        }
        last_attempted = Some(desired);
        match set_limit(LimitValue::Finite(desired), hard) {
            Ok(()) => {
                let (effective_soft, effective_hard) =
                    get_limit().unwrap_or((LimitValue::Finite(desired), hard));
                return NofileLimitReport {
                    previous_soft: Some(soft),
                    effective_soft: Some(effective_soft),
                    hard: Some(effective_hard),
                    raised: true,
                    error: None,
                };
            }
            Err(error) => {
                last_error = Some(error);
            }
        }
    }

    NofileLimitReport {
        previous_soft: Some(soft),
        effective_soft: Some(soft),
        hard: Some(hard),
        raised: false,
        error: last_error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn raises_macos_default_256_soft_limit_to_target_with_unlimited_hard_limit() {
        let current = Cell::new((LimitValue::Finite(256), LimitValue::Unlimited));
        let mut calls = Vec::new();
        let report = raise_nofile_limit_with(
            || Ok(current.get()),
            |soft, hard| {
                calls.push((soft, hard));
                current.set((soft, hard));
                Ok(())
            },
        );
        assert_eq!(
            calls,
            vec![(LimitValue::Finite(TARGET_NOFILE), LimitValue::Unlimited)]
        );
        assert!(report.raised);
        assert_eq!(report.previous_soft, Some(LimitValue::Finite(256)));
        assert_eq!(
            report.effective_soft,
            Some(LimitValue::Finite(TARGET_NOFILE))
        );
        assert_eq!(report.hard, Some(LimitValue::Unlimited));
        assert_eq!(report.error, None);
        assert_eq!(report.warning(), None);
        assert_eq!(
            report.summary(),
            format!("nofile={TARGET_NOFILE}/unlimited (raised from 256)")
        );
    }

    #[test]
    fn never_lowers_already_high_soft_limit() {
        let mut set_called = false;
        let report = raise_nofile_limit_with(
            || Ok((LimitValue::Finite(1_048_575), LimitValue::Unlimited)),
            |_, _| {
                set_called = true;
                Ok(())
            },
        );
        assert!(!set_called);
        assert!(!report.raised);
        assert_eq!(report.effective_soft, Some(LimitValue::Finite(1_048_575)));
        assert_eq!(report.warning(), None);
        assert_eq!(report.summary(), "nofile=1048575/unlimited");
    }

    #[test]
    fn clamps_target_to_finite_hard_limit_without_redundant_retries() {
        let current = Cell::new((LimitValue::Finite(256), LimitValue::Finite(2_048)));
        let mut calls = Vec::new();
        let report = raise_nofile_limit_with(
            || Ok(current.get()),
            |soft, hard| {
                calls.push((soft, hard));
                current.set((soft, hard));
                Ok(())
            },
        );
        assert_eq!(
            calls,
            vec![(LimitValue::Finite(2_048), LimitValue::Finite(2_048))]
        );
        assert!(report.raised);
        assert_eq!(report.effective_soft, Some(LimitValue::Finite(2_048)));
        assert_eq!(report.warning(), None);
    }

    #[test]
    fn falls_back_to_lower_target_when_kernel_rejects_higher_target() {
        let current = Cell::new((LimitValue::Finite(256), LimitValue::Unlimited));
        let mut calls = Vec::new();
        let report = raise_nofile_limit_with(
            || Ok(current.get()),
            |soft, hard| {
                calls.push((soft, hard));
                if soft == LimitValue::Finite(TARGET_NOFILE) {
                    return Err("EINVAL: Invalid argument".to_owned());
                }
                current.set((soft, hard));
                Ok(())
            },
        );
        assert_eq!(
            calls,
            vec![
                (LimitValue::Finite(TARGET_NOFILE), LimitValue::Unlimited),
                (LimitValue::Finite(4_096), LimitValue::Unlimited),
            ]
        );
        assert!(report.raised);
        assert_eq!(report.effective_soft, Some(LimitValue::Finite(4_096)));
        assert_eq!(report.error, None);
        assert_eq!(report.warning(), None);
    }

    #[test]
    fn warns_when_hard_limit_pins_soft_below_recommended_minimum() {
        let mut set_called = false;
        let report = raise_nofile_limit_with(
            || Ok((LimitValue::Finite(256), LimitValue::Finite(256))),
            |_, _| {
                set_called = true;
                Ok(())
            },
        );
        assert!(!set_called);
        assert!(!report.raised);
        assert_eq!(report.error, None);
        let warning = report
            .warning()
            .expect("pinned 256 limit must emit startup warning");
        assert!(warning.contains("soft=256"));
        assert!(warning.contains("hard=256"));
    }

    #[test]
    fn reports_warning_when_setrlimit_fails_for_all_candidates() {
        let report = raise_nofile_limit_with(
            || Ok((LimitValue::Finite(256), LimitValue::Unlimited)),
            |_, _| Err("EPERM: Operation not permitted".to_owned()),
        );
        assert!(!report.raised);
        assert_eq!(report.effective_soft, Some(LimitValue::Finite(256)));
        let warning = report
            .warning()
            .expect("setrlimit failure must emit startup warning");
        assert!(warning.contains("failed to raise open-file limit"));
        assert!(warning.contains("effective=256"));
        assert!(warning.contains("eperm"));
    }

    #[test]
    fn raises_to_low_hard_limit_and_still_warns_when_below_recommended() {
        let current = Cell::new((LimitValue::Finite(256), LimitValue::Finite(512)));
        let report = raise_nofile_limit_with(
            || Ok(current.get()),
            |soft, hard| {
                current.set((soft, hard));
                Ok(())
            },
        );
        assert!(report.raised);
        assert_eq!(report.effective_soft, Some(LimitValue::Finite(512)));
        assert_eq!(report.summary(), "nofile=512/512 (raised from 256)");
        let warning = report
            .warning()
            .expect("soft=512 remains below recommended minimum");
        assert!(warning.contains("soft=512"));
        assert!(warning.contains("hard=512"));
    }

    #[test]
    fn reports_unavailable_and_warning_when_getrlimit_fails() {
        let report = raise_nofile_limit_with(
            || Err("EFAULT: Bad address".to_owned()),
            |_, _| panic!("set_limit must not run when get_limit fails"),
        );
        assert!(!report.raised);
        assert_eq!(report.summary(), "nofile=unavailable");
        let warning = report
            .warning()
            .expect("getrlimit failure must emit startup warning");
        assert!(warning.contains("failed to raise open-file limit"));
        assert!(warning.contains("efault"));
    }

    #[cfg(unix)]
    #[test]
    fn real_process_raises_from_macos_256_limit_and_opens_over_300_sockets() {
        use std::os::unix::net::UnixStream;
        use std::process::Command;

        const CHILD_ENV: &str = "HEX_TEST_NOFILE_CHILD";
        if std::env::var_os(CHILD_ENV).is_some() {
            // Confirm this child actually started under the macOS launchd default (256).
            let (initial_soft, _) =
                nix::sys::resource::getrlimit(nix::sys::resource::Resource::RLIMIT_NOFILE)
                    .expect("getrlimit must succeed");
            assert_eq!(
                initial_soft, 256,
                "child must start at soft RLIMIT_NOFILE=256"
            );

            // Before raising, opening >256 descriptors fails with EMFILE (os error 24).
            {
                let mut pairs = Vec::new();
                let mut hit_emfile = false;
                for _ in 0..160 {
                    match UnixStream::pair() {
                        Ok(pair) => pairs.push(pair),
                        Err(err) if err.raw_os_error() == Some(24) => {
                            hit_emfile = true;
                            break;
                        }
                        Err(err) => panic!("unexpected UnixStream::pair error before raise: {err}"),
                    }
                }
                assert!(
                    hit_emfile,
                    "expected EMFILE (os error 24) before raising from 256"
                );
            }

            // Now apply the desktop startup fix and confirm >300 descriptors open cleanly.
            let report = raise_process_nofile_limit();
            assert!(
                report.raised,
                "expected RLIMIT_NOFILE to be raised from 256, got {report:?}"
            );
            assert_eq!(report.error, None);
            assert!(
                matches!(report.effective_soft, Some(LimitValue::Finite(n)) if n >= MIN_RECOMMENDED_NOFILE),
                "expected effective soft limit >= {MIN_RECOMMENDED_NOFILE}, got {report:?}"
            );

            let mut pairs = Vec::with_capacity(160);
            for i in 0..160 {
                pairs.push(
                    UnixStream::pair()
                        .unwrap_or_else(|err| panic!("socket pair {i} failed after raise: {err}")),
                );
            }
            assert_eq!(pairs.len(), 160);
            return;
        }

        let exe = std::env::current_exe().expect("test binary path");
        let output = Command::new("/bin/sh")
            .arg("-c")
            .arg(r#"ulimit -Sn 256 && exec "$1" --exact nofile_limit::tests::real_process_raises_from_macos_256_limit_and_opens_over_300_sockets --nocapture"#)
            .arg("hex-nofile-test")
            .arg(&exe)
            .env(CHILD_ENV, "1")
            .output()
            .expect("spawn lowered-nofile child");
        assert!(
            output.status.success(),
            "child test failed (status={:?})\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
}
