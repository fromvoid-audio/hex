//! Desktop saves collect project-owned generated audio into the destination
//! folder. The saved image can use relative asset paths while the live session
//! keeps its original media owners, identities, and history.

use super::{DocumentHandle, RequestCancellation, SaveCurrentCommit, recovery, save_document_as};
use hex_project::{AssetFingerprint, Project};
use hex_storage::project_folder::{self, Destination, SAMPLES};
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, OnceLock, mpsc};
use std::time::{Duration, Instant};

mod version;
pub(super) use version::{reuse_build, save_version};

pub(super) fn save_as(
    path: PathBuf,
    extension_added: bool,
    include_bpm: bool,
    project: Arc<Project>,
    source_document: Option<&DocumentHandle>,
    recovery_path: Option<&Path>,
    cancellation: &RequestCancellation,
) -> Result<(DocumentHandle, SaveCurrentCommit), String> {
    let exists = match std::fs::symlink_metadata(&path) {
        Ok(_) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(display(hex_storage::StorageError::Io(error))),
    };
    if extension_added && exists {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        return Err(format!(
            "{} already exists · choose it by name to replace it",
            hex_storage::text::verbatim(name)
        ));
    }
    let bpm = (include_bpm && !exists).then(|| version::project_bpm(&project));
    cancellation.start_writing()?;
    let destination = if let Some(tempo) = bpm {
        let (folder, document) = version::named_destination(&path, tempo)?;
        Destination::prepare_version(folder, &document).map_err(display)?
    } else {
        Destination::prepare(path, exists).map_err(display)?
    };
    let (mut handle, commit) = publish_destination(
        destination,
        exists,
        project,
        source_document,
        recovery_path,
        cancellation,
        false,
    )?;
    version::remember_bpm(&mut handle, bpm);
    version::start_build(&mut handle);
    Ok((handle, commit))
}

/// Publish a desktop project copy without permission to replace any file.
pub(super) fn save_copy(
    path: PathBuf,
    project: Arc<Project>,
    source_document: Option<&DocumentHandle>,
    recovery_path: Option<&Path>,
    cancellation: &RequestCancellation,
) -> Result<PathBuf, String> {
    if path
        .try_exists()
        .map_err(|error| display(hex_storage::StorageError::Io(error)))?
    {
        return Err("copy destination exists · choose a new filename".into());
    }
    let (handle, commit) = publish_as(
        path,
        false,
        project,
        source_document,
        recovery_path,
        cancellation,
    )?;
    match commit.error {
        Some(error) => Err(error),
        None => Ok(handle.path),
    }
}

pub(super) fn publish_as(
    path: PathBuf,
    replace_existing: bool,
    project: Arc<Project>,
    source_document: Option<&DocumentHandle>,
    recovery_path: Option<&Path>,
    cancellation: &RequestCancellation,
) -> Result<(DocumentHandle, SaveCurrentCommit), String> {
    cancellation.start_writing()?;
    let destination = Destination::prepare(path, replace_existing).map_err(display)?;
    publish_destination(
        destination,
        replace_existing,
        project,
        source_document,
        recovery_path,
        cancellation,
        false,
    )
}

