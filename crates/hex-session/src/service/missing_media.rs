//! Read-only missing-media report, candidate checks and bounded folder search
//! for relinking a project before it opens.
//!
//! Everything here runs on control/background threads and only reads the file
//! system: user media is never written, moved or deleted. The result is a set
//! of `AssetId -> PathBuf` relinks for [`super::Request::OpenWith`], whose open
//! path still decodes and verifies every file; this module only pre-screens.
//!
//! Matching rules and limits:
//! - saved project paths take priority when locating a project folder. General
//!   search matches unverified historical assets by name and audio dimensions;
//!   saved whole-file fingerprints can also identify renamed files.
//! - device-original assets additionally carry the PCM digest verified on open.
//! - compressed WAV timing uses the declared audio frames. An unreadable or
//!   unsupported header stays unverified. Opening validates the full payload.
//! - folder search is bounded by entry count, depth and candidates per item,
//!   follows directory symlinks at most once per canonical directory, counts
//!   unreadable entries instead of failing, and stops promptly when cancelled.
use super::ProjectSource;
use super::recovery::read_source;
use hex_project::{AssetFingerprint, AssetId, Project};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

/// Header scan ceilings for candidate checks; no PCM is decoded.
const MAX_CANDIDATE_FILE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_CANDIDATE_HEADERS: usize = 64;
/// Usage rows retained per missing file; further uses are only counted.
const MAX_USAGES: usize = 16;

/// One saved asset whose file is absent at its last known location.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MissingMedia {
    pub asset: AssetId,
    /// Last known location, resolved against the project folder.
    pub expected_path: PathBuf,
    /// Saved folder-relative path, including any legacy generated-media directories.
    pub project_relative_path: Option<PathBuf>,
    pub source_fingerprint: Option<AssetFingerprint>,
    pub source_frames: u64,
    pub source_sample_rate: u32,
    /// Device-owned original whose saved content digest the open path verifies.
    pub device_original: bool,
    /// At most `MAX_USAGES` places that use this asset.
    pub usages: Vec<MediaUsage>,
    /// Total use count, including uses beyond `usages`.
    pub usage_count: usize,
}

impl MissingMedia {
    fn record_usage(&mut self, usage: impl FnOnce() -> MediaUsage) {
        self.usage_count = self.usage_count.saturating_add(1);
        if self.usages.len() < MAX_USAGES {
            self.usages.push(usage());
        }
    }

    /// File name as last saved, for display and name matching.
    pub fn file_name(&self) -> String {
        self.expected_path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
}

/// Where a missing asset is used, with user-authored names preserved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MediaUsage {
    ArrangementClip {
        track: String,
        clip: String,
    },
    SessionClip {
        track: String,
        scene: String,
        clip: String,
    },
    Device {
        track: String,
        device: String,
    },
    FrozenTrack {
        track: String,
    },
    ReferenceTrack {
        name: String,
    },
}

impl MediaUsage {
    /// Compact description with authored names preserved and lowercase fixed labels.
    pub fn describe(&self) -> String {
        match self {
            Self::ArrangementClip { track, clip } => format!("{track} · {clip}"),
            Self::SessionClip { track, scene, clip } => format!("{track} · {scene} · {clip}"),
            Self::Device { track, device } => format!("{track} · {device}"),
            Self::FrozenTrack { track } => format!("{track} · frozen"),
            Self::ReferenceTrack { name } => format!("{name} · reference"),
        }
    }
}

/// How a candidate file compares to the saved asset metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CandidateFit {
    /// Source frame count and sample rate equal the saved asset.
    Matches,
    /// Readable, but the open path would refuse it.
    Mismatch(String),
    /// Exists, but its header could not be checked without decoding.
    Unverified(String),
    /// Absent, unreadable, changed during inspection, or not a regular file.
    Unusable(String),
}

impl CandidateFit {
    /// Whether the panel may submit this file for the open path to verify.
    pub fn usable(&self) -> bool {
        matches!(self, Self::Matches | Self::Unverified(_))
    }
}

