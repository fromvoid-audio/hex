//! Optimistic existing-project replacement with one validated recovery generation.
use crate::{
    FileToken, StorageError, encode,
    extended_attributes::{self, MetadataWarning},
    files::read_document,
};
use hex_project::Project;
use std::{
    fs::{self, File, Metadata, OpenOptions, Permissions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

const RECOVERY_MAGIC: &[u8; 8] = b"HEXRCVY\0";
const RECOVERY_VERSION: u32 = 1;
const RECOVERY_HEADER_BYTES: usize = 24;
const MAX_COMPONENT_BYTES: usize = 255;
const RECOVERY_SUFFIX: &str = ".hex-recovery";
const MAX_TEMP_ATTEMPTS: usize = 32;
/// In-place saves never follow a symbolic link, so a project opened through one
/// can only be saved to a new regular file.
const SYMLINK_TARGET_REFUSAL: &str = "project file is a symbolic link, so hex cannot replace it \
     in place. use save as to save it as a regular file";
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// Validated previous contents available for explicit recovery.
#[derive(Debug)]
pub struct RecoveryDocument {
    pub target: PathBuf,
    pub recovery_path: PathBuf,
    pub project: Project,
    pub token: FileToken,
}

/// A durability warning after the replacement is already visible at `path`.
#[derive(Debug)]
pub struct ReplaceWarning {
    pub operation: &'static str,
    pub source: io::Error,
}

/// Successful replacement state, including the token for the newly published file.
#[derive(Debug)]
pub struct ReplaceOutcome {
    pub path: PathBuf,
    pub recovery_path: PathBuf,
    pub token: FileToken,
    pub warning: Option<ReplaceWarning>,
    /// Extended attributes (such as Finder tags) of the replaced file that could
    /// not be carried onto the new one. The project itself was saved.
    pub metadata_warnings: Vec<MetadataWarning>,
}

/// Encoded snapshot bound to the target and token used for its compatibility
/// check. Publishing consumes it and repeats the normal optimistic checks.
pub struct PreparedReplacement<'a> {
    target: &'a Path,
    expected: &'a FileToken,
    bytes: Vec<u8>,
    requires_confirmation: bool,
}

/// Encode once and compare the actual output against an older reader's limit.
/// This does not touch the target or its recovery files.
pub fn prepare_replacement_within<'a>(
    target: &'a Path,
    expected: &'a FileToken,
    project: &Project,
    limit: usize,
) -> Result<PreparedReplacement<'a>, StorageError> {
    let bytes = encode(project)?;
    let requires_confirmation = expected.requires_schema_upgrade_for(project)
        || (expected.byte_len() <= limit && bytes.len() > limit);
    Ok(PreparedReplacement {
        target,
        expected,
        bytes,
        requires_confirmation,
    })
}

impl PreparedReplacement<'_> {
    /// Whether the caller must obtain consent before replacing this document.
    pub fn requires_confirmation(&self) -> bool {
        self.requires_confirmation
    }

    /// Publish this exact snapshot using the bound token and target. As with
    /// [`replace_existing`], the caller is responsible for obtaining consent.
    pub fn publish(self) -> Result<ReplaceOutcome, StorageError> {
        replace_encoded_with_hooks(
            self.target,
            self.expected,
            || Ok(self.bytes),
            sync_parent,
            sync_parent,
            || Ok(()),
            |source, destination| {
                extended_attributes::copy(source, destination, extended_attributes::Limits::DEFAULT)
            },
        )
    }
}

/// Return the deterministic hidden recovery sidecar path for a UTF-8 target name.
pub fn recovery_path(target: impl AsRef<Path>) -> Result<PathBuf, StorageError> {
    let target = target.as_ref();
    let basename = target_basename(target)?;
    let name = format!(".{basename}{RECOVERY_SUFFIX}");
    if name.len() > MAX_COMPONENT_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "recovery filename exceeds the filesystem component limit",
        )
        .into());
    }
    Ok(target_parent(target).join(name))
}

/// Validate and read the previous project stored beside `target`.
pub fn load_recovery(target: impl AsRef<Path>) -> Result<RecoveryDocument, StorageError> {
    let target = target.as_ref();
    let basename = target_basename(target)?;
    let recovery = recovery_path(target)?;
    let bytes = read_recovery_file(&recovery)?;
    let (project, token) = decode_envelope(bytes.into_boxed_slice(), &basename)?;
    Ok(RecoveryDocument {
        target: target.to_path_buf(),
        recovery_path: recovery,
        project,
        token,
    })
}

/// Replace an existing regular project only if its exact bytes still match `expected`.
///
/// The old bytes are copied into a validated, target-bound sidecar before the target
/// is atomically renamed. This narrows accidental-overwrite risk but is not a
/// filesystem compare-and-swap: an uncooperative writer can race the final check.
///
/// The new file keeps the old permission mode and, best effort, its extended
/// attributes such as Finder tags; attributes changed after they are copied and
/// before the rename are not carried over. A failed attribute copy never fails
/// the save and is reported in [`ReplaceOutcome::metadata_warnings`]. Owner,
/// group, macOS ACLs, creation date and extra hard links are not preserved; see
/// `extended_attributes` for the exact limits.
pub fn replace_existing(
    target: impl AsRef<Path>,
    expected: &FileToken,
    project: &Project,
) -> Result<ReplaceOutcome, StorageError> {
    let target = target.as_ref();
    replace_with_hooks(
        target,
        expected,
        project,
        sync_parent,
        sync_parent,
        || Ok(()),
        |source, destination| {
            extended_attributes::copy(source, destination, extended_attributes::Limits::DEFAULT)
        },
    )
}

/// Replace an existing project the user explicitly chose to overwrite, such as
/// Save As onto an existing name after the OS replace prompt. Only a file that
/// currently loads as a valid hex project is replaced, through
/// [`replace_existing`], so its bytes become the recovery generation. Anything
/// else (another format, a newer hex schema, a symbolic link) is refused and
/// left untouched.
pub fn replace_confirmed(
    target: impl AsRef<Path>,
    project: &Project,
) -> Result<ReplaceOutcome, StorageError> {
    let target = target.as_ref();
    let (_, token) = crate::load_with_token(target).map_err(|error| match error {
        StorageError::Io(error) => StorageError::Io(error),
        _ => StorageError::Invalid(
            "save as can only replace an existing hex project this version can open; choose another name",
        ),
    })?;
    replace_existing(target, &token, project)
}

fn replace_with_hooks(
    target: &Path,
    expected: &FileToken,
    project: &Project,
    sync_recovery_directory: impl FnOnce(&Path) -> io::Result<()>,
    sync_project_directory: impl FnOnce(&Path) -> io::Result<()>,
    before_project_rename: impl FnOnce() -> io::Result<()>,
    copy_metadata: impl FnOnce(&Path, &Path) -> Vec<MetadataWarning>,
) -> Result<ReplaceOutcome, StorageError> {
    replace_encoded_with_hooks(
        target,
        expected,
        || encode(project),
        sync_recovery_directory,
        sync_project_directory,
        before_project_rename,
        copy_metadata,
    )
}

