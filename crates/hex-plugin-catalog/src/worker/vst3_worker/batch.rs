//! Public VST3 scan entry points, catalog cache reuse, and bounded batch scanning.

use super::super::*;
use super::{DiscoveryOutcome, discover, discovery_app_path};

/// One selected scan. Caller runs this on a background control executor and
/// retains the cancellation owner until this result arrives.
pub fn scan(catalog_path: &Path, app: &Path, path: PathBuf, token: Token) -> Update {
    scan_with_deadline(catalog_path, app, path, token, ScanDeadline::default())
}

/// Scan one selected bundle with a validated per-bundle deadline.
pub fn scan_with_deadline(
    catalog_path: &Path,
    app: &Path,
    path: PathBuf,
    token: Token,
    deadline: ScanDeadline,
) -> Update {
    if !crate::path_valid(&path) || path.extension().and_then(|s| s.to_str()) != Some("vst3") {
        return Update {
            catalog: None,
            diagnostics: None,
            status: "select one absolute bounded .vst3 bundle path".into(),
        };
    }
    match Catalog::load(catalog_path) {
        Ok(catalog)
            if catalog
                .entries
                .len()
                .saturating_add(catalog.clap_entries.len())
                >= crate::MAX_MODULES
                && !catalog.entries.iter().any(|entry| entry.path == path) =>
        {
            return Update {
                catalog: None,
                diagnostics: None,
                status: "plugin catalog module capacity reached".into(),
            };
        }
        Ok(_) => {}
        Err(error) => {
            return Update {
                catalog: None,
                diagnostics: None,
                status: error,
            };
        }
    }
    // An explicit selection always runs, even for a remembered failure.
    let outcome = discover(app, &path, None, &token, deadline);
    let failure_identity = outcome.failure_identity();
    let DiscoveryOutcome {
        result,
        diagnostics,
        ..
    } = outcome;
    // The atomic transition is the cancellation/publication linearization point.
    match token.begin_publication() {
        Ok(true) => {}
        Ok(false) => {
            return Update {
                catalog: None,
                diagnostics: Some(diagnostics),
                status: "scan cancelled · catalog unchanged".into(),
            };
        }
        Err(status) => {
            return Update {
                catalog: None,
                diagnostics: Some(diagnostics),
                status,
            };
        }
    }
    let status = match &result {
        Ok(_) => "vst3 discovered".into(),
        Err(error) => error.clone(),
    };
    match crate::storage::update(catalog_path, |catalog| match result {
        Ok(found) => catalog.record(path, Ok(found)),
        Err(error) => catalog.record_failure(path, error, failure_identity),
    }) {
        Ok(publication) => Update {
            catalog: Some(publication.catalog),
            diagnostics: Some(diagnostics),
            status: publication.warning.unwrap_or(status),
        },
        Err(error) => Update {
            catalog: None,
            diagnostics: Some(diagnostics),
            status: format!("{status} · catalog update failed: {error}"),
        },
    }
}

/// Explicit trusted standard folders. Resolution and enumeration stay on control.
pub fn scan_standard(catalog_path: &Path, app: &Path, token: Token) -> Update {
    scan_standard_with_deadline(catalog_path, app, token, ScanDeadline::default())
}

/// Scan trusted standard folders with a validated per-bundle deadline.
pub fn scan_standard_with_deadline(
    catalog_path: &Path,
    app: &Path,
    token: Token,
    deadline: ScanDeadline,
) -> Update {
    match crate::format::backend(crate::PluginFormat::Vst3).standard_roots() {
        Ok(roots) => scan_folders_with_deadline(catalog_path, app, &roots, token, deadline),
        Err(status) => Update {
            catalog: None,
            diagnostics: None,
            status,
        },
    }
}

/// One bounded batch; each native chain retires before the next can start.
/// A bundle that previously failed with an unchanged identity is skipped without
/// running its code. A bundle whose native cleanup is unconfirmed is recorded as
/// a failure and stops further launches, but every result already obtained is
/// still published. Cancelled batches never promote their pending metadata. The
/// short final writer transaction merges fresh state, preserving other windows'
/// records.
pub fn scan_folders(catalog_path: &Path, app: &Path, roots: &[PathBuf], token: Token) -> Update {
    scan_folders_with_deadline(catalog_path, app, roots, token, ScanDeadline::default())
}

/// Scan a bounded folder batch with the same deadline for each bundle.
pub fn scan_folders_with_deadline(
    catalog_path: &Path,
    app: &Path,
    roots: &[PathBuf],
    token: Token,
    deadline: ScanDeadline,
) -> Update {
    scan_folders_with_mode(
        catalog_path,
        app,
        roots,
        token,
        deadline,
        ScanMode::Incremental,
    )
}

