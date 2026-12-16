//! Optional adjacent WAV analysis. A sidecar is portable display metadata,
//! never proof of a source fingerprint on its own. Only bytes previously
//! published by this installation for the same file observation are accepted.
//! Readers and writers are control workers. Misses and write failures are
//! disposable and never prevent importing the original.
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

const MAGIC: &[u8; 8] = b"HEXWAV01";
const RECEIPT_DOMAIN: &[u8] = b"hex-wav-receipt-v2\0";
const READ_BLOCK_BYTES: usize = 256 * 1024;
const MAX_BYTES: usize = 32 * 1024 * 1024 + 2 * 1024 * 1024;

fn receipt_id(volume: &[u8; 32], stamp: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(RECEIPT_DOMAIN);
    h.update(volume);
    h.update(stamp);
    h.finalize().into()
}

fn content_hasher(volume: &[u8; 32], stamp: &[u8]) -> Sha256 {
    let mut h = Sha256::new();
    h.update(RECEIPT_DOMAIN);
    h.update(volume);
    h.update(stamp);
    h.update(MAGIC);
    h
}

pub fn cache_directory() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    #[cfg(target_os = "macos")]
    let path = PathBuf::from(home).join("Library/Caches/hex/wav-analysis-v1");
    #[cfg(not(target_os = "macos"))]
    let path = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(home).join(".cache"))
        .join("hex/wav-analysis-v1");
    Some(path)
}

/// APFS supplies inode identity and high-resolution change time. On any
/// other volume, recheck every source page before trusting derived audio:
/// network and removable filesystems can preserve coarse metadata across edits.
pub fn permits_metadata_reuse(path: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        rustix::fs::statfs(path).is_ok_and(|stat| {
            stat.f_fstypename
                .iter()
                .take_while(|&&c| c != 0)
                .map(|&c| c as u8)
                .eq(b"apfs".iter().copied())
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        false
    }
}

fn adjacent(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".hex-analysis");
    PathBuf::from(name)
}

// Probe the original four lanes first so existing receipts remain usable.
// Independent overflow buckets spread stems that collide in the primary table
// across 16,384 additional slots. At most eight probes and 20,480 files total.
const RECEIPT_LANES: usize = 4;

fn receipts<'a>(dir: &'a Path, id: &[u8; 32]) -> impl Iterator<Item = PathBuf> + 'a {
    let bucket = u16::from_be_bytes([id[0], id[1]]) >> 6;
    let overflow = u16::from_be_bytes([id[3], id[4]]) >> 4;
    (0..RECEIPT_LANES)
        .map(move |lane| dir.join(format!("receipt-{bucket:03x}-{lane}")))
        .chain(
            (0..RECEIPT_LANES)
                .map(move |lane| dir.join(format!("receipt-overflow-{overflow:03x}-{lane}"))),
        )
}

fn stored_receipt(path: &Path) -> Option<[u8; 64]> {
    let mut record = [0; 64];
    let (mut file, _) = regular(path, record.len()).ok()?;
    file.read_exact(&mut record).ok()?;
    Some(record)
}

fn regular(path: &Path, max: usize) -> io::Result<(File, usize)> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > max as u64 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok((file, meta.len() as usize))
}

/// Read and authenticate a bounded packet, checking cancellation between disk reads.
pub fn load(
    dir: &Path,
    source: &Path,
    stamp: &[u8],
    limit: usize,
    mut cancel: impl FnMut() -> bool,
) -> Option<Vec<u8>> {
    if cancel() {
        return None;
    }
    let volume = crate::volume_identity::for_path(source).ok()?;
    let id = receipt_id(&volume, stamp);
    let record = receipts(dir, &id).find_map(|p| stored_receipt(&p).filter(|r| r[..32] == id))?;
    let limit = limit.min(MAX_BYTES).checked_add(MAGIC.len())?;
    let (mut file, size) = regular(&adjacent(source), limit).ok()?;
    let payload_len = size.checked_sub(MAGIC.len())?;
    let mut prefix = [0; MAGIC.len()];
    file.read_exact(&mut prefix).ok()?;
    if &prefix != MAGIC {
        return None;
    }
    // Allocate from the bounded size observed on the open file. If it changes
    // length during the read, reject the cache without growing the buffer.
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(payload_len).ok()?;
    let mut h = content_hasher(&volume, stamp);
    while bytes.len() < payload_len {
        if cancel() {
            return None;
        }
        let start = bytes.len();
        let end = (start + READ_BLOCK_BYTES).min(payload_len);
        bytes.resize(end, 0);
        let chunk = &mut bytes[start..];
        file.read_exact(chunk).ok()?;
        h.update(chunk);
    }
    if crate::files::retry_eintr_io(|| file.read(&mut [0])).ok()? != 0 || cancel() {
        return None;
    }
    if h.finalize()[..] != record[32..] {
        return None;
    }
    Some(bytes)
}

