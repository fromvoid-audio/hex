//! Recovery sidecar envelope framing, temporary-file custody, and parent directory sync.
use super::*;

/// What occupies a project's recovery sidecar path.
pub(super) enum SidecarHeaderState {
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

/// Validate that a stored recovery basename is a single safe filename component
/// with no path separators, NUL bytes, control characters, or `.` / `..`.
pub(super) fn validate_stored_basename(name: &str) -> Result<(), StorageError> {
    if name.is_empty()
        || name.len() > MAX_COMPONENT_BYTES
        || name == "."
        || name == ".."
        || name
            .chars()
            .any(|c| matches!(c, '/' | '\\' | '\0') || c.is_control())
    {
        return Err(StorageError::Invalid(
            "recovery target name contains forbidden path characters",
        ));
    }
    Ok(())
}

/// Open a recovery sidecar without following symlinks or blocking on a FIFO,
/// verifying via post-open `fstat` that the opened descriptor is a regular file.
fn open_recovery_file_nofollow(path: &Path) -> Result<Option<(File, fs::Metadata)>, StorageError> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        #[cfg(unix)]
        Err(error) if error.raw_os_error() == Some(libc::ELOOP) => {
            return Err(StorageError::Invalid(
                "recovery sidecar is a symbolic link; refusing replacement. use save as to save \
                 under a new name",
            ));
        }
        Err(error) => return Err(error.into()),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(StorageError::Invalid(
            "recovery sidecar is not a regular file; refusing replacement",
        ));
    }
    Ok(Some((file, metadata)))
}

pub(super) fn inspect_recovery_header(
    path: &Path,
    basename: &str,
) -> Result<SidecarHeaderState, StorageError> {
    let Some((mut file, metadata)) = open_recovery_file_nofollow(path)? else {
        return Ok(SidecarHeaderState::Absent);
    };
    // Recognizing the framing and bound name is enough to own a
    // generation. Read only the fixed header + basename (<= 279 bytes)
    // and check the total file length against the header rather than
    // reading the full project payload on every save.
    let file_len = metadata.len();
    if file_len < RECOVERY_HEADER_BYTES as u64 {
        return Err(StorageError::Invalid("invalid recovery envelope length"));
    }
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
    validate_stored_basename(stored_basename)?;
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

pub(super) fn recheck_recovery_fast(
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
pub(super) fn set_aside_recovery(
    recovery: &Path,
    parent: &Path,
    stored_basename: &str,
) -> Result<(), StorageError> {
    validate_stored_basename(stored_basename)?;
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

pub(super) fn read_recovery_file(path: &Path) -> Result<Vec<u8>, StorageError> {
    let Some((file, metadata)) = open_recovery_file_nofollow(path)? else {
        return Err(io::Error::from(io::ErrorKind::NotFound).into());
    };
    let limit = crate::MAX_PROJECT_DOCUMENT_BYTES + 64 * 1024;
    if metadata.len() > limit as u64 {
        return Err(StorageError::Invalid(
            "recovery sidecar exceeds maximum document size",
        ));
    }
    let mut bytes = Vec::new();
    let expected = usize::try_from(metadata.len())
        .map_err(|_| StorageError::Invalid("recovery sidecar size overflow"))?;
    bytes
        .try_reserve_exact(expected)
        .map_err(|_| StorageError::Invalid("could not reserve recovery sidecar memory"))?;
    let mut reader = file.take(limit as u64 + 1);
    reader.read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(StorageError::Invalid(
            "recovery sidecar exceeds maximum document size",
        ));
    }
    Ok(bytes)
}

pub(super) fn envelope_header(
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

pub(super) fn decode_envelope(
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
    validate_stored_basename(basename)?;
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

pub(super) fn publish_recovery(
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

    #[test]
    fn inspect_and_set_aside_reject_path_traversal_basenames() {
        let dir = tempfile::tempdir().unwrap();
        let project_dir = dir.path().join("project_dir");
        fs::create_dir_all(&project_dir).unwrap();

        for bad in [
            "../escape",
            "sub/escape",
            "sub\\escape",
            "bad\0name",
            "bad\nname",
            ".",
            "..",
            "",
        ] {
            assert!(
                validate_stored_basename(bad).is_err(),
                "expected basename {bad:?} to be rejected"
            );
            let sidecar = project_dir.join(".song.hex.previous");
            if !bad.is_empty() {
                let bytes = encode_envelope(bad, b"payload").unwrap();
                fs::write(&sidecar, bytes).unwrap();
                let err = inspect_recovery_header(&sidecar, "song.hex")
                    .err()
                    .expect("traversal stored_basename must be rejected");
                assert!(
                    matches!(err, StorageError::Invalid(_)),
                    "expected Invalid for {bad:?}, got {err:?}"
                );
                let set_aside_err = set_aside_recovery(&sidecar, &project_dir, bad)
                    .expect_err("set_aside_recovery must refuse traversal basename");
                assert!(matches!(set_aside_err, StorageError::Invalid(_)));
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn inspect_and_read_recovery_refuse_symlinks_without_following() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real.previous");
        let bytes = encode_envelope("song.hex", b"payload").unwrap();
        fs::write(&real, &bytes).unwrap();
        let link = dir.path().join("link.previous");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        assert!(matches!(
            inspect_recovery_header(&link, "song.hex"),
            Err(StorageError::Invalid(_))
        ));
        assert!(matches!(
            read_recovery_file(&link),
            Err(StorageError::Invalid(_))
        ));
    }
}