/// Lists missing media referenced by the project, using the same reachability
/// rules as an explicit save. Recovery journals can retain unused assets after
/// track removal. Only this preflight projection drops them. Opening still keeps
/// their metadata available for explicit offline relinking.
///
/// If a referenced path exists but cannot be inspected or is not a regular
/// file, return an error to avoid offering to replace reachable media.
pub fn missing_media_report(source: &ProjectSource) -> Result<Vec<MissingMedia>, String> {
    let (project, base, _) = read_source(source)?;
    report_for(&project.without_unused_assets(), &base)
}

/// A missing component or a non-directory ancestor both rule out the saved file.
pub(super) fn path_is_absent(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
    )
}

pub(super) fn report_for(project: &Project, base: &Path) -> Result<Vec<MissingMedia>, String> {
    let mut missing = Vec::new();
    for asset in project.assets() {
        let path = if asset.path().is_absolute() {
            asset.path().to_path_buf()
        } else {
            base.join(asset.path())
        };
        match std::fs::metadata(&path) {
            Err(error) if path_is_absent(&error) => missing.push(MissingMedia {
                asset: asset.id(),
                expected_path: path,
                project_relative_path: project_relative_path(asset.path(), Some(base)),
                source_fingerprint: asset.source_fingerprint(),
                source_frames: asset.source_frames(),
                source_sample_rate: asset.source_sample_rate(),
                device_original: asset.original_source().is_some(),
                usages: Vec::new(),
                usage_count: 0,
            }),
            Err(error) => {
                return Err(format!(
                    "{}: {error}",
                    hex_storage::text::verbatim(path.display())
                ));
            }
            Ok(metadata) if !metadata.is_file() => {
                return Err(format!(
                    "media is not a regular file: {}",
                    hex_storage::text::verbatim(path.display())
                ));
            }
            Ok(_) => {}
        }
    }
    Ok(with_usages(project, missing))
}

/// Offline assets of an open project (missing when it opened), with their uses,
/// for relinking in place. Relative paths resolve against `base`, the saved
/// project's folder; without one they stay as saved. Reads no files.
pub fn offline_media_report(project: &Project, base: Option<&Path>) -> Vec<MissingMedia> {
    let offline_count = project.offline_assets().count();
    if offline_count == 0 {
        return Vec::new();
    }
    let row = |asset: &hex_project::Asset| MissingMedia {
        asset: asset.id(),
        expected_path: match base {
            Some(base) if !asset.path().is_absolute() => base.join(asset.path()),
            _ => asset.path().to_path_buf(),
        },
        project_relative_path: project_relative_path(asset.path(), base),
        source_fingerprint: asset.source_fingerprint(),
        source_frames: asset.source_frames(),
        source_sample_rate: asset.source_sample_rate(),
        device_original: asset.original_source().is_some(),
        usages: Vec::new(),
        usage_count: 0,
    };
    let mut missing = Vec::with_capacity(offline_count);
    let assets = project.assets();
    // Offline IDs are a validated subset. When their count reaches the asset
    // iterator's upper bound, every asset is offline and no lookup is needed.
    if assets.size_hint().1 == Some(offline_count) {
        missing.extend(assets.map(row));
    } else {
        missing.extend(
            project
                .offline_assets()
                .filter_map(|id| project.asset(id))
                .map(row),
        );
    }
    with_usages(project, missing)
}

fn project_relative_path(path: &Path, base: Option<&Path>) -> Option<PathBuf> {
    let relative = if !path.is_absolute() {
        path
    } else if let Some(relative) = base.and_then(|base| path.strip_prefix(base).ok()) {
        relative
    } else {
        // Older Save As could leave absolute references to generated media in
        // a moved project. Recover the managed suffix, including nested bounces.
        path.ancestors().skip(1).find_map(|dir| {
            let category = dir.file_name()?;
            if category != "bounces" && category != "recorded" {
                return None;
            }
            let samples = dir
                .parent()
                .filter(|parent| parent.file_name().is_some_and(|name| name == "samples"))?;
            path.strip_prefix(samples.parent()?).ok()
        })?
    };
    (!relative.as_os_str().is_empty()
        && relative
            .components()
            .all(|part| matches!(part, Component::Normal(_))))
    .then(|| relative.to_path_buf())
}