pub fn publish(dir: &Path, source: &Path, stamp: &[u8], bytes: &[u8]) -> io::Result<()> {
    if bytes.len() > MAX_BYTES {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let volume = crate::volume_identity::for_path(source)?;
    let path = adjacent(source);
    fs::create_dir_all(dir)?;
    // Keep ownership of this sidecar until its matching receipt is installed.
    let _publication = publish_sidecar(&path, bytes)?;
    let mut h = content_hasher(&volume, stamp);
    h.update(bytes);
    let mut seal = tempfile::NamedTempFile::new_in(dir)?;
    let id = receipt_id(&volume, stamp);
    seal.write_all(&id)?;
    seal.write_all(&h.finalize())?;
    let mut vacancies = Vec::new();
    let mut matched = None;
    for slot in receipts(dir, &id) {
        match stored_receipt(&slot) {
            Some(r) if r[..32] == id => {
                matched = Some(slot);
                break;
            }
            None => vacancies.push(slot),
            _ => {}
        }
    }
    if matched.is_none() {
        for slot in vacancies {
            // Another publisher can claim the same empty slot after our scan.
            match seal.persist_noclobber(&slot) {
                Ok(_) => return Ok(()),
                Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => seal = e.file,
                Err(e) => return Err(e.error),
            }
            // Refresh our own receipt or repair an unreadable slot. Leave
            // another valid stamp in place and try the next vacancy.
            if stored_receipt(&slot).is_none_or(|r| r[..32] == id) {
                matched = Some(slot);
                break;
            }
        }
    }
    let slot = matched
        .or_else(|| receipts(dir, &id).nth(usize::from(id[2]) % (2 * RECEIPT_LANES)))
        .ok_or(io::ErrorKind::InvalidData)?;
    seal.persist(slot).map_err(|e| e.error)?;
    Ok(())
}

// Keep the published file open through receipt publication on every platform.
#[cfg(not(unix))]
type SidecarLockGuard = File;

#[cfg(unix)]
struct SidecarLockGuard(File);

#[cfg(unix)]
impl Drop for SidecarLockGuard {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

fn publish_sidecar(path: &Path, bytes: &[u8]) -> io::Result<SidecarLockGuard> {
    // A cold import can skip opening a missing sidecar for update. The open
    // descriptor in replace_known_analysis validates any file we change.
    #[cfg(unix)]
    match fs::symlink_metadata(path).and_then(|_| replace_known_analysis(path, bytes)) {
        Ok(guard) => return Ok(guard),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let mut side = tempfile::NamedTempFile::new_in(parent)?;
    side.write_all(MAGIC)?;
    side.write_all(bytes)?;
    side.flush()?;
    #[cfg(unix)]
    if let Err(error) = side.as_file().try_lock().map_err(io::Error::from)
        && error.kind() != io::ErrorKind::Unsupported
    {
        return Err(error);
    }
    // A volume without locks supports initial publication only: the existing
    // sidecar update below requires a successful descriptor lock.
    match side.persist_noclobber(path) {
        #[cfg(unix)]
        Ok(file) => Ok(SidecarLockGuard(file)),
        #[cfg(not(unix))]
        Ok(file) => Ok(file),
        Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => {
            replace_known_analysis(path, bytes)
        }
        Err(e) => Err(e.error),
    }
}

// Update only the same open, singly linked regular file whose signature was
// checked. A concurrent rename must never clobber the replacement at this path.
// A crash during an update results in a checksum miss on the next import.
#[cfg(unix)]
fn replace_known_analysis(path: &Path, bytes: &[u8]) -> io::Result<SidecarLockGuard> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)?;
    file.try_lock().map_err(io::Error::from)?;
    let mut guard = SidecarLockGuard(file);
    let info = guard.0.metadata()?;
    if !info.is_file() || info.nlink() != 1 || info.len() > (MAX_BYTES + MAGIC.len()) as u64 {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    let mut prefix = [0; 8];
    guard.0.read_exact(&mut prefix)?;
    if &prefix != MAGIC {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    guard.0.write_all(bytes)?;
    guard.0.set_len((MAGIC.len() + bytes.len()) as u64)?;
    guard.0.flush()?;
    Ok(guard)
}

#[cfg(not(unix))]
fn replace_known_analysis(_path: &Path, _bytes: &[u8]) -> io::Result<SidecarLockGuard> {
    Err(io::ErrorKind::AlreadyExists.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    #[test]
    fn publisher_keeps_exclusive_sidecar_access_until_the_receipt_handoff() {
        for existing in [false, true] {
            let d = tempfile::tempdir().unwrap();
            let wav = d.path().join("source.wav");
            let private = d.path().join("receipts");
            let stamp = b"same source at different project rates";
            if existing {
                publish(&private, &wav, stamp, b"old peaks").unwrap();
            }
            let publisher = publish_sidecar(&adjacent(&wav), b"first rate").unwrap();
            let competing = publish(&private, &wav, stamp, b"second rate");
            assert!(matches!(competing, Err(e) if e.kind() == io::ErrorKind::WouldBlock));
            assert_eq!(fs::read(adjacent(&wav)).unwrap(), b"HEXWAV01first rate");
            drop(publisher);
            publish(&private, &wav, stamp, b"second rate").unwrap();
            assert_eq!(
                load(&private, &wav, stamp, 16, || false).as_deref(),
                Some(&b"second rate"[..])
            );
        }
    }

    #[test]
    fn cancelled_multiblock_analysis_can_be_reopened_with_its_exact_bytes() {
        let d = tempfile::tempdir().unwrap();
        let private = d.path().join("receipts");
        let source = d.path().join("source.wav");
        let mut bytes = vec![3; 2 * READ_BLOCK_BYTES + 1];
        *bytes.last_mut().unwrap() = 7;
        publish(&private, &source, b"source", &bytes).unwrap();
        let mut polls = 0;
        let interrupted = load(&private, &source, b"source", bytes.len(), || {
            polls += 1;
            polls == 3
        });
        assert!(
            interrupted.is_none(),
            "read the entire obsolete analysis packet"
        );
        assert_eq!(
            load(&private, &source, b"source", bytes.len(), || false).as_deref(),
            Some(bytes.as_slice())
        );
    }

    #[test]
    fn exact_payload_limit_excludes_the_signature_and_rejects_trailing_or_missing_bytes() {
        let temp = tempfile::tempdir().unwrap();
        let private = temp.path().join("receipts");
        let source = temp.path().join("source.wav");
        fs::write(&source, b"original").unwrap();
        for payload in [&b""[..], &b"sixteen-byte-wav"[..]] {
            let stamp = payload;
            publish(&private, &source, stamp, payload).unwrap();
            assert_eq!(
                load(&private, &source, stamp, payload.len(), || false).as_deref(),
                Some(payload)
            );
            if !payload.is_empty() {
                assert!(load(&private, &source, stamp, payload.len() - 1, || false).is_none());
            }
            let side = adjacent(&source);
            let mut packet = fs::read(&side).unwrap();
            packet.push(0);
            fs::write(&side, &packet).unwrap();
            assert!(load(&private, &source, stamp, payload.len() + 1, || false).is_none());
            packet.truncate(MAGIC.len() - 1);
            fs::write(&side, &packet).unwrap();
            assert!(load(&private, &source, stamp, payload.len(), || false).is_none());
            fs::remove_file(side).unwrap();
        }
    }

    #[test]
    fn colliding_stems_reopen_together() {
        let d = tempfile::tempdir().unwrap();
        let private = d.path().join("receipts");
        let volume = crate::volume_identity::for_path(d.path()).unwrap();
        let mut buckets = std::collections::BTreeMap::<u16, Vec<u32>>::new();
        let stamps = (0..16384u32)
            .find_map(|stamp| {
                let hash = receipt_id(&volume, &stamp.to_le_bytes());
                let slot = u16::from_be_bytes([hash[0], hash[1]]) >> 6;
                let hits = buckets.entry(slot).or_default();
                hits.push(stamp);
                (hits.len() == 8).then(|| hits.clone())
            })
            .unwrap();
        let start = std::sync::Barrier::new(stamps.len());
        std::thread::scope(|threads| {
            for stamp in &stamps {
                let wav = d.path().join(format!("{stamp}.wav"));
                let (start, private) = (&start, &private);
                threads.spawn(move || {
                    start.wait();
                    publish(private, &wav, &stamp.to_le_bytes(), &stamp.to_le_bytes()).unwrap();
                });
            }
        });
        for stamp in stamps {
            let wav = d.path().join(format!("{stamp}.wav"));
            assert_eq!(
                load(&private, &wav, &stamp.to_le_bytes(), 4, || false).unwrap(),
                stamp.to_le_bytes()
            );
        }
    }

    #[test]
    fn full_bucket_replaces_one_lane_and_reuses_it_after_receipt_damage() {
        let d = tempfile::tempdir().unwrap();
        let private = d.path().join("receipts");
        fs::create_dir(&private).unwrap();
        let stamp = b"new source";
        let volume = crate::volume_identity::for_path(d.path()).unwrap();
        let id = receipt_id(&volume, stamp);
        for (i, slot) in receipts(&private, &id).enumerate() {
            fs::write(slot, [i as u8; 64]).unwrap();
        }
        let wav = d.path().join("source.wav");
        publish(&private, &wav, stamp, b"peaks").unwrap();
        assert_eq!(
            load(&private, &wav, stamp, 5, || false).as_deref(),
            Some(&b"peaks"[..])
        );
        let mut replacements = 0;
        for (i, slot) in receipts(&private, &id).enumerate() {
            let record = stored_receipt(&slot).unwrap();
            if record[..32] == id {
                replacements += 1;
                fs::write(slot, b"partial").unwrap();
            } else {
                assert_eq!(record, [i as u8; 64]);
            }
        }
        assert_eq!(replacements, 1);
        assert!(load(&private, &wav, stamp, 5, || false).is_none());
        let again = d.path().join("again.wav");
        publish(&private, &again, stamp, b"fresh").unwrap();
        assert_eq!(
            load(&private, &again, stamp, 5, || false).as_deref(),
            Some(&b"fresh"[..])
        );
        assert_eq!(fs::read_dir(private).unwrap().count(), 2 * RECEIPT_LANES);
    }

    #[test]
    fn only_unchanged_locally_recorded_analysis_is_reused_and_foreign_files_survive() {
        let d = tempfile::tempdir().unwrap();
        let wav = d.path().join("kick.wav");
        let private = d.path().join("local");
        fs::write(&wav, b"original").unwrap();
        publish(&private, &wav, b"inode-and-time", b"peaks").unwrap();
        assert_eq!(
            load(&private, &wav, b"inode-and-time", 10, || false).unwrap(),
            b"peaks"
        );
        assert!(load(&private, &wav, b"other", 10, || false).is_none());
        assert!(load(&private, &wav, b"inode-and-time", 3, || false).is_none());
        #[cfg(unix)]
        {
            publish(&private, &wav, b"other", b"x").unwrap();
            assert_eq!(load(&private, &wav, b"other", 1, || false).unwrap(), b"x");
            let alias = d.path().join("unrelated");
            fs::hard_link(adjacent(&wav), &alias).unwrap();
            assert!(publish(&private, &wav, b"other", b"cannot mutate aliases").is_err());
            assert_eq!(fs::read(&alias).unwrap(), b"HEXWAV01x");
            fs::remove_file(alias).unwrap();
        }
        fs::write(adjacent(&wav), b"somebody else's file").unwrap();
        assert!(load(&private, &wav, b"inode-and-time", 100, || false).is_none());
        assert!(publish(&private, &wav, b"other", b"new").is_err());
        assert_eq!(fs::read(adjacent(&wav)).unwrap(), b"somebody else's file");
        assert_eq!(fs::read(wav).unwrap(), b"original");
    }

    #[test]
    fn receipt_id_separates_distinct_volumes_for_identical_file_stamps() {
        let stamp = b"identical-inode-len-mtime-ctime";
        let vol_a = [0x11; 32];
        let vol_b = [0x22; 32];
        assert_ne!(receipt_id(&vol_a, stamp), receipt_id(&vol_b, stamp));
        assert_eq!(receipt_id(&vol_a, stamp), receipt_id(&vol_a, stamp));
    }
}
