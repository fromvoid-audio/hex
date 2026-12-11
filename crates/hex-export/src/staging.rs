//! Atomic staging, temporary-file creation, publication orchestration, and directory sync.
use crate::encoding::{WavWriteSpec, write_flac, write_wav};
use crate::{
    AppliedGain, BlockRenderer, ExportError, ExportFormat, ExportReport, MAX_TEMP_ATTEMPTS,
    NEXT_TEMP_ID, Publication, publication, stale_temporary,
};
use std::{
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
    sync::atomic::Ordering,
};

pub(crate) fn publish_new<R: BlockRenderer>(
    path: &Path,
    sample_rate: u32,
    start: u64,
    frames: u64,
    prepare_renderer: impl FnOnce() -> Result<R, ExportError>,
) -> Result<ExportReport, ExportError> {
    publish(
        path,
        sample_rate,
        start,
        frames,
        &Publication::CreateNew,
        prepare_renderer,
    )
}

pub(crate) fn publish<R: BlockRenderer>(
    path: &Path,
    sample_rate: u32,
    start: u64,
    frames: u64,
    publication: &Publication,
    prepare_renderer: impl FnOnce() -> Result<R, ExportError>,
) -> Result<ExportReport, ExportError> {
    publish_encoded(
        path,
        sample_rate,
        start,
        frames,
        publication,
        ExportFormat::Pcm16,
        prepare_renderer,
    )
}

/// Encoded export parameters for [`publish_encoded_preflighted_with_gain`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct StagedRenderSpec {
    pub(crate) sample_rate: u32,
    pub(crate) start: u64,
    pub(crate) frames: u64,
    pub(crate) encoding: ExportFormat,
    pub(crate) applied_gain: AppliedGain,
}

pub(crate) fn publish_encoded<R: BlockRenderer>(
    path: &Path,
    sample_rate: u32,
    start: u64,
    frames: u64,
    publication: &Publication,
    encoding: ExportFormat,
    prepare_renderer: impl FnOnce() -> Result<R, ExportError>,
) -> Result<ExportReport, ExportError> {
    publish_encoded_inner(
        path,
        StagedRenderSpec {
            sample_rate,
            start,
            frames,
            encoding,
            applied_gain: AppliedGain::UNITY,
        },
        publication,
        true,
        false,
        prepare_renderer,
    )
}

/// Create a project-owned bounce, discarding the owned stage on explicit
/// cancellation. Publication and other failures retain their recovery data.
pub(crate) fn publish_bounce<R: BlockRenderer>(
    path: &Path,
    sample_rate: u32,
    start: u64,
    frames: u64,
    prepare_renderer: impl FnOnce() -> Result<R, ExportError>,
) -> Result<ExportReport, ExportError> {
    publish_encoded_inner(
        path,
        StagedRenderSpec {
            sample_rate,
            start,
            frames,
            encoding: ExportFormat::Float32,
            applied_gain: AppliedGain::UNITY,
        },
        &Publication::CreateNew,
        true,
        true,
        prepare_renderer,
    )
}

/// Refuse a known destination collision or invalid overwrite consent before
/// rendering, resampling, or normalizing. Create-new publication remains the
/// authoritative race-safe check (see `publication::publish_new`).
pub(crate) fn preflight_destination(
    path: &Path,
    publication: &Publication,
) -> Result<(), ExportError> {
    if path.file_name().is_none() {
        return Err(ExportError::Invalid("destination has no file name"));
    }
    if let Publication::Replace(consent) = publication {
        consent.validate(path)?;
    } else {
        match fs::symlink_metadata(path) {
            Ok(_) => {
                return Err(ExportError::Io {
                    operation: "publish the wav without replacing the destination",
                    source: io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "destination already exists",
                    ),
                });
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(ExportError::Io {
                    operation: "inspect the destination before rendering",
                    source,
                });
            }
        }
    }
    Ok(())
}