fn with_usages(project: &Project, mut missing: Vec<MissingMedia>) -> Vec<MissingMedia> {
    if missing.is_empty() {
        return missing;
    }
    let mut by_asset: HashMap<_, _> = missing
        .iter_mut()
        .map(|item| (item.asset.value(), item))
        .collect();
    for track in project.tracks() {
        if let Some(frozen) = track.frozen()
            && let Some(item) = by_asset.get_mut(&frozen.asset.value())
        {
            item.record_usage(|| MediaUsage::FrozenTrack {
                track: track.name().to_owned(),
            });
        }
        for clip in track.clips() {
            let usage = || MediaUsage::ArrangementClip {
                track: track.name().to_owned(),
                clip: clip.name().to_owned(),
            };
            let anchor = clip.asset().value();
            if let Some(item) = by_asset.get_mut(&anchor) {
                item.record_usage(usage);
            }
            // A sample may occur in multiple retained roots of one visible clip.
            let mut seen = HashSet::new();
            for root in clip.retained_audio_roots() {
                let asset = root.clip.asset().value();
                if asset != anchor
                    && let Some(item) = by_asset.get_mut(&asset)
                    && seen.insert(asset)
                {
                    item.record_usage(usage);
                }
            }
        }
        for device in track.midi_processors().iter().chain(track.devices()) {
            record_device_usages(&mut by_asset, track.name(), device);
        }
    }
    for track in project.return_tracks() {
        for device in track.devices() {
            record_device_usages(&mut by_asset, track.name(), device);
        }
    }
    for device in project.main_devices() {
        record_device_usages(&mut by_asset, "main", device);
    }
    for source in project.native_sources() {
        let owner = source
            .receiver()
            .and_then(|id| project.track(id))
            .map_or(source.name(), |track| track.name());
        for device in source.devices() {
            record_device_usages(&mut by_asset, owner, device);
        }
    }
    for cell in project.session_cells() {
        if let hex_project::SessionCellContent::Audio(clip) = cell.content() {
            for asset in clip.referenced_assets() {
                let Some(item) = by_asset.get_mut(&asset.value()) else {
                    continue;
                };
                item.record_usage(|| {
                    let track = project.track(cell.track()).map_or("", |track| track.name());
                    let scene = project
                        .scenes()
                        .iter()
                        .find(|scene| scene.id() == cell.scene())
                        .map_or("", |scene| scene.name());
                    MediaUsage::SessionClip {
                        track: track.to_owned(),
                        scene: scene.to_owned(),
                        clip: clip.name().to_owned(),
                    }
                });
            }
        }
    }
    if let Some(reference) = project.reference_track()
        && let Some(item) = by_asset.get_mut(&reference.asset.value())
    {
        item.record_usage(|| MediaUsage::ReferenceTrack {
            name: reference.name.clone(),
        });
    }
    missing
}

fn record_device_usages(
    by_asset: &mut HashMap<u64, &mut MissingMedia>,
    track: &str,
    device: &hex_project::Device,
) {
    let type_id = device.state().type_id();
    let name = type_id
        .as_str()
        .ok()
        .and_then(|id| id.rsplit('.').next())
        .unwrap_or("device");
    let mut seen = HashSet::new();
    for state in device.authored_states() {
        for reference in state.asset_references() {
            let asset = reference.asset.value();
            if let Some(item) = by_asset.get_mut(&asset)
                && seen.insert(asset)
            {
                item.record_usage(|| MediaUsage::Device {
                    track: track.to_owned(),
                    device: name.to_owned(),
                });
            }
        }
    }
}

/// Compares a candidate's audio header with the saved asset metadata.
pub fn check_candidate(missing: &MissingMedia, path: &Path) -> CandidateFit {
    check_candidate_with_cancel(missing, path, &AtomicBool::new(false))
}

pub fn check_candidate_with_cancel(
    missing: &MissingMedia,
    path: &Path,
    cancel: &AtomicBool,
) -> CandidateFit {
    FingerprintChecks::new(cancel).matches(missing, path, read_candidate_header(path), &mut None)
}