fn publish_destination(
    destination: Destination,
    replace_existing: bool,
    project: Arc<Project>,
    source_document: Option<&DocumentHandle>,
    recovery_path: Option<&Path>,
    cancellation: &RequestCancellation,
    collect: bool,
) -> Result<(DocumentHandle, SaveCurrentCommit), String> {
    let mut collected = source_document
        .map(|doc| doc.collected.clone())
        .unwrap_or_default();
    let prepare = |root: Option<&Path>| {
        let original = collect.then(|| Arc::clone(&project));
        let image = Image::new(
            project,
            root,
            source_document,
            recovery_path,
            Some(cancellation),
        )?;
        if let Some(original) = original {
            return image.include_external(&original, &mut collected, cancellation);
        }
        // Save As can target a loose file outside a managed project folder.
        // Resolve aliases against the previous folder until a copy is published.
        if let Some(document) = source_document {
            for (id, (original, path)) in &mut collected {
                if let Some(local) = document.collected_path(*id, original) {
                    *path = image
                        .project
                        .asset(*id)
                        .filter(|asset| {
                            asset.path().is_relative() && asset.path().starts_with(SAMPLES)
                        })
                        .map_or(local, |asset| asset.path().to_path_buf());
                }
            }
        }
        Ok(image)
    };
    match destination {
        Destination::File(path) => {
            let image = prepare(project_folder::root_for_document(&path).map_err(display)?)?;
            cancellation.start_writing()?;
            image.collect(cancellation)?;
            let (mut handle, commit) = if replace_existing {
                save_document_as(path, &image.project)?
            } else {
                let outcome =
                    hex_storage::save_new_with_outcome(path, &image.project).map_err(display)?;
                super::bind_new_save(outcome, &image.project)
            };
            handle.collected = collected;
            handle.relocated_media = image.relocated_media;
            Ok((handle, commit))
        }
        Destination::Folder(folder) => {
            let image = (|| {
                let image = prepare(Some(folder.root()))?;
                image.collect_into_folder(&folder, cancellation)?;
                Ok::<_, String>(image)
            })()
            .map_err(|error| {
                format!(
                    "{error} · staging path {} was not removed by hex · inspect it before using or removing it",
                    hex_storage::text::verbatim(folder.root().display())
                )
            })?;
            let outcome = folder
                .publish(&image.project, || cancellation.is_cancelled())
                .map_err(display)?;
            let (mut handle, commit) = super::bind_new_save(outcome, &image.project);
            handle.collected = collected;
            handle.relocated_media = image.relocated_media;
            Ok((handle, commit))
        }
    }
}

/// Live media paths keep their original owners and history. This save-only
/// map follows the sources that moved with a recognized project folder.
pub(crate) type RelocatedMedia = BTreeMap<PathBuf, PathBuf>;

/// Bind copies to the exact source and asset, so edits, Undo, and recovery
/// keep using the collected file without replacing resident audio or history.
pub(crate) type CollectedSamples = BTreeMap<hex_project::AssetId, (PathBuf, PathBuf)>;

impl DocumentHandle {
    pub(in crate::service) fn collected_path(
        &self,
        id: hex_project::AssetId,
        source: &Path,
    ) -> Option<PathBuf> {
        let (original, relative) = self.collected.get(&id)?;
        let root = self.path.parent()?;
        (original == source).then(|| root.join(relative))
    }
}

pub(super) struct Image {
    pub(super) project: Arc<Project>,
    root: Option<PathBuf>,
    samples: Vec<(PathBuf, PathBuf)>,
    pub(super) relocated_media: RelocatedMedia,
}

const MEDIA_TIMEOUT: &str = "media check timed out · reconnect the media drive and retry saving";