/// Run the requested folder policy with a common per-bundle deadline.
pub fn scan_folders_with_mode(
    catalog_path: &Path,
    app: &Path,
    roots: &[PathBuf],
    token: Token,
    deadline: ScanDeadline,
    mode: ScanMode,
) -> Update {
    let mut diagnostics = None;
    let mut run = || -> Result<(Vec<Recorded>, String), String> {
        let mut staged = Catalog::load(catalog_path)?;
        let enumeration = crate::format::backend(crate::PluginFormat::Vst3)
            .enumerate(roots, &mut || token.cancelled())?;
        let mut paths: std::collections::BTreeSet<_> = staged
            .entries
            .iter()
            .map(|entry| entry.path.clone())
            .collect();
        paths.extend(enumeration.bundles.iter().cloned());
        if paths.len().saturating_add(staged.clap_entries.len()) > crate::MAX_MODULES {
            return Err("plugin catalog module capacity reached before scanning".into());
        }
        let package = Package::inspect(app)?;
        let tools = ScanTools {
            scan: &package.scan_sha256,
            receipt: &package.build.receipt_sha256,
            helper: &package.build.helper_sha256,
        };
        let batch = scan_batch(
            &mut staged,
            enumeration.bundles,
            &token,
            &mut diagnostics,
            |catalog, path| cached_result(mode, catalog, path, tools),
            |path| discover(app, path, Some(&package), &token, deadline),
        )?;
        Ok((
            batch.results,
            format!(
                "vst3 scan {} · {} discovered · {} failed · {} unchanged failures skipped · {} unchanged plug-ins reused · {} linked entries skipped{}",
                if batch.stopped.is_some() {
                    "stopped early"
                } else {
                    "complete"
                },
                batch.successful,
                batch.failed,
                batch.skipped,
                batch.reused,
                enumeration.skipped_links,
                batch
                    .stopped
                    .map(|(remaining, error)| format!(
                        " · native cleanup unconfirmed · {error} · {remaining} not scanned"
                    ))
                    .unwrap_or_default(),
            ),
        ))
    };
    let (results, status) = match run() {
        Ok(value) => value,
        Err(status) => {
            return Update {
                catalog: None,
                diagnostics,
                status,
            };
        }
    };
    match token.begin_publication() {
        Ok(true) => {}
        Ok(false) => {
            return Update {
                catalog: None,
                diagnostics,
                status: "folder scan cancelled · catalog unchanged".into(),
            };
        }
        Err(status) => {
            return Update {
                catalog: None,
                diagnostics,
                status,
            };
        }
    }
    if results.is_empty() {
        // A cache hit still returns the latest catalog so the browser can refresh
        // availability, including missing bundles, without writing the cache.
        return match Catalog::load(catalog_path) {
            Ok(catalog) => Update {
                catalog: Some(catalog),
                diagnostics,
                status,
            },
            Err(error) => Update {
                catalog: None,
                diagnostics,
                status: format!("folder scan catalog reload failed: {error}"),
            },
        };
    }
    match crate::storage::update(catalog_path, |catalog| {
        for recorded in &results {
            recorded.apply(catalog)?;
        }
        Ok(())
    }) {
        Ok(publication) => Update {
            catalog: Some(publication.catalog),
            diagnostics,
            status: publication.warning.unwrap_or(status),
        },
        Err(error) => Update {
            catalog: None,
            diagnostics,
            status: format!("folder scan catalog update failed: {error}"),
        },
    }
}

/// One pending batch record, replayed under the final writer lock.
pub(in crate::worker) struct Recorded {
    pub(in crate::worker) path: PathBuf,
    pub(in crate::worker) result: Result<(Report, String), String>,
    pub(in crate::worker) failed_scan: Option<FailedScan>,
}
impl Recorded {
    pub(in crate::worker) fn apply(&self, catalog: &mut Catalog) -> Result<(), String> {
        match &self.result {
            Ok(found) => catalog.record(self.path.clone(), Ok(found.clone())),
            Err(error) => {
                catalog.record_failure(self.path.clone(), error.clone(), self.failed_scan.clone())
            }
        }
    }