/// Verify the candidate again at open/relink admission. The UI's search result
/// is advisory and the file may have changed since that check.
pub(super) fn verify_relink_fingerprint(
    asset: &hex_project::Asset,
    path: &Path,
    cancelled: impl FnMut() -> bool,
) -> Result<(), String> {
    let Some(expected) = asset.source_fingerprint() else {
        return Ok(());
    };
    let actual = hex_media::source_file_fingerprint(path, expected.byte_len(), cancelled).map_err(
        |error| {
            format!(
                "could not verify media {} · {error}",
                hex_storage::text::verbatim(path.display())
            )
        },
    )?;
    if actual != expected {
        return Err(format!(
            "media content differs from saved audio · {}",
            hex_storage::text::verbatim(path.display())
        ));
    }
    Ok(())
}

const MAX_SEARCH_FINGERPRINT_BYTES: u64 = 8 * 1024 * 1024 * 1024;

struct FingerprintChecks<'a> {
    remaining: u64,
    cancel: &'a AtomicBool,
    limited: bool,
}

impl<'a> FingerprintChecks<'a> {
    fn new(cancel: &'a AtomicBool) -> Self {
        Self {
            remaining: MAX_SEARCH_FINGERPRINT_BYTES,
            cancel,
            limited: false,
        }
    }

    fn matches(
        &mut self,
        missing: &MissingMedia,
        path: &Path,
        header: Result<(u32, u64), CandidateFit>,
        observed: &mut Option<Result<AssetFingerprint, CandidateFit>>,
    ) -> CandidateFit {
        let fit = match_candidate_header(missing, header);
        let Some(expected) = missing.source_fingerprint else {
            return fit;
        };
        if fit != CandidateFit::Matches {
            return fit;
        }
        let bytes = match std::fs::metadata(path) {
            Ok(metadata) => metadata.len(),
            Err(error) => return CandidateFit::Unusable(error.to_string()),
        };
        if bytes != expected.byte_len() {
            return CandidateFit::Mismatch("different file size from saved audio".into());
        }
        match observed.get_or_insert_with(|| self.read(path, bytes)) {
            Ok(actual) if *actual == expected => CandidateFit::Matches,
            Ok(_) => CandidateFit::Mismatch("different content from saved audio".into()),
            Err(fit) => fit.clone(),
        }
    }

    fn read(&mut self, path: &Path, bytes: u64) -> Result<AssetFingerprint, CandidateFit> {
        if bytes > self.remaining {
            self.limited = true;
            return Err(CandidateFit::Unverified(
                "fingerprint search limit reached".into(),
            ));
        }
        self.remaining -= bytes;
        hex_media::source_file_fingerprint(path, bytes, || self.cancel.load(Ordering::Relaxed))
            .map_err(candidate_header_error)
    }
}

fn read_candidate_header(path: &Path) -> Result<(u32, u64), CandidateFit> {
    match std::fs::metadata(path) {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => return Err(CandidateFit::Unusable("not a regular file".into())),
        Err(error) => return Err(CandidateFit::Unusable(error.to_string())),
    }
    let (frames, rate) = hex_media::source_duration_with_limits(
        path,
        MAX_CANDIDATE_FILE_BYTES,
        MAX_CANDIDATE_HEADERS,
    )
    .map_err(candidate_header_error)?;
    Ok((rate, frames))
}

fn candidate_header_error(error: hex_media::ImportError) -> CandidateFit {
    let unusable = match &error {
        hex_media::ImportError::SourceChanged => true,
        hex_media::ImportError::Io(cause) => {
            path_is_absent(cause) || cause.kind() == std::io::ErrorKind::PermissionDenied
        }
        _ => false,
    };
    if unusable {
        CandidateFit::Unusable(error.to_string())
    } else {
        CandidateFit::Unverified(error.to_string())
    }
}

fn match_candidate_header(
    missing: &MissingMedia,
    header: Result<(u32, u64), CandidateFit>,
) -> CandidateFit {
    let (rate, frames) = match header {
        Ok(header) => header,
        Err(fit) => return fit,
    };
    if rate != missing.source_sample_rate {
        return CandidateFit::Mismatch(format!(
            "sample rate {rate} hz, expected {} hz",
            missing.source_sample_rate
        ));
    }
    if frames != missing.source_frames {
        return CandidateFit::Mismatch(format!(
            "length {frames} frames, expected {} frames",
            missing.source_frames
        ));
    }
    CandidateFit::Matches
}