impl Image {
    /// External path resolution can block in the OS even when hashing is disabled.
    /// The helper only builds an image. The session keeps exclusive custody of
    /// collection, publication and journal changes, including after a timeout.
    fn prepare_media(
        timeout: Duration,
        prepare: impl FnOnce(Instant) -> Result<Self, String> + Send + 'static,
    ) -> Result<Self, String> {
        use std::sync::atomic::{AtomicUsize, Ordering};
        // A stuck volume must not allow retries to spawn unlimited readers.
        // Leave capacity for an independent save while a previous call unwinds.
        static READERS: AtomicUsize = AtomicUsize::new(0);
        struct Permit;
        impl Drop for Permit {
            fn drop(&mut self) {
                READERS.fetch_sub(1, Ordering::Relaxed);
            }
        }
        let deadline = Instant::now() + timeout;
        while READERS
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                (n < 4).then_some(n + 1)
            })
            .is_err()
        {
            // Healthy checks finish quickly. Only give up on stuck ones.
            if Instant::now() >= deadline {
                return Err(
                    "media checks still busy · reconnect the media drive and retry saving"
                        .to_owned(),
                );
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let permit = Permit;
        let (reply, result) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("hex-save-media".into())
            .spawn(move || {
                let _permit = permit;
                let _ = reply.try_send(prepare(deadline));
            })
            .map_err(display)?;
        match result.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(image) => image,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(MEDIA_TIMEOUT.into()),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err("media check stopped · retry saving".into())
            }
        }
    }

    pub(super) fn for_document(
        project: Arc<Project>,
        path: &Path,
        source_document: Option<&DocumentHandle>,
        recovery_path: Option<&Path>,
        fingerprint_cancel: Option<&RequestCancellation>,
    ) -> Result<Self, String> {
        let root = project_folder::root_for_document(path).map_err(display)?;
        Self::new(
            project,
            root,
            source_document,
            recovery_path,
            fingerprint_cancel,
        )
    }

    pub(super) fn new(
        project: Arc<Project>,
        root: Option<&Path>,
        source_document: Option<&DocumentHandle>,
        recovery_path: Option<&Path>,
        fingerprint_cancel: Option<&RequestCancellation>,
    ) -> Result<Self, String> {
        let mut project = project;
        if let Some(document) = source_document.filter(|doc| !doc.collected.is_empty()) {
            let paths = project
                .assets()
                .filter_map(|asset| {
                    Some((
                        asset.id(),
                        document.collected_path(asset.id(), asset.path())?,
                    ))
                })
                .collect::<Vec<_>>();
            if !paths.is_empty() {
                project = Arc::new(
                    Arc::unwrap_or_clone(project)
                        .with_asset_paths(paths)
                        .map_err(display)?,
                );
            }
        }
        let mut relocated_media = source_document
            .map(|document| document.relocated_media.clone())
            .unwrap_or_default();
        if let (Some(document), Some(new_root)) = (source_document, root)
            && let (Some(old_root), Some(identity)) =
                (document.path.parent(), document.root_identity.as_ref())
            && old_root != new_root
            && identity.matches(new_root).map_err(display)?
        {
            for target in relocated_media
                .values_mut()
                .filter(|target| *target == old_root)
            {
                *target = new_root.to_path_buf();
            }
            relocated_media.remove(new_root);
            relocated_media.insert(old_root.to_path_buf(), new_root.to_path_buf());
        }
        let root = root.map(Path::to_path_buf);
        if project.assets().next().is_none() {
            return Ok(Self {
                project,
                root,
                samples: Vec::new(),
                relocated_media,
            });
        }
        let recovery_path = recovery_path.map(Path::to_path_buf);
        let fingerprint_cancel = fingerprint_cancel.cloned();
        Self::prepare_media(Duration::from_secs(2), move |deadline| {
            Self::resolve_media(
                project,
                root,
                relocated_media,
                recovery_path.as_deref(),
                fingerprint_cancel.as_ref(),
                deadline,
            )
        })
    }

    fn resolve_media(
        project: Arc<Project>,
        root: Option<PathBuf>,
        relocated_media: RelocatedMedia,
        recovery_path: Option<&Path>,
        fingerprint_cancel: Option<&RequestCancellation>,
        deadline: Instant,
    ) -> Result<Self, String> {
        let mut samples = Vec::new();
        let mut generated = GeneratedRoots::new(recovery_path);
        let mut paths = Vec::new();
        let mut fingerprints = Vec::new();
        let mut fingerprint_budget = fingerprint_cancel.map(FingerprintBudget::new);
        for asset in project.assets() {
            if Instant::now() >= deadline {
                return Err(MEDIA_TIMEOUT.into());
            }
            let original = asset.path();
            let moved_source = relocated_media
                .iter()
                .filter_map(|(old, new)| Some((old, new, relative_inside(original, old)?)))
                .max_by_key(|(old, _, _)| old.as_os_str().len())
                .map(|(_, new, relative)| new.join(relative));
            let source = moved_source.as_deref().unwrap_or(original);
            if source != original
                && original.try_exists().map_err(display)?
                && !hex_storage::same_existing_file(original, source)
            {
                return Err(format!(
                    "project media exists at both its old and moved locations · reopen before saving {}",
                    hex_storage::text::verbatim(original.display())
                ));
            }
            if source != original
                && !project.asset_offline(asset.id())
                && !source.try_exists().map_err(display)?
            {
                return Err(format!(
                    "moved project media is missing · locate {} before saving",
                    hex_storage::text::verbatim(source.display())
                ));
            }
            if !project.asset_offline(asset.id())
                && let Some(budget) = &mut fingerprint_budget
                && let Some(fingerprint) = budget.for_file(source)
                && asset.source_fingerprint() != Some(fingerprint)
            {
                fingerprints.push((asset.id(), fingerprint));
            }
            if let Some(root) = root.as_deref() {
                if let Some(relative) = generated.relative(source)? {
                    let path = Path::new(SAMPLES).join(&relative);
                    // Keep the relative reference when media was explicitly opened offline.
                    if !project.asset_offline(asset.id()) || source != root.join(&path) {
                        samples.push((source.to_path_buf(), relative));
                    }
                    paths.push((asset.id(), path));
                    continue;
                }
                if let Some(relative) = relative_inside(source, root) {
                    paths.push((asset.id(), relative.to_path_buf()));
                    continue;
                }
            }
            if source != original {
                paths.push((asset.id(), source.to_path_buf()));
            }
        }
        let project = if paths.is_empty() {
            project
        } else {
            Arc::new(
                Arc::unwrap_or_clone(project)
                    .with_asset_paths(paths)
                    .map_err(display)?,
            )
        };
        let project = if fingerprints.is_empty() {
            project
        } else {
            Arc::new(
                Arc::unwrap_or_clone(project)
                    .with_asset_fingerprints(fingerprints)
                    .map_err(display)?,
            )
        };
        Ok(Self {
            project,
            root,
            samples,
            relocated_media,
        })
    }

    /// Complete the existing generated-media plan. Use one immutable target
    /// per source, preserving the filename even for same-named library files.
    fn include_external(
        mut self,
        original: &Project,
        collected: &mut CollectedSamples,
        cancellation: &RequestCancellation,
    ) -> Result<Self, String> {
        let root = self
            .root
            .as_deref()
            .ok_or("choose a project folder before collecting samples")?;
        let canonical_root = root.canonicalize().map_err(display)?;
        let queued = self
            .samples
            .iter()
            .map(|(_, path)| Path::new(SAMPLES).join(path))
            .collect::<std::collections::BTreeSet<_>>();
        let mut copies = BTreeMap::new();
        let mut paths = Vec::new();
        for asset in self.project.assets() {
            if cancellation.is_cancelled() {
                return Err("project save cancelled".into());
            }
            let source = asset.path();
            let missing = || {
                format!(
                    "locate missing sample {} before collecting",
                    hex_storage::text::verbatim(source.display())
                )
            };
            if self.project.asset_offline(asset.id()) {
                return Err(missing());
            }
            let path = if queued.contains(source) {
                source.to_path_buf()
            } else {
                let file = root.join(source).canonicalize().map_err(|_| missing())?;
                if !file.is_file() {
                    return Err(missing());
                }
                if let Some(local) = relative_inside(&file, &canonical_root) {
                    local.to_path_buf()
                } else {
                    let name = file.file_name().ok_or("sample needs a filename")?;
                    let relative = copies.entry(file.clone()).or_insert_with(|| {
                        let relative = Path::new("imported")
                            .join(asset.id().value().to_string())
                            .join(name);
                        self.samples.push((file.clone(), relative.clone()));
                        relative
                    });
                    Path::new(SAMPLES).join(relative)
                }
            };
            let live = original
                .asset(asset.id())
                .ok_or("missing source for sample collection")?
                .path();
            collected.insert(asset.id(), (live.to_path_buf(), path.clone()));
            if path != source {
                paths.push((asset.id(), path));
            }
        }
        if !paths.is_empty() {
            self.project = Arc::new(
                Arc::unwrap_or_clone(self.project)
                    .with_asset_paths(paths)
                    .map_err(display)?,
            );
        }
        Ok(self)
    }

    pub(super) fn collect(&self, cancellation: &RequestCancellation) -> Result<(), String> {
        if let Some(root) = &self.root {
            for (source, relative) in &self.samples {
                project_folder::collect_sample(root, relative, source, || {
                    cancellation.is_cancelled()
                })
                .map_err(|error| {
                    format!(
                        "could not collect sample {} · {}",
                        hex_storage::text::verbatim(source.display()),
                        display(error)
                    )
                })?;
            }
        }
        if cancellation.is_cancelled() {
            return Err("project save cancelled".into());
        }
        Ok(())
    }

    pub(super) fn collect_into_folder(
        &self,
        folder: &project_folder::NewFolder,
        cancellation: &RequestCancellation,
    ) -> Result<(), String> {
        for (source, relative) in &self.samples {
            folder
                .collect_sample(relative, source, || cancellation.is_cancelled())
                .map_err(|error| {
                    format!(
                        "could not collect sample {} · {}",
                        hex_storage::text::verbatim(source.display()),
                        display(error)
                    )
                })?;
        }
        if cancellation.is_cancelled() {
            return Err("project save cancelled".into());
        }
        Ok(())
    }
}