fn replace_encoded_with_hooks(
    target: &Path,
    expected: &FileToken,
    encode_project: impl FnOnce() -> Result<Vec<u8>, StorageError>,
    sync_recovery_directory: impl FnOnce(&Path) -> io::Result<()>,
    sync_project_directory: impl FnOnce(&Path) -> io::Result<()>,
    before_project_rename: impl FnOnce() -> io::Result<()>,
    copy_metadata: impl FnOnce(&Path, &Path) -> Vec<MetadataWarning>,
) -> Result<ReplaceOutcome, StorageError> {
    let basename = target_basename(target)?;
    let recovery = recovery_path(target)?;
    let (target_permissions, mut target_fingerprint) = check_target_initial(target, expected)?;
    let parent = target_parent(target);
    let old_recovery = match inspect_recovery_header(&recovery, &basename)? {
        SidecarHeaderState::Absent => None,
        SidecarHeaderState::Owned(fingerprint) => Some(fingerprint),
        // A case-only or Unicode-normalization rename makes this path resolve to
        // the sidecar of the old name. Preserve it and start a fresh generation.
        SidecarHeaderState::Foreign { stored_basename } => {
            set_aside_recovery(&recovery, &parent, &stored_basename)?;
            None
        }
    };
    let new_bytes = encode_project()?;
    let header = envelope_header(&basename, expected.byte_len())?;

    let mut project_temp = prepare_temp(&parent, &new_bytes, Some(target_permissions.clone()))?;
    // Best effort: lost attributes are reported, never a reason to refuse the save.
    let metadata_warnings = copy_metadata(target, &project_temp.path);
    let mut recovery_temp = if let Some(inline) = expected.inline_bytes() {
        prepare_temp_with(&parent, Some(target_permissions.clone()), |file| {
            file.write_all(&header)?;
            file.write_all(basename.as_bytes())?;
            file.write_all(inline)
        })?
    } else {
        // Large document (> INLINE_TOKEN_BYTES_LIMIT): stream verified target bytes
        // straight into the recovery sidecar while hashing so RAM stays bounded
        // and any concurrent mutation aborts before publication.
        let mut digest_matched = false;
        let temp = prepare_temp_with(&parent, Some(target_permissions.clone()), |file| {
            use sha2::{Digest, Sha256};
            use std::io::Read;
            file.write_all(&header)?;
            file.write_all(basename.as_bytes())?;
            let (mut source, source_meta) = crate::files::open_document(target)?;
            if source_meta.len() != expected.byte_len() as u64 {
                return Ok(());
            }
            let mut hasher = Sha256::new();
            let mut buf = [0u8; 64 * 1024];
            let mut total = 0usize;
            loop {
                let count = match source.read(&mut buf) {
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    res => res?,
                };
                if count == 0 {
                    break;
                }
                total = total.saturating_add(count);
                if total > expected.byte_len() {
                    return Ok(());
                }
                hasher.update(&buf[..count]);
                file.write_all(&buf[..count])?;
            }
            let digest: [u8; 32] = hasher.finalize().into();
            digest_matched = total == expected.byte_len() && digest == expected.sha256();
            Ok(())
        })?;
        if !digest_matched {
            return Err(StorageError::Conflict {
                path: target.to_path_buf(),
            });
        }
        temp
    };

    // Refresh both paths before committing the recovery copy using lightweight
    // metadata fingerprints (falling back to full read only if target metadata changed).
    recheck_target_fast(
        target,
        expected,
        &target_permissions,
        &mut target_fingerprint,
    )?;
    recheck_recovery_fast(&recovery, old_recovery.as_ref())?;
    publish_recovery(
        &mut recovery_temp,
        &recovery,
        old_recovery.is_some(),
        target,
    )?;
    sync_recovery_directory(&parent).map_err(|source| StorageError::RecoveryBackupPublished {
        path: target.to_path_buf(),
        recovery_path: recovery.clone(),
        operation: "synchronize the recovery directory",
        source,
    })?;

    // Recheck immediately before the target rename. This is optimistic validation,
    // not a lock against a noncooperating writer in the final syscall window.
    recheck_target_fast(
        target,
        expected,
        &target_permissions,
        &mut target_fingerprint,
    )?;
    before_project_rename().map_err(|source| StorageError::RecoveryBackupPublished {
        path: target.to_path_buf(),
        recovery_path: recovery.clone(),
        operation: "prepare the replacement project",
        source,
    })?;
    fs::rename(&project_temp.path, target).map_err(|source| {
        StorageError::RecoveryBackupPublished {
            path: target.to_path_buf(),
            recovery_path: recovery.clone(),
            operation: "publish the replacement project",
            source,
        }
    })?;
    project_temp.disarm();

    let token = FileToken::from_validated_bytes(new_bytes.into());
    let warning = sync_project_directory(&parent)
        .err()
        .map(|source| ReplaceWarning {
            operation: "synchronize the project directory",
            source,
        });
    Ok(ReplaceOutcome {
        path: target.to_path_buf(),
        recovery_path: recovery,
        token,
        warning,
        metadata_warnings,
    })
}

fn target_parent(path: &Path) -> PathBuf {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf()
}

fn target_basename(path: &Path) -> Result<String, StorageError> {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(str::to_owned)
        .ok_or(StorageError::Invalid(
            "project target filename must be utf-8",
        ))
}

#[cfg(test)]
thread_local! {
    static REPLACEMENT_FULL_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn check_content(path: &Path, expected: &FileToken) -> Result<(), StorageError> {
    #[cfg(test)]
    REPLACEMENT_FULL_READS.with(|count| count.set(count.get() + 1));
    expected.check_unchanged(path)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FileFingerprint {
    len: u64,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    mtime: i64,
    #[cfg(unix)]
    mtime_nsec: i64,
    #[cfg(unix)]
    ctime: i64,
    #[cfg(unix)]
    ctime_nsec: i64,
    #[cfg(not(unix))]
    modified: Option<std::time::SystemTime>,
}

impl FileFingerprint {
    pub(super) fn from_metadata(metadata: &Metadata) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Self {
                len: metadata.len(),
                dev: metadata.dev(),
                ino: metadata.ino(),
                mtime: metadata.mtime(),
                mtime_nsec: metadata.mtime_nsec(),
                ctime: metadata.ctime(),
                ctime_nsec: metadata.ctime_nsec(),
            }
        }
        #[cfg(not(unix))]
        {
            Self {
                len: metadata.len(),
                modified: metadata.modified().ok(),
            }
        }
    }
}