/// Relative resolve: after `chosen` was located at `new_path`, maps
/// every other unresolved item under the same moved folder to the new folder.
///
/// The moved roots are the old and new paths minus their longest common
/// trailing components, so a sample picked from a renamed parent folder also
/// maps its siblings in other subfolders. Only matching files are returned.
/// Cancellation stops before checking the next row and retains prior matches.
pub fn resolve_relative(
    missing: &[MissingMedia],
    resolved: &BTreeMap<AssetId, PathBuf>,
    chosen: &MissingMedia,
    new_path: &Path,
    mut cancelled: impl FnMut() -> bool,
) -> Vec<(AssetId, PathBuf)> {
    let old: Vec<_> = chosen.expected_path.components().collect();
    let new: Vec<_> = new_path.components().collect();
    let shared = if chosen.expected_path == new_path {
        // A restored folder maps to itself, rooted at the selected file's parent.
        1
    } else {
        old.iter()
            .rev()
            .zip(new.iter().rev())
            .take_while(|(a, b)| a == b)
            .count()
            .max(1) // A renamed file still maps from its parent.
    };
    let (Some(old_len), Some(new_len)) =
        (old.len().checked_sub(shared), new.len().checked_sub(shared))
    else {
        return Vec::new();
    };
    let old_root: PathBuf = old[..old_len].iter().collect();
    let new_root: PathBuf = new[..new_len].iter().collect();
    if old_root.as_os_str().is_empty() || new_root.as_os_str().is_empty() {
        return Vec::new();
    }
    missing
        .iter()
        .take_while(|_| !cancelled())
        .filter(|item| item.asset != chosen.asset && !resolved.contains_key(&item.asset))
        .filter_map(|item| {
            let relative = item.expected_path.strip_prefix(&old_root).ok()?;
            let candidate = new_root.join(relative);
            (check_candidate(item, &candidate) == CandidateFit::Matches)
                .then_some((item.asset, candidate))
        })
        .collect()
}

/// Ceilings for one folder search.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchLimits {
    /// Directory entries examined across all roots.
    pub max_entries: usize,
    /// Directory depth below each root.
    pub max_depth: usize,
    /// Name-matching candidates kept per missing item.
    pub max_candidates: usize,
}

impl Default for SearchLimits {
    fn default() -> Self {
        Self {
            max_entries: 2_000_000,
            max_depth: 32,
            max_candidates: 8,
        }
    }
}

/// Why a search ended before visiting every reachable entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchStop {
    Cancelled,
    EntryLimit,
}

/// Name-matched candidates per item, in discovery order, with their fit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchOutcome {
    pub candidates: BTreeMap<AssetId, Vec<(PathBuf, CandidateFit)>>,
    /// Another name-matched candidate was omitted at the per-asset limit.
    pub truncated_candidates: BTreeSet<AssetId>,
    /// A legacy row shares a dimension-only candidate with another saved path.
    pub shared_candidates: BTreeSet<AssetId>,
    pub fingerprint_limited: bool,
    pub scanned: usize,
    /// Directories or entries that could not be read and were skipped.
    pub unreadable: usize,
    /// Directories below `max_depth` that were not entered.
    pub depth_skipped: usize,
    pub stopped: Option<SearchStop>,
}