/// Optional recovery metadata must never keep the session worker waiting on
/// an external file read. One process-wide reader, at most one queued path,
/// and one private reply per request. A stalled reader cannot publish a save
/// or accumulate threads, and late results cannot reach a subsequent save.
struct FingerprintRead {
    path: PathBuf,
    limit: u64,
    cancellation: RequestCancellation,
    reply: mpsc::SyncSender<(u64, Option<AssetFingerprint>)>,
}

// Private to the existing reader. No paths, project owners or PCM are retained.
type SaveFingerprints = std::collections::HashMap<hex_media::SourceFileIdentity, AssetFingerprint>;

impl FingerprintRead {
    fn run(self, cache: &mut SaveFingerprints) {
        if self.cancellation.is_cancelled() {
            return;
        }
        // Only Unix observations include device, inode and change time.
        // Relinking still verifies the actual bytes independently.
        let metadata = std::fs::metadata(&self.path).ok();
        if let Some(identity) = metadata
            .as_ref()
            .and_then(hex_media::SourceFileIdentity::save_cache_key)
            && let Some(&digest) = cache.get(&identity)
        {
            let _ = self.reply.try_send((0, Some(digest)));
            return;
        }
        let bytes = metadata
            .filter(|metadata| metadata.is_file() && metadata.len() <= self.limit)
            .map_or(0, |metadata| metadata.len());
        let fingerprint = if bytes == 0 {
            None
        } else {
            hex_media::source_file_fingerprint_with_identity(&self.path, bytes, || {
                self.cancellation.is_cancelled()
            })
            .ok()
        };
        let digest = fingerprint.map(|(digest, _)| digest);
        if self.reply.try_send((bytes, digest)).is_ok()
            && cfg!(unix)
            && let Some((digest, Some(identity))) = fingerprint
        {
            if cache.len() >= 2048 {
                cache.clear();
            }
            cache.insert(identity, digest);
        }
    }
}