fn inspect_target_metadata(path: &Path) -> Result<Metadata, StorageError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(StorageError::Conflict {
                path: path.to_path_buf(),
            });
        }
        Err(error) => return Err(error.into()),
    };
    if metadata.file_type().is_symlink() {
        return Err(StorageError::Invalid(SYMLINK_TARGET_REFUSAL));
    }
    if !metadata.is_file() {
        return Err(StorageError::Invalid(
            "project replacement target must be a regular file",
        ));
    }
    Ok(metadata)
}

fn check_target_initial(
    path: &Path,
    expected: &FileToken,
) -> Result<(Permissions, FileFingerprint), StorageError> {
    let metadata = inspect_target_metadata(path)?;
    if metadata.len() != expected.byte_len() as u64 {
        return Err(StorageError::Conflict {
            path: path.to_path_buf(),
        });
    }
    check_content(path, expected)?;
    let fingerprint = FileFingerprint::from_metadata(&metadata);
    Ok((metadata.permissions(), fingerprint))
}

fn recheck_target_fast(
    path: &Path,
    expected: &FileToken,
    initial_permissions: &Permissions,
    initial_fingerprint: &mut FileFingerprint,
) -> Result<(), StorageError> {
    let metadata = inspect_target_metadata(path)?;
    if !same_basic_permissions(&metadata.permissions(), initial_permissions) {
        return Err(StorageError::Invalid(
            "project permissions changed during replacement",
        ));
    }
    let current_fingerprint = FileFingerprint::from_metadata(&metadata);
    if current_fingerprint == *initial_fingerprint {
        return Ok(());
    }
    if metadata.len() != expected.byte_len() as u64 {
        return Err(StorageError::Conflict {
            path: path.to_path_buf(),
        });
    }
    check_content(path, expected)?;
    *initial_fingerprint = current_fingerprint;
    Ok(())
}

fn same_basic_permissions(left: &Permissions, right: &Permissions) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        left.mode() & 0o7777 == right.mode() & 0o7777
    }
    #[cfg(not(unix))]
    {
        left.readonly() == right.readonly()
    }
}

/// What occupies a project's recovery sidecar path.
enum SidecarHeaderState {
    Absent,
    /// A recognized envelope bound to this exact target name, fingerprinted
    /// without reading its full project payload into memory.
    Owned(FileFingerprint),
    /// A recognized envelope bound to another target name, such as the pre-rename
    /// name after a case-only rename on a case-insensitive volume.
    Foreign {
        stored_basename: String,
    },
}

fn inspect_recovery_header(
    path: &Path,
    basename: &str,
) -> Result<SidecarHeaderState, StorageError> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(SidecarHeaderState::Absent),
        Err(error) => Err(error.into()),
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err(StorageError::Invalid(
                    "recovery sidecar is a symbolic link; refusing replacement. use save as to save \
                     under a new name",
                ));
            }
            if !metadata.is_file() {
                return Err(StorageError::Invalid(
                    "recovery sidecar is not a regular file; refusing replacement",
                ));
            }
            // Recognizing the framing and bound name is enough to own a
            // generation. Read only the fixed header + basename (<= 279 bytes)
            // and check the total file length against the header rather than
            // reading the full project payload on every save.
            let file_len = metadata.len();
            if file_len < RECOVERY_HEADER_BYTES as u64 {
                return Err(StorageError::Invalid("invalid recovery envelope length"));
            }
            let mut file = File::open(path)?;
            let mut header = [0_u8; RECOVERY_HEADER_BYTES];
            file.read_exact(&mut header)?;
            if &header[..8] != RECOVERY_MAGIC {
                return Err(StorageError::Invalid("unrecognized recovery sidecar"));
            }
            let version = u32::from_le_bytes(
                header[8..12]
                    .try_into()
                    .map_err(|_| StorageError::Invalid("invalid recovery envelope version"))?,
            );
            if version != RECOVERY_VERSION {
                return Err(StorageError::Invalid(
                    "unsupported recovery envelope version",
                ));
            }
            let basename_length = u32::from_le_bytes(
                header[12..16]
                    .try_into()
                    .map_err(|_| StorageError::Invalid("invalid recovery target name length"))?,
            ) as usize;
            let payload_length = u64::from_le_bytes(
                header[16..24]
                    .try_into()
                    .map_err(|_| StorageError::Invalid("invalid recovery payload length"))?,
            );
            if basename_length == 0 || basename_length > MAX_COMPONENT_BYTES {
                return Err(StorageError::Invalid("invalid recovery target name length"));
            }
            let expected_length = (RECOVERY_HEADER_BYTES as u64)
                .checked_add(basename_length as u64)
                .and_then(|length| length.checked_add(payload_length))
                .ok_or(StorageError::Invalid("recovery envelope length overflow"))?;
            if expected_length != file_len {
                return Err(StorageError::Invalid(
                    "recovery envelope length does not match its payload",
                ));
            }
            let mut name_buf = [0_u8; MAX_COMPONENT_BYTES];
            let name_bytes = &mut name_buf[..basename_length];
            file.read_exact(name_bytes)?;
            let stored_basename = std::str::from_utf8(name_bytes)
                .map_err(|_| StorageError::Invalid("recovery target name is not utf-8"))?;
            if stored_basename == basename {
                Ok(SidecarHeaderState::Owned(FileFingerprint::from_metadata(
                    &metadata,
                )))
            } else {
                Ok(SidecarHeaderState::Foreign {
                    stored_basename: stored_basename.to_owned(),
                })
            }
        }
    }
}

fn recheck_recovery_fast(
    path: &Path,
    expected: Option<&FileFingerprint>,
) -> Result<(), StorageError> {
    match (expected, fs::symlink_metadata(path)) {
        (None, Err(error)) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        (None, Ok(_)) => Err(StorageError::Invalid(
            "recovery sidecar changed during project replacement",
        )),
        (None, Err(error)) => Err(error.into()),
        (Some(_), Err(error)) if error.kind() == io::ErrorKind::NotFound => Err(
            StorageError::Invalid("recovery sidecar changed during project replacement"),
        ),
        (Some(_), Err(error)) => Err(error.into()),
        (Some(expected_fp), Ok(metadata)) => {
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Err(StorageError::Invalid(
                    "recovery sidecar changed during project replacement",
                ));
            }
            if FileFingerprint::from_metadata(&metadata) != *expected_fp {
                return Err(StorageError::Invalid(
                    "recovery sidecar changed during project replacement",
                ));
            }
            Ok(())
        }
    }
}