impl SearchOutcome {
    /// The single matching candidate after the search reached its end within the limits.
    pub fn unique_match(&self, asset: AssetId) -> Option<&Path> {
        if self.stopped.is_some()
            || self.fingerprint_limited
            || self.depth_skipped > 0
            || self.truncated_candidates.contains(&asset)
            || self.shared_candidates.contains(&asset)
        {
            return None;
        }
        let mut matches = self
            .candidates
            .get(&asset)?
            .iter()
            .filter(|(_, fit)| *fit == CandidateFit::Matches);
        let (path, _) = matches.next()?;
        matches.next().is_none().then_some(path.as_path())
    }
    fn block_shared_candidates(&mut self, missing: &[MissingMedia]) {
        let mut by_path = BTreeMap::<&Path, Vec<&MissingMedia>>::new();
        for row in missing {
            for (path, _) in self
                .candidates
                .get(&row.asset)
                .into_iter()
                .flatten()
                .filter(|(_, fit)| *fit == CandidateFit::Matches)
            {
                by_path.entry(path).or_default().push(row);
            }
        }
        for rows in by_path.values() {
            if let Some(first) = rows.first()
                && rows
                    .iter()
                    .any(|row| row.expected_path != first.expected_path)
            {
                self.shared_candidates.extend(
                    rows.iter()
                        .filter(|row| row.source_fingerprint.is_none())
                        .map(|row| row.asset),
                );
            }
        }
    }
}

/// Check the exact saved paths beneath a user-selected project folder before
/// any name-based search. Paths that leave the selected tree are refused.
pub fn locate_project_folder(
    missing: &[MissingMedia],
    root: &Path,
    cancel: &AtomicBool,
    progress: &AtomicUsize,
) -> SearchOutcome {
    let mut outcome = SearchOutcome::default();
    let mut fingerprints = FingerprintChecks::new(cancel);
    let Ok(canonical_root) = root.canonicalize() else {
        outcome.unreadable = 1;
        return outcome;
    };
    for item in missing {
        if cancel.load(Ordering::Relaxed) {
            outcome.stopped = Some(SearchStop::Cancelled);
            break;
        }
        let Some(relative) = &item.project_relative_path else {
            continue;
        };
        if relative.as_os_str().is_empty()
            || !relative
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
        {
            continue;
        }
        outcome.scanned += 1;
        progress.store(outcome.scanned, Ordering::Relaxed);
        let path = root.join(relative);
        match path.canonicalize() {
            Ok(canonical) if canonical.starts_with(&canonical_root) => {
                let fit =
                    fingerprints.matches(item, &path, read_candidate_header(&path), &mut None);
                if matches!(fit, CandidateFit::Unverified(_)) && item.source_fingerprint.is_some() {
                    outcome.truncated_candidates.insert(item.asset);
                }
                outcome.candidates.insert(item.asset, vec![(path, fit)]);
            }
            Err(error) if path_is_absent(&error) => {}
            _ => outcome.unreadable += 1,
        }
    }
    outcome.fingerprint_limited |= fingerprints.limited;
    outcome.block_shared_candidates(missing);
    outcome
}