fn fingerprint_worker() -> Option<mpsc::SyncSender<FingerprintRead>> {
    static WORKER: OnceLock<Option<mpsc::SyncSender<FingerprintRead>>> = OnceLock::new();
    WORKER
        .get_or_init(|| {
            let (sender, jobs) = mpsc::sync_channel::<FingerprintRead>(1);
            std::thread::Builder::new()
                .name("hex-save-fingerprint".into())
                .spawn(move || {
                    let mut cache = SaveFingerprints::new();
                    for job in jobs {
                        job.run(&mut cache);
                    }
                })
                .ok()?;
            Some(sender)
        })
        .clone()
}

/// Limit optional hashing across all assets to four GiB and half a second.
/// Only the reader receives a deadline. Required copies and publication
/// keep the original cancellation token.
struct FingerprintBudget {
    remaining: u64,
    observed: BTreeMap<PathBuf, Option<AssetFingerprint>>,
    cancellation: RequestCancellation,
    deadline: Instant,
    worker: Option<mpsc::SyncSender<FingerprintRead>>,
}

impl FingerprintBudget {
    fn new(cancellation: &RequestCancellation) -> Self {
        Self {
            remaining: AssetFingerprint::MAX_BYTE_LEN,
            observed: BTreeMap::new(),
            cancellation: cancellation.clone(),
            deadline: Instant::now() + Duration::from_millis(500),
            worker: fingerprint_worker(),
        }
    }