/// Variant for callers that already called [`preflight_destination`] before
/// rendering, avoiding a redundant overwrite-consent SHA-256 read.
pub(crate) fn publish_encoded_preflighted_with_gain<R: BlockRenderer>(
    path: &Path,
    spec: StagedRenderSpec,
    publication: &Publication,
    prepare_renderer: impl FnOnce() -> Result<R, ExportError>,
) -> Result<ExportReport, ExportError> {
    publish_encoded_inner(path, spec, publication, false, false, prepare_renderer)
}

fn publish_encoded_inner<R: BlockRenderer>(
    path: &Path,
    spec: StagedRenderSpec,
    publication: &Publication,
    run_preflight: bool,
    discard_cancelled: bool,
    prepare_renderer: impl FnOnce() -> Result<R, ExportError>,
) -> Result<ExportReport, ExportError> {
    let StagedRenderSpec {
        sample_rate,
        start,
        frames,
        encoding,
        applied_gain,
    } = spec;
    if sample_rate == 0 {
        return Err(ExportError::Invalid("sample rate is zero"));
    }
    start
        .checked_add(frames)
        .ok_or(ExportError::Invalid("frame range overflows"))?;
    let (wav_data_bytes, byte_rate) = if encoding.is_flac() {
        if frames == 0 {
            return Err(ExportError::Invalid(
                "flac export requires at least one frame",
            ));
        }
        if !crate::is_supported_export_sample_rate(sample_rate) {
            return Err(ExportError::Invalid(
                "flac sample rate must be within 8000..=192000 hz",
            ));
        }
        if frames >= (1_u64 << 36) {
            return Err(ExportError::Invalid("flac exceeds the 36-bit sample limit"));
        }
        (0_u32, 0_u32)
    } else {
        let data_bytes = frames
            .checked_mul(u64::from(encoding.frame_bytes()))
            .and_then(|bytes| u32::try_from(bytes).ok())
            .filter(|bytes| *bytes <= u32::MAX - encoding.riff_overhead())
            .ok_or(ExportError::Invalid("wav exceeds the RIFF size limit"))?;
        let byte_rate = sample_rate
            .checked_mul(encoding.frame_bytes())
            .ok_or(ExportError::Invalid("sample rate is too large"))?;
        (data_bytes, byte_rate)
    };
    if run_preflight {
        preflight_destination(path, publication)?;
    }
    let mut renderer = prepare_renderer()?;
    // A matching name and an available advisory lock do not establish file
    // ownership. Retain unclaimed files, including possible recovery copies.
    let (file, temporary_path) = create_temporary(path)?;
    let mut publish_handle = file.try_clone().map_err(|source| {
        retained_stage(
            temporary_path.clone(),
            ExportError::Io {
                operation: "retain a handle to the temporary file",
                source,
            },
        )
    })?;
    // When available, keep this lock until return for older cooperating sweeps.
    let _ownership = stale_temporary::hold(&file);
    let write_result = (|| {
        let (clipped, actual_data_bytes) = if encoding.is_flac() {
            write_flac(file, sample_rate, start, frames, encoding, &mut renderer)?
        } else {
            let clipped = write_wav(
                file,
                WavWriteSpec {
                    sample_rate,
                    start,
                    frames,
                    data_bytes: wav_data_bytes,
                    byte_rate,
                    encoding,
                },
                &mut renderer,
            )?;
            (clipped, u64::from(wav_data_bytes))
        };
        let expected_len = if encoding.is_flac() {
            actual_data_bytes
        } else {
            actual_data_bytes + encoding.header_bytes()
        };
        let inspect_render = || {
            publish_handle.metadata().map_err(|source| ExportError::Io {
                operation: "inspect the completed render",
                source,
            })
        };
        let rendered = inspect_render()?;
        if rendered.len() != expected_len {
            return Err(ExportError::Invalid("rendered file length changed"));
        }
        renderer.before_publication()?;
        if matches!(publication, Publication::CreateNew) {
            let current = inspect_render()?;
            if current.len() != expected_len {
                return Err(ExportError::Invalid("rendered file length changed"));
            }
            // A staging rename may change Unix ctime while leaving the
            // descriptor's data intact. If the name still refers to this
            // file, require the same metadata as for confirmed replacement.
            if current.modified().ok() != rendered.modified().ok()
                || (!publication::unchanged_metadata(&rendered, &current)
                    && std::fs::symlink_metadata(&temporary_path)
                        .is_ok_and(|m| publication::unchanged_metadata(&current, &m)))
            {
                return Err(ExportError::Invalid("rendered file changed"));
            }
        }
        Ok((clipped, actual_data_bytes, rendered))
    })();
    let (clipped_samples, data_bytes, rendered) = match write_result {
        Ok(result) => result,
        Err(error) => {
            if discard_cancelled
                && matches!(error, ExportError::Cancelled)
                && discard_owned_stage(&publish_handle, &temporary_path)
            {
                return Err(error);
            }
            return Err(retained_stage(temporary_path, error));
        }
    };

    let (staging_remains, recovery_path) = match publication {
        Publication::CreateNew => {
            match publication::publish_new_from_file(&mut publish_handle, &temporary_path, path) {
                Ok(published) => (published.staging_remains(), None),
                Err(error) => {
                    let cause = match error {
                        publication::NewPublicationError::BeforeCopy(source) => ExportError::Io {
                            operation: "publish the wav without replacing the destination",
                            source,
                        },
                        publication::NewPublicationError::IncompleteCopy(source) => {
                            ExportError::IncompleteDestination {
                                path: path.to_owned(),
                                source,
                            }
                        }
                    };
                    return Err(retained_stage(temporary_path, cause));
                }
            }
        }
        Publication::Replace(consent) => {
            if let Err(error) =
                publication::replace_staged(&temporary_path, &rendered, path, consent, || {})
            {
                if matches!(error, ExportError::PublicationConflict { .. }) {
                    return Err(error);
                }
                return Err(retained_stage(temporary_path, error));
            }
            // The pathname can be changed after the exchange, so deleting it
            // cannot safely discard only the file that was displaced.
            (false, Some(temporary_path.clone()))
        }
    };

    // Never unlink `temporary_path` by pathname after create-new publication:
    // exclusive rename already consumed it, while descriptor-bound clone/copy
    // intentionally retain `temporary_path` rather than risking deletion of a
    // foreign file substituted at that pathname (`#8119` / `#8094`).
    let retained_stage = staging_remains.then(|| temporary_path.clone());
    #[cfg(unix)]
    let sync_error = sync_parent_directory(path).err();
    #[cfg(not(unix))]
    let sync_error: Option<io::Error> = None;

    if let Some(source) = sync_error {
        return Err(ExportError::PublishedButNotDurable {
            path: path.to_path_buf(),
            recovery_path: recovery_path.clone(),
            retained_stage,
            operation: "synchronize the destination directory",
            source,
        });
    }

    Ok(ExportReport {
        path: path.to_path_buf(),
        sample_rate,
        frames,
        data_bytes,
        clipped_samples,
        recovery_path,
        retained_stage,
        applied_gain_linear: applied_gain.linear,
        applied_gain_db: applied_gain.db,
    })
}