/// Searches directories in increasing depth from all roots for files named
/// like the missing items. Aliases share a visit at their shallowest depth.
/// `progress` receives the running entry count; `cancel` is polled per entry.
pub fn search_folders(
    missing: &[MissingMedia],
    roots: &[PathBuf],
    limits: SearchLimits,
    cancel: &AtomicBool,
    progress: &AtomicUsize,
) -> SearchOutcome {
    let mut outcome = SearchOutcome::default();
    if cancel.load(Ordering::Relaxed) {
        outcome.stopped = Some(SearchStop::Cancelled);
        return outcome;
    }
    let mut wanted: HashMap<std::ffi::OsString, Vec<&MissingMedia>> = HashMap::new();
    let mut wanted_lengths = HashSet::new();
    let mut wanted_dimensions = HashSet::new();
    let mut wanted_exact = HashMap::<AssetFingerprint, Vec<&MissingMedia>>::new();
    let mut fingerprints = FingerprintChecks::new(cancel);
    for item in missing {
        if let Some(name) = item.expected_path.file_name() {
            wanted
                .entry(name.to_ascii_lowercase())
                .or_default()
                .push(item);
        }
        if let Some(fingerprint) = item.source_fingerprint {
            wanted_lengths.insert(fingerprint.byte_len());
            wanted_dimensions.insert((
                fingerprint.byte_len(),
                item.source_sample_rate,
                item.source_frames,
            ));
            wanted_exact.entry(fingerprint).or_default().push(item);
        }
    }
    if wanted.is_empty() && wanted_lengths.is_empty() {
        return outcome;
    }
    enum DirectoryVisit {
        WithinDepth,
        BeyondLimit,
    }
    let mut directories = HashMap::new();
    // Visit each directory at its shallowest reachable depth across all roots.
    let mut pending: VecDeque<_> = roots.iter().cloned().map(|root| (root, 0_usize)).collect();
    while let Some((directory, depth)) = pending.pop_front() {
        if cancel.load(Ordering::Relaxed) {
            outcome.stopped = Some(SearchStop::Cancelled);
            return outcome;
        }
        // Canonical identity breaks symlink cycles and repeated roots.
        let Ok(canonical) = std::fs::canonicalize(&directory) else {
            outcome.unreadable += 1;
            continue;
        };
        match directories.insert(canonical.clone(), DirectoryVisit::WithinDepth) {
            Some(DirectoryVisit::WithinDepth) => continue,
            Some(DirectoryVisit::BeyondLimit) => outcome.depth_skipped -= 1,
            None => {}
        }
        let Ok(entries) = std::fs::read_dir(&directory) else {
            outcome.unreadable += 1;
            continue;
        };
        let mut subdirectories = Vec::new();
        for entry in entries {
            if cancel.load(Ordering::Relaxed) {
                outcome.stopped = Some(SearchStop::Cancelled);
                return outcome;
            }
            if outcome.scanned >= limits.max_entries {
                outcome.stopped = Some(SearchStop::EntryLimit);
                return outcome;
            }
            outcome.scanned += 1;
            progress.store(outcome.scanned, Ordering::Relaxed);
            let Ok(entry) = entry else {
                outcome.unreadable += 1;
                continue;
            };
            // Most directory entries already carry their type. Follow symlinks
            // explicitly so linked folders and broken links retain their semantics.
            let kind = entry.file_type().and_then(|kind| {
                if kind.is_symlink() {
                    std::fs::metadata(entry.path()).map(|metadata| (metadata.file_type(), true))
                } else {
                    Ok((kind, false))
                }
            });
            let Ok((kind, is_link)) = kind else {
                outcome.unreadable += 1;
                continue;
            };
            if kind.is_dir() {
                if depth < limits.max_depth {
                    subdirectories.push((entry.path(), depth + 1));
                } else {
                    // A normal child's name is relative to the already canonical
                    // parent. Only a symbolic link needs another filesystem lookup.
                    let identity = if is_link {
                        let Ok(target) = std::fs::canonicalize(entry.path()) else {
                            outcome.depth_skipped += 1;
                            continue;
                        };
                        target
                    } else {
                        canonical.join(entry.file_name())
                    };
                    if let std::collections::hash_map::Entry::Vacant(entry) =
                        directories.entry(identity)
                    {
                        entry.insert(DirectoryVisit::BeyondLimit);
                        outcome.depth_skipped += 1;
                    }
                }
                continue;
            }
            if !kind.is_file() {
                continue;
            }
            let name = entry.file_name().to_ascii_lowercase();
            let by_name = wanted
                .get(&name)
                .into_iter()
                .flatten()
                .map(|item| (*item, true));
            let path = entry.path();
            let mut observed = None;
            let mut observed_fingerprint = (!wanted_lengths.is_empty())
                .then(|| std::fs::metadata(&path).ok().map(|metadata| metadata.len()))
                .flatten()
                .filter(|bytes| wanted_lengths.contains(bytes))
                .and_then(|bytes| {
                    let &(rate, frames) = observed
                        .get_or_insert_with(|| read_candidate_header(&path))
                        .as_ref()
                        .ok()?;
                    wanted_dimensions
                        .contains(&(bytes, rate, frames))
                        .then(|| fingerprints.read(&path, bytes))
                });
            let exact = observed_fingerprint
                .as_ref()
                .and_then(|result| result.as_ref().ok())
                .copied();
            let renamed = exact
                .as_ref()
                .and_then(|actual| wanted_exact.get(actual))
                .into_iter()
                .flatten()
                .filter(|item| {
                    !item
                        .expected_path
                        .file_name()
                        .is_some_and(|saved| saved.eq_ignore_ascii_case(&name))
                })
                .map(|item| (*item, false));
            for (item, same_name) in by_name.chain(renamed) {
                if cancel.load(Ordering::Relaxed) {
                    outcome.stopped = Some(SearchStop::Cancelled);
                    return outcome;
                }
                let header = observed.get_or_insert_with(|| read_candidate_header(&path));
                let fit =
                    fingerprints.matches(item, &path, header.clone(), &mut observed_fingerprint);
                if matches!(fit, CandidateFit::Unverified(_)) && item.source_fingerprint.is_some() {
                    outcome.truncated_candidates.insert(item.asset);
                }
                if !same_name && fit != CandidateFit::Matches {
                    continue;
                }
                let list = outcome.candidates.entry(item.asset).or_default();
                if list.len() < limits.max_candidates {
                    list.push((path.clone(), fit));
                } else {
                    // In a folder with many lookalike names, retain an exact hit
                    // in preference to a mismatch already occupying a row.
                    if fit == CandidateFit::Matches
                        && item.source_fingerprint.is_some()
                        && let Some(slot) = list
                            .iter_mut()
                            .find(|(_, fit)| *fit != CandidateFit::Matches)
                    {
                        *slot = (path.clone(), fit);
                    }
                    outcome.truncated_candidates.insert(item.asset);
                }
            }
        }
        // Visit subdirectories in name order for deterministic results.
        subdirectories.sort();
        pending.extend(subdirectories);
    }
    outcome.fingerprint_limited |= fingerprints.limited;
    outcome.block_shared_candidates(missing);
    outcome
}