/// Move a validated foreign sidecar to an unused `.moved-N` name, never replacing
/// an existing file, so its previous project stays available for manual recovery.
fn set_aside_recovery(
    recovery: &Path,
    parent: &Path,
    stored_basename: &str,
) -> Result<(), StorageError> {
    for attempt in 1..=MAX_TEMP_ATTEMPTS {
        let name = format!(".{stored_basename}{RECOVERY_SUFFIX}.moved-{attempt}");
        if name.len() > MAX_COMPONENT_BYTES {
            return Err(StorageError::Invalid(
                "recovery sidecar of a renamed project cannot be set aside; use save as",
            ));
        }
        let destination = parent.join(name);
        match crate::publication::publish_new(recovery, &destination) {
            Ok(published) => {
                if published.staging_remains() {
                    fs::remove_file(recovery)?;
                }
                sync_parent(parent)?;
                return Ok(());
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Err(StorageError::Invalid(
        "no free name to set aside the recovery sidecar of a renamed project; use save as",
    ))
}

fn read_recovery_file(path: &Path) -> Result<Vec<u8>, StorageError> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(StorageError::Invalid(
            "recovery sidecar must be a regular non-symbolic file",
        ));
    }
    read_document(path)
}

fn envelope_header(
    basename: &str,
    payload_len: usize,
) -> Result<[u8; RECOVERY_HEADER_BYTES], StorageError> {
    if basename.len() > MAX_COMPONENT_BYTES {
        return Err(StorageError::Invalid(
            "project target filename exceeds filesystem component limit",
        ));
    }
    let mut header = [0; RECOVERY_HEADER_BYTES];
    header[..8].copy_from_slice(RECOVERY_MAGIC);
    header[8..12].copy_from_slice(&RECOVERY_VERSION.to_le_bytes());
    header[12..16].copy_from_slice(&(basename.len() as u32).to_le_bytes());
    header[16..24].copy_from_slice(&(payload_len as u64).to_le_bytes());
    Ok(header)
}

pub(crate) fn encode_envelope(basename: &str, payload: &[u8]) -> Result<Vec<u8>, StorageError> {
    let header = envelope_header(basename, payload.len())?;
    let basename_bytes = basename.as_bytes();
    // Journal callers append a generation. Reserve it now so extending
    // the envelope does not reallocate the entire project payload.
    let capacity = RECOVERY_HEADER_BYTES
        .checked_add(basename_bytes.len())
        .and_then(|size| size.checked_add(payload.len()))
        .and_then(|size| size.checked_add(std::mem::size_of::<u64>()))
        .ok_or(StorageError::Invalid("recovery envelope size overflow"))?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(capacity)
        .map_err(|_| StorageError::Invalid("could not reserve recovery envelope memory"))?;
    bytes.extend_from_slice(&header);
    bytes.extend_from_slice(basename_bytes);
    bytes.extend_from_slice(payload);
    Ok(bytes)
}

fn decode_envelope(
    bytes: Box<[u8]>,
    expected_basename: &str,
) -> Result<(Project, FileToken), StorageError> {
    let (basename, payload) = parse_envelope(&bytes)?;
    if basename != expected_basename {
        return Err(StorageError::Invalid(
            "recovery sidecar belongs to a different project target; use save as",
        ));
    }
    let decoded = crate::decode_with_metadata(payload)?;
    let start = bytes.len() - payload.len();
    Ok((
        decoded.project,
        FileToken::from_decoded(bytes, start, decoded.version, decoded.capabilities),
    ))
}

/// Validate envelope framing and return its bound target name and payload.
pub(crate) fn parse_envelope(bytes: &[u8]) -> Result<(&str, &[u8]), StorageError> {
    parse_framed_payload(bytes, RECOVERY_MAGIC)
}

/// The previous save and the recovery journal use identical framing with
/// different magic. Borrow the payload without rewriting the header.
pub(crate) fn parse_framed_payload<'a>(
    bytes: &'a [u8],
    magic: &[u8; 8],
) -> Result<(&'a str, &'a [u8]), StorageError> {
    if bytes.len() < RECOVERY_HEADER_BYTES {
        return Err(StorageError::Invalid("invalid recovery envelope length"));
    }
    if &bytes[..8] != magic {
        return Err(StorageError::Invalid("unrecognized recovery sidecar"));
    }
    let version = u32::from_le_bytes(
        bytes[8..12]
            .try_into()
            .map_err(|_| StorageError::Invalid("invalid recovery envelope version"))?,
    );
    if version != RECOVERY_VERSION {
        return Err(StorageError::Invalid(
            "unsupported recovery envelope version",
        ));
    }
    let basename_length = u32::from_le_bytes(
        bytes[12..16]
            .try_into()
            .map_err(|_| StorageError::Invalid("invalid recovery target name length"))?,
    ) as usize;
    let payload_length = u64::from_le_bytes(
        bytes[16..24]
            .try_into()
            .map_err(|_| StorageError::Invalid("invalid recovery payload length"))?,
    );
    if basename_length == 0 || basename_length > MAX_COMPONENT_BYTES {
        return Err(StorageError::Invalid("invalid recovery target name length"));
    }
    let payload_length = usize::try_from(payload_length)
        .map_err(|_| StorageError::Invalid("recovery payload length overflow"))?;
    let expected_length = RECOVERY_HEADER_BYTES
        .checked_add(basename_length)
        .and_then(|length| length.checked_add(payload_length))
        .ok_or(StorageError::Invalid("recovery envelope length overflow"))?;
    if expected_length != bytes.len() {
        return Err(StorageError::Invalid(
            "recovery envelope length does not match its payload",
        ));
    }
    let basename_end = RECOVERY_HEADER_BYTES + basename_length;
    let basename = std::str::from_utf8(&bytes[RECOVERY_HEADER_BYTES..basename_end])
        .map_err(|_| StorageError::Invalid("recovery target name is not utf-8"))?;
    Ok((basename, &bytes[basename_end..]))
}

pub(crate) struct Temporary {
    pub(crate) path: PathBuf,
    #[cfg(unix)]
    identity: (u64, u64),
    armed: bool,
}

impl Temporary {
    pub(crate) fn disarm(&mut self) {
        self.armed = false;
    }

    /// Remove `self.path` only when its entry still resolves without symlink
    /// traversal to the exact regular-file identity created by this process.
    ///
    /// Platform limitation: POSIX/macOS has no kernel-atomic `unlink`-if-inode
    /// syscall, so a same-user process racing the window between `lstat` and
    /// `unlink` cannot be ruled out by pathname unlink alone. Any substitution
    /// observed before removal preserves the foreign entry untouched.
    pub(crate) fn remove_if_unsubstituted(&self) -> io::Result<bool> {
        let metadata = match fs::symlink_metadata(&self.path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        };
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Ok(false);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if (metadata.dev(), metadata.ino()) != self.identity {
                return Ok(false);
            }
        }
        fs::remove_file(&self.path)?;
        Ok(true)
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.remove_if_unsubstituted();
        }
    }
}

