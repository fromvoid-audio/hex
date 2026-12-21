//! Public VST3 scan entry points, catalog cache reuse, and bounded batch scanning.

use super::super::*;
use super::{DiscoveryOutcome, discover, discovery_app_path};
use hex_plugin_scan::folder::existing_plain_dir;
use std::collections::BTreeSet;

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

// A missing root can be an offline volume. Only an absent bundle beneath a
// reachable scan root is a deletion. Linked or inaccessible paths are ambiguous.
fn missing_bundle(path: &Path, roots: &[PathBuf]) -> bool {
    roots
        .iter()
        .any(|root| path.starts_with(root) && matches!(existing_plain_dir(root, "vst3"), Ok(true)))
        && matches!(existing_plain_dir(path, "vst3"), Ok(false))
}

/// Reclaim module, class and byte capacity before admitting replacements.
/// Only paths from the starting catalog are candidates for the final update.
fn stage_folder(staged: &mut Catalog, roots: &[PathBuf], bundles: &[PathBuf]) -> BTreeSet<PathBuf> {
    let mut removed = BTreeSet::new();
    staged.entries.retain(|entry| {
        if bundles.binary_search(&entry.path).is_ok() || !missing_bundle(&entry.path, roots) {
            return true;
        }
        removed.insert(entry.path.clone());
        false
    });
    removed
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
    scan_folder_batch(catalog_path, roots, token, Some((app, deadline, mode)))
}

/// Reconcile existing records without launching native code or admitting new bundles.
pub fn refresh_vst3_folders(catalog_path: &Path, roots: &[PathBuf], token: Token) -> Update {
    scan_folder_batch(catalog_path, roots, token, None)
}

fn scan_folder_batch(
    catalog_path: &Path,
    roots: &[PathBuf],
    token: Token,
    discovery: Option<(&Path, ScanDeadline, ScanMode)>,
) -> Update {
    let mut diagnostics = None;
    let mut run = || -> Result<_, String> {
        let mut staged = Catalog::load(catalog_path)?;
        let enumeration = crate::format::backend(crate::PluginFormat::Vst3)
            .enumerate(roots, &mut || token.cancelled())?;
        let removed = stage_folder(&mut staged, roots, &enumeration.bundles);
        let Some((app, deadline, mode)) = discovery else {
            return Ok((
                Vec::new(),
                removed,
                "vst3 folders refreshed · discovery unavailable · use ./launch".to_owned(),
            ));
        };
        let mut paths: BTreeSet<_> = enumeration.bundles.iter().collect();
        paths.extend(staged.entries.iter().map(|entry| &entry.path));
        if paths.len().saturating_add(staged.clap_entries.len()) > crate::MAX_MODULES {
            return Err("plugin catalog module capacity reached before scanning".into());
        }
        let package = Package::inspect(app)?;
        let batch = scan_batch(
            &mut staged,
            enumeration.bundles,
            &token,
            &mut diagnostics,
            |catalog, path| cached_result(mode, catalog, path),
            |path| discover(app, path, Some(&package), &token, deadline),
        )?;
        Ok((
            batch.results,
            removed,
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
    let (results, mut removed, status) = match run() {
        Ok(value) => value,
        Err(status) => {
            return Update {
                catalog: None,
                diagnostics,
                status,
            };
        }
    };
    // Discovery may take a long time. Recheck before taking the writer lock so a
    // bundle restored during scanning keeps its current record.
    removed.retain(|path| missing_bundle(path, roots));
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
    if results.is_empty() && removed.is_empty() {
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
    let mut removed_count = 0;
    match crate::storage::update(catalog_path, |catalog| {
        let before = catalog.entries.len();
        catalog
            .entries
            .retain(|entry| !removed.contains(&entry.path));
        removed_count = before - catalog.entries.len();
        for recorded in &results {
            recorded.apply(catalog)?;
        }
        Ok(())
    }) {
        Ok(publication) => Update {
            catalog: Some(publication.catalog),
            diagnostics,
            status: publication.warning.unwrap_or_else(|| {
                if removed_count == 0 {
                    status
                } else {
                    format!("{removed_count} removed · {status}")
                }
            }),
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

pub(in crate::worker) fn cached_result(
    mode: ScanMode,
    catalog: &Catalog,
    path: &Path,
) -> Option<CachedResult> {
    if mode == ScanMode::Full {
        return None;
    }
    let entry = catalog.entries.iter().find(|entry| entry.path == path)?;
    if entry.failure.is_some() {
        let current = Bundle::inspect(path).ok()?;
        return catalog
            .failed_unchanged(path, &current)
            .then_some(CachedResult::Failure);
    }
    let report = entry.last_good.as_ref()?;
    (report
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn only_deleted_vst3_bundles_under_available_scan_roots_are_pruned() {
        let temp = crate::test_temp::TestTempDir::new_canonical("hex-vst3-prune");
        let root = temp.join("plugins");
        let offline = temp.join("offline");
        fs::create_dir(&root).unwrap();
        let kept = root.join("Kept.vst3");
        fs::create_dir(&kept).unwrap();
        let linked = root.join("Linked.vst3");
        std::os::unix::fs::symlink(temp.join("missing"), &linked).unwrap();
        let deleted = root.join("vendor/Deleted.vst3");
        let protected = [
            kept,
            linked,
            offline.join("Offline.vst3"),
            temp.join("plugins-other/Outside.vst3"),
        ];
        let mut catalog = Catalog::default();
        for path in protected.iter().chain([&deleted]) {
            catalog
                .record(path.clone(), Err("previous failure".into()))
                .unwrap();
        }
        catalog
            .record_clap(root.join("Other.clap"), Err("clap failure".into()))
            .unwrap();
        let roots = [root, offline];
        let scan = crate::roots::enumerate(&roots, || false).unwrap();
        let removed = stage_folder(&mut catalog, &roots, &scan.bundles);
        assert_eq!(removed, BTreeSet::from([deleted]));
        assert_eq!(catalog.entries.len(), protected.len());
        assert!(
            catalog
                .entries
                .iter()
                .all(|entry| protected.contains(&entry.path))
        );
        assert_eq!(catalog.clap_entries.len(), 1);
    }
}