/// Checks candidates proposed by another source, such as the browser's sample
/// catalog, with the same name and frame/rate rules as [`search_folders`]. The
/// outcome feeds the panel exactly like a folder search, so there is no second
/// matcher. Unknown assets, and paths whose file name differs from the missing
/// file, are ignored; at most `max_candidates` distinct paths are checked per item.
/// Reuses a bounded set of header observations within this lookup. Each asset
/// is compared independently; `scanned` counts its checked proposals.
pub fn check_candidate_lists(
    missing: &[MissingMedia],
    lists: &BTreeMap<AssetId, Vec<PathBuf>>,
    max_candidates: usize,
    cancel: &AtomicBool,
) -> SearchOutcome {
    let mut outcome = SearchOutcome::default();
    let mut fingerprints = FingerprintChecks::new(cancel);
    let mut headers = HashMap::new();
    for item in missing {
        if cancel.load(Ordering::Relaxed) {
            outcome.stopped = Some(SearchStop::Cancelled);
            return outcome;
        }
        let Some(paths) = lists.get(&item.asset) else {
            continue;
        };
        let Some(wanted) = item.expected_path.file_name() else {
            continue;
        };
        let mut checked = Vec::new();
        let mut seen = HashSet::new();
        for path in paths {
            if cancel.load(Ordering::Relaxed) {
                outcome.stopped = Some(SearchStop::Cancelled);
                return outcome;
            }
            if !path
                .file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case(wanted))
                || !seen.insert(path.as_path())
            {
                continue;
            }
            if checked.len() == max_candidates {
                outcome.truncated_candidates.insert(item.asset);
                break;
            }
            outcome.scanned += 1;
            let key = path.as_os_str();
            // Keep at most one row's worth of headers across assets. Native
            // spellings matter to the filesystem, including trailing separators.
            if headers.len() == max_candidates && !headers.contains_key(key) {
                headers.clear();
            }
            let header = headers
                .entry(key)
                .or_insert_with(|| read_candidate_header(path));
            let fit = fingerprints.matches(item, path, header.clone(), &mut None);
            if matches!(fit, CandidateFit::Unverified(_)) && item.source_fingerprint.is_some() {
                outcome.truncated_candidates.insert(item.asset);
            }
            if matches!(fit, CandidateFit::Unusable(_)) {
                outcome.unreadable += 1;
            }
            checked.push((path.clone(), fit));
        }
        if !checked.is_empty() {
            outcome.candidates.insert(item.asset, checked);
        }
    }
    outcome.fingerprint_limited |= fingerprints.limited;
    outcome.block_shared_candidates(missing);
    outcome
}

#[cfg(test)]
mod tests;