    /// Another save can hold the shared reader and its one queued slot. Wait
    /// for the slot within this save's own deadline, so a busy reader does not
    /// drop a fingerprint that would still fit.
    fn queue(&self, mut job: FingerprintRead) -> Option<()> {
        let worker = self.worker.as_ref()?;
        loop {
            job = match worker.try_send(job) {
                Ok(()) => return Some(()),
                Err(mpsc::TrySendError::Full(job)) => job,
                Err(mpsc::TrySendError::Disconnected(_)) => return None,
            };
            if self.cancellation.is_cancelled() || Instant::now() >= self.deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn for_file(&mut self, path: &Path) -> Option<AssetFingerprint> {
        if let Some(result) = self.observed.get(path) {
            return *result;
        }
        if self.cancellation.is_cancelled()
            || self.remaining == 0
            || Instant::now() >= self.deadline
        {
            return None;
        }
        let (reply, result) = mpsc::sync_channel(1);
        self.queue(FingerprintRead {
            path: path.to_path_buf(),
            limit: self.remaining,
            cancellation: self
                .cancellation
                .clone()
                .with_preparation_deadline(self.deadline),
            reply,
        })?;
        let (charged, fingerprint) = result
            .recv_timeout(self.deadline.saturating_duration_since(Instant::now()))
            .ok()?;
        self.remaining -= charged;
        self.observed.insert(path.to_path_buf(), fingerprint);
        fingerprint
    }
}

fn relative_inside<'a>(path: &'a Path, root: &Path) -> Option<&'a Path> {
    let relative = path.strip_prefix(root).ok()?;
    (!relative.as_os_str().is_empty()
        && relative
            .components()
            .all(|part| matches!(part, Component::Normal(_))))
    .then_some(relative)
}

struct GeneratedRoots {
    markers: std::collections::BTreeMap<PathBuf, bool>,
    bounce: Option<PathBuf>,
    default_bounce: Option<PathBuf>,
    clips: Option<PathBuf>,
    default_clips: Option<PathBuf>,
    takes: Option<PathBuf>,
}

impl GeneratedRoots {
    fn new(recovery_path: Option<&Path>) -> Self {
        let default = recovery::untitled_recovery_path().ok();
        let app = default.as_deref().and_then(app_root);
        let resolved = |root: PathBuf| root.canonicalize().unwrap_or(root);
        Self {
            markers: Default::default(),
            bounce: recovery_path
                .and_then(app_root)
                .map(|root| resolved(root.join("media/bounces"))),
            default_bounce: app.map(|root| resolved(root.join("media/bounces"))),
            clips: recovery_path
                .and_then(app_root)
                .map(|root| resolved(root.join("media/clips/samples"))),
            default_clips: app.map(|root| resolved(root.join("media/clips/samples"))),
            takes: app.map(|root| resolved(root.join("sample-takes"))),
        }
    }