    pub(in crate::worker) fn apply_incremental(
        &self,
        catalog: &mut Catalog,
    ) -> Result<(usize, usize), String> {
        match &self.result {
            Ok(found) => {
                catalog.record_outcome_incremental(self.path.clone(), Ok(found.clone()), None)
            }
            Err(error) => catalog.record_outcome_incremental(
                self.path.clone(),
                Err(error.clone()),
                self.failed_scan.clone(),
            ),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::worker) enum CachedResult {
    Success,
    Failure,
}

#[derive(Clone, Copy)]
pub(in crate::worker) struct ScanTools<'a> {
    pub(in crate::worker) scan: &'a str,
    pub(in crate::worker) receipt: &'a str,
    pub(in crate::worker) helper: &'a str,
}

pub(in crate::worker) fn cached_result(
    mode: ScanMode,
    catalog: &Catalog,
    path: &Path,
    tools: ScanTools<'_>,
) -> Option<CachedResult> {
    if mode == ScanMode::Full {
        return None;
    }
    let entry = catalog.entries.iter().find(|entry| entry.path == path)?;
    if entry.failure.is_some() {
        let current = Bundle::inspect(path).ok()?;
        return catalog
            .failed_unchanged(path, &current, tools.scan)
            .then_some(CachedResult::Failure);
    }
    let report = entry.last_good.as_ref()?;
    (report.receipt_sha256 == tools.receipt
        && report.helper_sha256 == tools.helper
        && report
            .discovery
            .as_ref()
            .is_some_and(|found| found.cacheable())
        && report.executable.as_ref().is_some_and(|executable| {
            crate::fingerprint::verify_vst3_unchanged(&report.bundle, executable).is_ok()
        }))
    .then_some(CachedResult::Success)
}

pub(in crate::worker) struct Batch {
    pub(in crate::worker) results: Vec<Recorded>,
    pub(in crate::worker) successful: usize,
    pub(in crate::worker) failed: usize,
    pub(in crate::worker) skipped: usize,
    pub(in crate::worker) reused: usize,
    /// Bundles left unscanned and the reason, when a chain did not retire.
    pub(in crate::worker) stopped: Option<(usize, String)>,
}

/// Sequential batch policy, separated from process launch for focused tests.
/// `reuse` can inspect the filesystem but only `discover` runs native code.
pub(in crate::worker) fn scan_batch(
    staged: &mut Catalog,
    bundles: Vec<PathBuf>,
    token: &Token,
    diagnostics: &mut Option<ScanDiagnostics>,
    mut reuse: impl FnMut(&Catalog, &Path) -> Option<CachedResult>,
    mut discover: impl FnMut(&Path) -> DiscoveryOutcome,
) -> Result<Batch, String> {
    let mut batch = Batch {
        results: Vec::new(),
        successful: 0,
        failed: 0,
        skipped: 0,
        reused: 0,
        stopped: None,
    };
    let total = bundles.len();
    let mut estimated_bytes = serde_json::to_vec(staged)
        .map_err(|e| format!("catalog staging failed: {e}"))?
        .len();
    for (index, path) in bundles.into_iter().enumerate() {
        if token.cancelled() {
            return Err("folder scan cancelled · catalog unchanged".into());
        }
        if let Some(cached) = reuse(staged, &path) {
            match cached {
                CachedResult::Success => batch.reused += 1,
                CachedResult::Failure => batch.skipped += 1,
            }
            continue;
        }
        let outcome = discover(&path);
        let failure_identity = outcome.failure_identity();
        if outcome.result.is_err() || diagnostics.is_none() {
            *diagnostics = Some(outcome.diagnostics);
        }
        if token.cancelled() {
            return Err("folder scan cancelled · catalog unchanged".into());
        }
        let retired = outcome.chain_retired;
        let result = if retired {
            outcome
                .result
                .map(|(mut report, source)| {
                    report.stdout.clear();
                    report.stderr.clear();
                    (report, source)
                })
                .map_err(|error| crate::sanitize_failure(&error))
        } else {
            // Metadata from a chain that did not retire is never accepted.
            Err(crate::sanitize_failure(
                &outcome
                    .result
                    .err()
                    .unwrap_or_else(|| "scanner retirement not established".into()),
            ))
        };
        let recorded = Recorded {
            path,
            result,
            failed_scan: failure_identity,
        };
        if recorded.result.is_ok() {
            batch.successful += 1;
        } else {
            batch.failed += 1;
        }
        let stop_reason = (!retired)
            .then(|| recorded.result.as_ref().err().cloned())
            .flatten();
        let (prev_bytes, new_bytes) = recorded.apply_incremental(staged)?;
        estimated_bytes = estimated_bytes
            .saturating_sub(prev_bytes)
            .saturating_add(new_bytes);
        if estimated_bytes > crate::MAX_CATALOG_BYTES {
            let exact = serde_json::to_vec(staged)
                .map_err(|e| format!("catalog staging failed: {e}"))?
                .len();
            estimated_bytes = exact;
            if exact > crate::MAX_CATALOG_BYTES {
                return Err("folder scan catalog byte bound exceeded · catalog unchanged".into());
            }
        }
        batch.results.push(recorded);
        if let Some(error) = stop_reason {
            // One native chain at a time: never launch another while this one
            // may still be alive. Results so far are still published.
            batch.stopped = Some((total - index - 1, error));
            break;
        }
    }
    staged.validate()?;
    if serde_json::to_vec(staged)
        .map_err(|e| format!("catalog staging failed: {e}"))?
        .len()
        > crate::MAX_CATALOG_BYTES
    {
        return Err("folder scan catalog byte bound exceeded · catalog unchanged".into());
    }
    Ok(batch)
}

pub fn available_app() -> Result<PathBuf, String> {
    let executable =
        std::env::current_exe().map_err(|error| format!("app executable unavailable: {error}"))?;
    // Source launch selects its verified tools explicitly. An installed app
    // always uses its own bundle and cannot be redirected by this setting.
    let launch_app = std::env::var_os("HEX_LAUNCH_DISCOVERY_APP").map(PathBuf::from);
    let app = discovery_app_path(&executable, launch_app.as_deref())?;
    Package::inspect(&app)?;
    Ok(app)
}