pub(crate) fn prepare_temp(
    parent: &Path,
    bytes: &[u8],
    permissions: Option<Permissions>,
) -> Result<Temporary, StorageError> {
    prepare_temp_with(parent, permissions, |file| file.write_all(bytes))
}

pub(crate) fn prepare_temp_with(
    parent: &Path,
    permissions: Option<Permissions>,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> Result<Temporary, StorageError> {
    let mut created = None;
    for _ in 0..MAX_TEMP_ATTEMPTS {
        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!(".hex-r-{}-{id}", std::process::id()));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&path) {
            Ok(file) => {
                #[cfg(unix)]
                let identity = {
                    use std::os::unix::fs::MetadataExt;
                    let meta = file.metadata()?;
                    (meta.dev(), meta.ino())
                };
                created = Some((
                    Temporary {
                        path,
                        #[cfg(unix)]
                        identity,
                        armed: true,
                    },
                    file,
                ));
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
    let (temporary, mut file) = created.ok_or(StorageError::Invalid(
        "could not reserve short recovery temporary filename",
    ))?;
    if let Some(permissions) = permissions {
        file.set_permissions(permissions)?;
    }
    write(&mut file)?;
    file.sync_all()?;
    drop(file);
    Ok(temporary)
}

fn publish_recovery(
    temporary: &mut Temporary,
    recovery: &Path,
    replacing_owned: bool,
    target: &Path,
) -> Result<(), StorageError> {
    if replacing_owned {
        // The caller validated this exact owned sidecar immediately before this
        // atomic rename. A remaining race with external writers is not CAS.
        fs::rename(&temporary.path, recovery)?;
        temporary.disarm();
    } else {
        match fs::symlink_metadata(recovery) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Ok(_) => {
                return Err(StorageError::Invalid(
                    "recovery sidecar appeared during project replacement",
                ));
            }
            Err(error) => return Err(error.into()),
        }
        let published = crate::publication::publish_new(&temporary.path, recovery)?;
        if published.staging_remains()
            && let Err(source) = temporary.remove_if_unsubstituted()
        {
            return Err(StorageError::RecoveryBackupPublished {
                path: target.to_path_buf(),
                recovery_path: recovery.to_path_buf(),
                operation: "remove the recovery temporary file",
                source,
            });
        }
        temporary.disarm();
    }
    Ok(())
}

pub(crate) fn sync_parent(parent: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        File::open(parent)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = parent;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{load, load_with_token, save_new};
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEST_DIR: AtomicU64 = AtomicU64::new(0);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let id = NEXT_TEST_DIR.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("hex-replace-test-{}-{id}", std::process::id()));
            fs::create_dir(&path).expect("create unique test directory");
            Self(path)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn project(rate: u32) -> Project {
        Project::new(rate).expect("project")
    }

    #[test]
    fn replacement_publishes_exact_recovery_and_returns_new_token() {
        let directory = TestDir::new();
        let target = directory.0.join("MiXeD Project.hex");
        let previous = project(48_000);
        let replacement = project(44_100);
        save_new(&target, &previous).expect("initial project");
        let (_, token) = load_with_token(&target).expect("capture token");

        let outcome = replace_existing(&target, &token, &replacement).expect("replace project");
        assert_eq!(outcome.path, target);
        assert_eq!(
            outcome.recovery_path,
            recovery_path(&target).expect("sidecar path")
        );
        assert!(outcome.warning.is_none());
        assert_eq!(load(&target).expect("load replacement"), replacement);
        outcome
            .token
            .check_unchanged(&target)
            .expect("new token matches published bytes");

        let recovered = load_recovery(&target).expect("validated old project");
        assert_eq!(recovered.target, target);
        assert_eq!(recovered.project, previous);
        assert_eq!(recovered.token.bytes(), token.bytes());
        assert_eq!(recovered.recovery_path, outcome.recovery_path);
        assert_eq!(fs::read_dir(&directory.0).expect("list files").count(), 2);
    }

    #[test]
    fn prepared_replacement_publishes_checked_snapshot_and_recovery() {
        let directory = TestDir::new();
        let target = directory.0.join("prepared.hex");
        let previous = project(48_000);
        let snapshot = project(44_100);
        save_new(&target, &previous).unwrap();
        let (_, token) = load_with_token(&target).unwrap();
        let bytes = encode(&snapshot).unwrap();
        let prepared =
            prepare_replacement_within(&target, &token, &snapshot, bytes.len() - 1).unwrap();
        assert_eq!(
            prepared.requires_confirmation(),
            token
                .requires_save_confirmation_within(&snapshot, bytes.len() - 1)
                .unwrap()
        );
        drop(snapshot);
        let outcome = prepared.publish().unwrap();
        assert_eq!(fs::read(&target).unwrap(), bytes);
        outcome.token.check_unchanged(&target).unwrap();
        assert_eq!(load_recovery(&target).unwrap().project, previous);
    }

    #[test]
    fn prepared_replacement_refuses_changed_target_without_recovery() {
        let directory = TestDir::new();
        let target = directory.0.join("prepared-conflict.hex");
        save_new(&target, &project(48_000)).unwrap();
        let (_, token) = load_with_token(&target).unwrap();
        let replacement = project(44_100);
        let prepared =
            prepare_replacement_within(&target, &token, &replacement, usize::MAX).unwrap();
        let external = encode(&project(96_000)).unwrap();
        fs::write(&target, &external).unwrap();
        assert!(matches!(
            prepared.publish(),
            Err(StorageError::Conflict { .. })
        ));
        assert_eq!(fs::read(&target).unwrap(), external);
        assert!(!recovery_path(&target).unwrap().exists());
    }

    #[test]
    fn repeated_replacement_retains_only_the_most_recent_prior_generation() {
        let directory = TestDir::new();
        let target = directory.0.join("roll.hex");
        let first = project(48_000);
        let second = project(44_100);
        let third = project(96_000);
        save_new(&target, &first).expect("initial project");
        let (_, first_token) = load_with_token(&target).expect("first token");
        let second_outcome = replace_existing(&target, &first_token, &second).expect("first roll");
        let third_outcome =
            replace_existing(&target, &second_outcome.token, &third).expect("second roll");

        assert_eq!(load(&target).expect("latest project"), third);
        let recovered = load_recovery(&target).expect("latest prior generation");
        assert_eq!(recovered.project, second);
        assert_eq!(recovered.token.bytes(), second_outcome.token.bytes());
        third_outcome
            .token
            .check_unchanged(&target)
            .expect("latest token");
        assert_eq!(fs::read_dir(&directory.0).expect("list files").count(), 2);
    }

    #[test]
    fn formatting_change_conflicts_without_touching_target_or_creating_recovery() {
        let directory = TestDir::new();
        let target = directory.0.join("conflict.hex");
        let original = project(48_000);
        save_new(&target, &original).expect("initial project");
        let (_, token) = load_with_token(&target).expect("token");
        let mut changed = fs::read(&target).expect("read original");
        changed.push(b'\n');
        fs::write(&target, &changed).expect("external formatting edit");

        let conflict = replace_existing(&target, &token, &project(44_100));
        assert!(matches!(&conflict, Err(StorageError::Conflict { path }) if *path == target));
        let message = conflict
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default();
        let message = crate::text::plain(&message);
        assert!(message.starts_with(&format!(
            "project changed outside hex at {}",
            target.display()
        )));
        for step in ["use save as", "reopen the original", "compare"] {
            assert!(message.contains(step), "{message:?} must name {step:?}");
        }
        let app_text = message.replace(&target.display().to_string(), "");
        assert_eq!(app_text, app_text.to_lowercase());
        assert_eq!(
            fs::read(&target).expect("unchanged external content"),
            changed
        );
        assert!(!recovery_path(&target).expect("sidecar path").exists());
        assert_eq!(fs::read_dir(&directory.0).expect("list files").count(), 1);
    }

    #[test]
    fn undecodable_payload_in_a_recognized_sidecar_does_not_block_save() {
        let directory = TestDir::new();
        let target = directory.0.join("strict.hex");
        let previous = project(48_000);
        save_new(&target, &previous).expect("initial project");
        let (_, token) = load_with_token(&target).expect("token");
        let sidecar = recovery_path(&target).expect("sidecar path");
        let foreign = encode_envelope("other.hex", b"{\"version\":1}").expect("envelope");
        fs::write(&sidecar, &foreign).expect("undecodable foreign generation");
        replace_existing(&target, &token, &project(44_100)).expect("save past foreign");
        let moved = directory.0.join(".other.hex.hex-recovery.moved-1");
        assert_eq!(fs::read(moved).expect("set aside"), foreign);

        let (_, token) = load_with_token(&target).expect("token");
        let previous_bytes = token.bytes().to_vec();
        fs::write(
            &sidecar,
            encode_envelope("strict.hex", b"not a project").expect("envelope"),
        )
        .expect("undecodable owned generation");
        let replacement = project(96_000);
        replace_existing(&target, &token, &replacement).expect("save past owned");
        assert_eq!(load(&target).expect("saved"), replacement);
        let recovered = load_recovery(&target).expect("fresh generation");
        assert_eq!(recovered.token.bytes(), previous_bytes);
        assert_eq!(recovered.project, project(44_100));
    }

    #[test]
    fn unknown_or_malformed_recovery_files_are_preserved_byte_for_byte() {
        let directory = TestDir::new();
        let target = directory.0.join("owned.hex");
        let sidecar = recovery_path(&target).expect("sidecar path");
        let original = project(48_000);
        save_new(&target, &original).expect("initial project");
        let (_, token) = load_with_token(&target).expect("token");
        for bytes in [
            b"unrelated contents".to_vec(),
            vec![0_u8; RECOVERY_HEADER_BYTES],
            {
                let mut future = encode_envelope("owned.hex", token.bytes()).expect("envelope");
                future[8..12].copy_from_slice(&2_u32.to_le_bytes());
                future
            },
            {
                let mut overflow = encode_envelope("owned.hex", token.bytes()).expect("envelope");
                overflow[16..24].copy_from_slice(&u64::MAX.to_le_bytes());
                overflow
            },
            {
                let mut truncated = encode_envelope("owned.hex", token.bytes()).expect("envelope");
                truncated.pop();
                truncated
            },
        ] {
            fs::write(&sidecar, &bytes).expect("unrecognized sidecar");
            assert!(replace_existing(&target, &token, &project(44_100)).is_err());
            assert_eq!(fs::read(&target).expect("old target"), token.bytes());
            assert_eq!(fs::read(&sidecar).expect("preserved sidecar"), bytes);
        }
        fs::remove_file(&sidecar).expect("remove own fixture");
        fs::create_dir(&sidecar).expect("directory at sidecar path");
        assert!(replace_existing(&target, &token, &project(44_100)).is_err());
        assert!(sidecar.is_dir());
        assert_eq!(fs::read(&target).expect("old target"), token.bytes());
        fs::remove_dir(&sidecar).expect("remove own directory fixture");
        fs::write(&target, vec![b' '; crate::LEGACY_READER_DOCUMENT_BYTES + 1])
            .expect("oversized current file");
        assert!(matches!(
            replace_existing(&target, &token, &project(44_100)),
            Err(StorageError::Conflict { .. })
        ));
        assert!(!sidecar.exists());
    }

    #[test]
    fn foreign_bound_sidecar_is_set_aside_and_long_sidecar_name_is_refused() {
        let directory = TestDir::new();
        let target = directory.0.join("target.hex");
        let original = project(48_000);
        save_new(&target, &original).expect("initial project");
        let (_, token) = load_with_token(&target).expect("token");
        let envelope = encode_envelope("other.hex", token.bytes()).expect("valid envelope");
        let sidecar = recovery_path(&target).expect("sidecar path");
        fs::write(&sidecar, &envelope).expect("foreign recovery fixture");
        let replacement = project(44_100);
        replace_existing(&target, &token, &replacement).expect("foreign sidecar set aside");
        assert_eq!(load(&target).expect("replaced target"), replacement);
        assert_eq!(
            load_recovery(&target).expect("fresh generation").project,
            original
        );
        let moved = directory.0.join(".other.hex.hex-recovery.moved-1");
        assert_eq!(
            fs::read(&moved).expect("preserved foreign sidecar"),
            envelope
        );
        let (_, token) = load_with_token(&target).expect("token after replacement");
        let original_bytes = token.bytes().to_vec();

        let too_long = directory.0.join(format!("{}.hex", "x".repeat(245)));
        assert!(matches!(
            recovery_path(&too_long),
            Err(StorageError::Io(error)) if error.kind() == io::ErrorKind::InvalidInput
        ));
        assert_eq!(fs::read(&target).expect("target unchanged"), original_bytes);
    }

    /// True when `renamed` resolves to the existing file `original` in `directory`.
    #[cfg(unix)]
    fn names_fold(directory: &Path, original: &str, renamed: &str) -> bool {
        use std::os::unix::fs::MetadataExt;
        let (Ok(left), Ok(right)) = (
            fs::metadata(directory.join(original)),
            fs::metadata(directory.join(renamed)),
        ) else {
            return false;
        };
        left.ino() == right.ino()
    }

    #[cfg(unix)]
    fn rename_by_equivalent_name_keeps_saving(original: &str, renamed: &str) {
        let directory = TestDir::new();
        let old_target = directory.0.join(original);
        let first = project(48_000);
        let second = project(44_100);
        save_new(&old_target, &first).expect("initial project");
        let (_, token) = load_with_token(&old_target).expect("first token");
        replace_existing(&old_target, &token, &second).expect("sidecar bound to old name");
        if !names_fold(&directory.0, original, renamed) {
            eprintln!("skipped: temp volume does not fold {original:?} and {renamed:?}");
            return;
        }
        let old_sidecar = fs::read(recovery_path(&old_target).expect("old sidecar path"))
            .expect("old sidecar bytes");

        let new_target = directory.0.join(renamed);
        fs::rename(&old_target, &new_target).expect("equivalent-name rename");
        let (_, token) = load_with_token(&new_target).expect("token after rename");
        let third = project(96_000);
        replace_existing(&new_target, &token, &third).expect("save after rename");

        assert_eq!(load(&new_target).expect("saved project"), third);
        assert_eq!(
            load_recovery(&new_target).expect("fresh sidecar").project,
            second
        );
        let moved = directory
            .0
            .join(format!(".{original}{RECOVERY_SUFFIX}.moved-1"));
        assert_eq!(fs::read(moved).expect("old sidecar preserved"), old_sidecar);
        assert_eq!(fs::read_dir(&directory.0).expect("list files").count(), 3);
    }

    #[cfg(unix)]
    #[test]
    fn case_only_rename_sets_aside_old_sidecar_and_saves() {
        rename_by_equivalent_name_keeps_saving("song.hex", "Song.hex");
    }

    #[cfg(unix)]
    #[test]
    fn normalization_only_rename_sets_aside_old_sidecar_and_saves() {
        rename_by_equivalent_name_keeps_saving("caf\u{e9}.hex", "cafe\u{301}.hex");
    }

    #[test]
    fn injected_precommit_failure_leaves_old_target_and_published_recovery() {
        let directory = TestDir::new();
        let target = directory.0.join("precommit.hex");
        let previous = project(48_000);
        save_new(&target, &previous).expect("initial project");
        let (_, token) = load_with_token(&target).expect("token");
        let error = replace_with_hooks(
            &target,
            &token,
            &project(44_100),
            |_| Ok(()),
            |_| Ok(()),
            || Err(io::Error::other("injected precommit failure")),
            |_, _| Vec::new(),
        )
        .expect_err("injected failure");
        assert!(matches!(
            &error,
            StorageError::RecoveryBackupPublished { path, .. } if path == &target
        ));
        assert!(error.to_string().contains("recovery copy"));
        assert_eq!(load(&target).expect("old target remains"), previous);
        assert_eq!(
            load_recovery(&target).expect("duplicate recovery").project,
            previous
        );
    }

    #[test]
    fn recovery_directory_sync_failure_preserves_original_and_allows_retry() {
        let directory = TestDir::new();
        let target = directory.0.join("recovery-sync.hex");
        let sidecar = recovery_path(&target).expect("sidecar path");
        let previous = project(48_000);
        let replacement = project(44_100);
        save_new(&target, &previous).expect("initial project");
        let (_, token) = load_with_token(&target).expect("original token");
        let original_bytes = fs::read(&target).expect("original bytes");

        let error = replace_with_hooks(
            &target,
            &token,
            &replacement,
            |parent| {
                assert_eq!(parent, directory.0);
                Err(io::Error::other("injected recovery sync failure"))
            },
            |_| panic!("project directory sync must not run before commit"),
            || panic!("project rename must not run after recovery sync failure"),
            |_, _| Vec::new(),
        )
        .expect_err("recovery directory sync fails");
        assert!(matches!(
            error,
            StorageError::RecoveryBackupPublished {
                path, recovery_path, operation: "synchronize the recovery directory", source,
            } if path == target && recovery_path == sidecar
                && source.to_string() == "injected recovery sync failure"
        ));
        assert_eq!(fs::read(&target).expect("original file"), original_bytes);
        token
            .check_unchanged(&target)
            .expect("original token remains valid");
        let recovered = load_recovery(&target).expect("published recovery is valid");
        assert_eq!(recovered.project, previous);
        assert_eq!(recovered.token.bytes(), original_bytes);
        let recovery_bytes = fs::read(&sidecar).expect("published recovery bytes");
        let mut paths: Vec<_> = fs::read_dir(&directory.0)
            .expect("list files after failure")
            .map(|entry| entry.expect("directory entry").path())
            .collect();
        paths.sort();
        let mut expected_paths = vec![target.clone(), sidecar.clone()];
        expected_paths.sort();
        assert_eq!(paths, expected_paths, "temporary files are removed");

        let outcome = replace_existing(&target, &token, &replacement).expect("normal retry");
        assert!(outcome.warning.is_none());
        assert_eq!(load(&target).expect("replacement after retry"), replacement);
        outcome.token.check_unchanged(&target).expect("new token");
        assert_eq!(
            fs::read(&sidecar).expect("recovery after retry"),
            recovery_bytes
        );
        assert_eq!(
            load_recovery(&target)
                .expect("recovery after retry")
                .project,
            previous
        );
        assert_eq!(fs::read_dir(&directory.0).expect("list files").count(), 2);
    }

    #[test]
    fn postcommit_sync_failure_returns_adoptable_token_and_recovery_path() {
        let directory = TestDir::new();
        let target = directory.0.join("postcommit.hex");
        let previous = project(48_000);
        let replacement = project(44_100);
        save_new(&target, &previous).expect("initial project");
        let (_, token) = load_with_token(&target).expect("token");
        let outcome = replace_with_hooks(
            &target,
            &token,
            &replacement,
            |_| Ok(()),
            |_| Err(io::Error::other("injected directory sync failure")),
            || Ok(()),
            |_, _| Vec::new(),
        )
        .expect("commit returns an outcome with a warning");

        assert_eq!(load(&target).expect("published project"), replacement);
        outcome
            .token
            .check_unchanged(&target)
            .expect("new token adopts committed file");
        assert_eq!(
            outcome.recovery_path,
            recovery_path(&target).expect("recovery path")
        );
        let warning = outcome.warning.expect("postcommit warning");
        assert_eq!(warning.operation, "synchronize the project directory");
        assert_eq!(
            warning.source.to_string(),
            "injected directory sync failure"
        );
        assert_eq!(
            load_recovery(&target).expect("previous project").project,
            previous
        );
    }

    #[cfg(unix)]
    #[test]
    fn target_and_sidecar_symlinks_are_refused_without_following_or_replacing() {
        let directory = TestDir::new();
        let actual = directory.0.join("actual.hex");
        let target_link = directory.0.join("target-link.hex");
        let original = project(48_000);
        save_new(&actual, &original).expect("actual project");
        std::os::unix::fs::symlink(&actual, &target_link).expect("target symlink");
        let (_, token) = load_with_token(&target_link).expect("token from linked load");
        let refused = replace_existing(&target_link, &token, &project(44_100));
        assert!(matches!(
            &refused,
            Err(StorageError::Invalid(reason)) if *reason == SYMLINK_TARGET_REFUSAL
        ));
        let message = refused
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default();
        assert!(message.contains("symbolic link") && message.contains("use save as"));
        assert_eq!(message, message.to_lowercase());
        assert_eq!(fs::read_link(&target_link).expect("link stays"), actual);
        assert_eq!(load(&actual).expect("real target unchanged"), original);

        let normal = directory.0.join("normal.hex");
        save_new(&normal, &original).expect("normal project");
        let (_, normal_token) = load_with_token(&normal).expect("normal token");
        let sidecar = recovery_path(&normal).expect("recovery path");
        std::os::unix::fs::symlink("external", &sidecar).expect("sidecar symlink");
        assert!(matches!(
            replace_existing(&normal, &normal_token, &project(44_100)),
            Err(StorageError::Invalid(reason))
                if reason.contains("recovery sidecar is a symbolic link")
                    && reason.contains("use save as")
        ));
        assert_eq!(
            fs::read_link(&sidecar).expect("sidecar link stays"),
            Path::new("external")
        );
        assert_eq!(load(&normal).expect("normal project unchanged"), original);
    }

    #[cfg(unix)]
    #[test]
    fn replacement_and_recovery_preserve_existing_basic_mode() {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

        let directory = TestDir::new();
        let target = directory.0.join("private.hex");
        let previous = project(48_000);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&target)
            .expect("create private project");
        file.write_all(&encode(&previous).expect("encode project"))
            .expect("write project");
        file.sync_all().expect("sync project");
        drop(file);
        let (_, token) = load_with_token(&target).expect("private token");

        let outcome = replace_existing(&target, &token, &project(44_100)).expect("replace");
        let target_mode = fs::metadata(&target).expect("target metadata").mode() & 0o777;
        let recovery_mode = fs::metadata(&outcome.recovery_path)
            .expect("recovery metadata")
            .mode()
            & 0o777;
        assert_eq!(target_mode, 0o600);
        assert_eq!(recovery_mode, 0o600);
    }

    #[test]
    fn metadata_copy_failure_is_reported_and_leaves_the_saved_project_intact() {
        let directory = TestDir::new();
        let target = directory.0.join("metadata.hex");
        let previous = project(48_000);
        let replacement = project(44_100);
        save_new(&target, &previous).expect("initial project");
        let (_, token) = load_with_token(&target).expect("token");
        let outcome = replace_with_hooks(
            &target,
            &token,
            &replacement,
            |_| Ok(()),
            |_| Ok(()),
            || Ok(()),
            |source, staging| {
                assert_eq!(source, target);
                assert_ne!(staging, target);
                vec![MetadataWarning {
                    attribute: Some("injected".to_owned()),
                    operation: "write a file attribute",
                    source: io::Error::other("injected metadata failure"),
                }]
            },
        )
        .expect("save succeeds despite metadata failure");
        assert!(outcome.warning.is_none());
        assert_eq!(outcome.metadata_warnings.len(), 1);
        assert_eq!(load(&target).expect("replacement saved"), replacement);
        outcome.token.check_unchanged(&target).expect("new token");
        assert_eq!(load_recovery(&target).expect("recovery").project, previous);
        assert_eq!(fs::read_dir(&directory.0).expect("list files").count(), 2);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn saved_over_project_keeps_finder_tags_and_mode() {
        use std::os::unix::fs::PermissionsExt;

        const TAGS: &str = "com.apple.metadata:_kMDItemUserTags";
        let directory = TestDir::new();
        let target = directory.0.join("tagged.hex");
        save_new(&target, &project(48_000)).expect("initial project");
        fs::set_permissions(&target, Permissions::from_mode(0o640)).expect("set mode");
        rustix::fs::lsetxattr(&target, TAGS, b"tag", rustix::fs::XattrFlags::empty())
            .expect("tag project");
        let (_, token) = load_with_token(&target).expect("token");

        let outcome = replace_existing(&target, &token, &project(44_100)).expect("replace");
        assert!(
            outcome.metadata_warnings.is_empty(),
            "{:?}",
            outcome.metadata_warnings
        );
        let mut value = [0u8; 16];
        let length = rustix::fs::lgetxattr(&target, TAGS, &mut value[..]).expect("tag kept");
        assert_eq!(&value[..length], b"tag");
        let mode = fs::metadata(&target)
            .expect("metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o640);
    }

    #[test]
    fn existing_project_replacement_performs_single_full_read_with_recovery_sidecar() {
        let directory = TestDir::new();
        let target = directory.0.join("single-read.hex");
        let first = project(48_000);
        let second = project(44_100);
        let third = project(96_000);
        save_new(&target, &first).expect("initial save");
        let (_, first_token) = load_with_token(&target).expect("first token");
        let second_outcome = replace_existing(&target, &first_token, &second)
            .expect("first replace creates sidecar");

        // Second replacement has both an existing target AND an existing owned
        // recovery sidecar. It must verify in 1 full read of target (down from 5).
        REPLACEMENT_FULL_READS.with(|count| count.set(0));
        let third_outcome =
            replace_existing(&target, &second_outcome.token, &third).expect("second replace");
        let full_reads = REPLACEMENT_FULL_READS.with(|count| count.get());
        assert_eq!(
            full_reads, 1,
            "existing-project save with recovery sidecar must perform 1 full read, got {full_reads}"
        );
        assert_eq!(load(&target).expect("latest project"), third);
        assert_eq!(load_recovery(&target).expect("recovery").project, second);
        third_outcome.token.check_unchanged(&target).unwrap();
    }
}

#[test]
fn journal_generation_fits_without_reallocating_the_envelope() {
    let payload = vec![42; 131_073];
    let mut bytes = encode_envelope("song.hex", &payload).unwrap();
    let (name, body) = parse_envelope(&bytes).unwrap();
    assert_eq!(name, "song.hex");
    assert_eq!(body, payload);
    let capacity = bytes.capacity();
    bytes.extend_from_slice(&42_u64.to_le_bytes());
    assert_eq!(capacity, bytes.capacity());
}

#[test]
fn recovered_token_shares_the_exact_document_suffix() {
    let project = Project::new(48_000).unwrap();
    let original = encode(&project).unwrap();
    let envelope = encode_envelope("song.hex", &original)
        .unwrap()
        .into_boxed_slice();
    let ptr = parse_envelope(&envelope).unwrap().1.as_ptr();
    let (decoded, token) = decode_envelope(envelope, "song.hex").unwrap();
    assert_eq!(decoded, project);
    assert_eq!(token.bytes().as_ptr(), ptr);
    assert_eq!(token.bytes(), original);
    assert!(!token.requires_schema_upgrade_for(&decoded));
}