    fn is_project(&mut self, root: &Path) -> Result<bool, String> {
        if let Some(&known) = self.markers.get(root) {
            return Ok(known);
        }
        let known = project_folder::is_root(root).map_err(display)?;
        self.markers.insert(root.to_path_buf(), known);
        Ok(known)
    }

    fn relative(&mut self, source: &Path) -> Result<Option<PathBuf>, String> {
        for directory in source.ancestors().skip(1) {
            if directory.file_name().is_some_and(|name| name == SAMPLES)
                && let Some(root) = directory.parent()
                && self.is_project(root)?
                && let Ok(path) = source.strip_prefix(directory)
            {
                return Ok(Some(path.to_path_buf()));
            }
        }
        let canonical_source = source.canonicalize().ok();
        for (root, category) in [
            (self.bounce.as_deref(), "bounces"),
            (self.default_bounce.as_deref(), "bounces"),
            (self.takes.as_deref(), "recorded"),
            (self.clips.as_deref(), "clips"),
            (self.default_clips.as_deref(), "clips"),
        ] {
            if let Some(root) = root {
                for candidate in std::iter::once(source).chain(canonical_source.as_deref()) {
                    if let Ok(relative) = candidate.strip_prefix(root)
                        && !relative.as_os_str().is_empty()
                    {
                        return Ok(Some(Path::new(category).join(relative)));
                    }
                }
            }
        }
        Ok(None)
    }
}

fn app_root(recovery_path: &Path) -> Option<&Path> {
    recovery_path.parent().and_then(Path::parent)
}

/// Library imports need durable paths even after the clip or its library moves.
/// Untitled projects collect their staged originals on first folder save.
pub(super) fn clip_media_root(
    document: Option<&DocumentHandle>,
    recovery_path: Option<&Path>,
) -> Result<PathBuf, String> {
    if let Some(document) = document
        && let Some(root) = project_folder::root_for_document(&document.path).map_err(display)?
    {
        return Ok(root.to_owned());
    }
    let root = app_media(recovery_path)?.join("clips");
    std::fs::create_dir_all(&root).map_err(display)?;
    root.canonicalize().map_err(display)
}

/// Prepared bounces go directly to a saved project's samples. Untitled and
/// legacy projects keep the existing recovery-owned staging location.
pub(super) fn bounce_directory(
    document: Option<&DocumentHandle>,
    recovery_path: Option<&Path>,
) -> Result<PathBuf, String> {
    if let Some(document) = document
        && let Some(root) = project_folder::root_for_document(&document.path).map_err(display)?
    {
        return project_folder::sample_directory(root, Path::new("bounces")).map_err(display);
    }
    app_media(recovery_path).map(|media| media.join("bounces"))
}

/// App-owned media of projects that have no folder.
pub(super) fn app_media(recovery_path: Option<&Path>) -> Result<PathBuf, String> {
    let default;
    let path = if let Some(path) = recovery_path {
        path
    } else {
        default = recovery::untitled_recovery_path()?;
        &default
    };
    app_root(path)
        .map(|root| root.join("media"))
        .ok_or("bounce media folder is unavailable".into())
}

/// Root for the recorder's immutable take directories. An unsaved or legacy
/// document uses the same app-owned storage as before.
pub fn sample_take_root(document: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(path) = document
        && let Some(root) = project_folder::root_for_document(path).map_err(display)?
    {
        return project_folder::sample_directory(root, Path::new("recorded")).map_err(display);
    }
    let recovery = recovery::untitled_recovery_path()?;
    app_root(&recovery)
        .map(|root| {
            let base = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
            let takes = base.join("sample-takes");
            takes.canonicalize().unwrap_or(takes)
        })
        .ok_or("sample take storage is unavailable".into())
}

pub(super) fn display(error: impl std::fmt::Display) -> String {
    hex_storage::text::lowercase_outside_verbatim(&error.to_string())
}

#[cfg(test)]
mod tests;