/// Remove only a stage that still matches the open writer's identity.
/// If the platform cannot identify the inode or deletion fails, retain it.
pub(crate) fn discard_owned_stage(file: &File, path: &Path) -> bool {
    #[cfg(unix)]
    {
        let (Ok(owned), Ok(current)) = (file.metadata(), fs::symlink_metadata(path)) else {
            return false;
        };
        publication::unchanged_metadata(&owned, &current) && fs::remove_file(path).is_ok()
    }
    #[cfg(not(unix))]
    {
        let _ = (file, path);
        false
    }
}

pub(crate) fn retained_stage(path: PathBuf, cause: ExportError) -> ExportError {
    ExportError::StagingRetained {
        path,
        cause: Box::new(cause),
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
pub(crate) mod after_exchange_hook {
    use std::{
        cell::{Cell, RefCell},
        path::Path,
    };

    type Hook = Box<dyn FnOnce(&Path)>;
    thread_local! { static HOOK: RefCell<Option<Hook>> = RefCell::new(None); }
    thread_local! { static FAIL_SYNC: Cell<bool> = const { Cell::new(false) }; }

    pub(crate) struct Guard;

    impl Drop for Guard {
        fn drop(&mut self) {
            HOOK.with(|hook| drop(hook.borrow_mut().take()));
        }
    }

    pub(crate) fn install(hook: impl FnOnce(&Path) + 'static) -> Guard {
        HOOK.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
        Guard
    }

    pub(crate) fn run(path: &Path) {
        if let Some(hook) = HOOK.with(|slot| slot.borrow_mut().take()) {
            hook(path);
        }
    }

    pub(crate) struct SyncGuard;

    impl Drop for SyncGuard {
        fn drop(&mut self) {
            FAIL_SYNC.with(|flag| flag.set(false));
        }
    }

    pub(crate) fn fail_sync() -> SyncGuard {
        FAIL_SYNC.with(|flag| flag.set(true));
        SyncGuard
    }

    pub(crate) fn sync_fails() -> bool {
        FAIL_SYNC.with(Cell::get)
    }
}

pub(crate) fn create_temporary(destination: &Path) -> Result<(File, PathBuf), ExportError> {
    let parent = destination.parent().unwrap_or_else(|| Path::new("."));
    let mut last_collision = None;
    for _ in 0..MAX_TEMP_ATTEMPTS {
        let identifier = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        // Keep temporary names short even near the final filename length limit.
        let temporary_name = stale_temporary::name(std::process::id(), identifier);
        let temporary_path = parent.join(temporary_name);
        match OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&temporary_path)
        {
            Ok(file) => return Ok((file, temporary_path)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                last_collision = Some(error);
            }
            Err(source) => {
                return Err(ExportError::Io {
                    operation: "create an exclusive temporary file",
                    source,
                });
            }
        }
    }
    Err(ExportError::Io {
        operation: "reserve a unique temporary file",
        source: last_collision.unwrap_or_else(|| {
            io::Error::new(
                io::ErrorKind::AlreadyExists,
                "temporary name attempts exhausted",
            )
        }),
    })
}

#[cfg(unix)]
pub(crate) fn is_unsupported_directory_sync(error: &io::Error) -> bool {
    if error.kind() == io::ErrorKind::Unsupported {
        return true;
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if let Some(code) = error.raw_os_error() {
        let errno = rustix::io::Errno::from_raw_os_error(code);
        return errno == rustix::io::Errno::INVAL
            || errno == rustix::io::Errno::NOTSUP
            || errno == rustix::io::Errno::OPNOTSUPP;
    }
    false
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn open_retry_eintr(
    path: &Path,
    flags: rustix::fs::OFlags,
    mode: rustix::fs::Mode,
) -> io::Result<File> {
    loop {
        match rustix::fs::open(path, flags, mode) {
            Ok(fd) => return Ok(File::from(fd)),
            Err(rustix::io::Errno::INTR) => continue,
            Err(err) => return Err(io::Error::from(err)),
        }
    }
}

#[cfg(unix)]
pub(crate) fn sync_directory(dir: &Path) -> io::Result<()> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let opened = open_retry_eintr(
        dir,
        rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    );
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let opened = File::open(dir);
    let file = opened?;
    match file.sync_all() {
        Ok(()) => Ok(()),
        Err(error) if is_unsupported_directory_sync(&error) => {
            eprintln!(
                "hex-export warning: directory sync unsupported for {} ({error}); continuing without directory fsync",
                dir.display()
            );
            Ok(())
        }
        Err(error) => Err(error),
    }
}

#[cfg(unix)]
pub(crate) fn sync_parent_directory(path: &Path) -> io::Result<()> {
    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    if after_exchange_hook::sync_fails() {
        return Err(io::Error::other("injected directory sync failure"));
    }
    let parent = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    sync_directory(parent)
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod directory_sync_tests {
    use super::*;

    #[test]
    fn sync_directory_rejects_regular_files() {
        let dir =
            std::env::temp_dir().join(format!("hex-export-sync-dir-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file_path = dir.join("regular.wav");
        std::fs::write(&file_path, b"data").unwrap();
        assert!(
            sync_directory(&file_path).is_err(),
            "sync_directory must reject non-directory paths via O_DIRECTORY"
        );
        assert!(sync_directory(&dir).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
