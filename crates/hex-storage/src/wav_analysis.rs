//! Optional adjacent WAV analysis. A sidecar is portable display metadata,
//! never proof of a source fingerprint on its own. Only bytes previously
//! published by this installation for the same file observation are accepted.
//! Readers and writers are control workers. Misses and write failures are
//! disposable and never prevent importing the original.
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, Write},
    path::{Path, PathBuf},
};

const MAGIC: &[u8; 8] = b"HEXWAV01";
const MAX_BYTES: usize = 32 * 1024 * 1024 + 64 * 1024;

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

fn adjacent(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".hex-analysis");
    PathBuf::from(name)
}

// Direct-mapped receipt slots bound retained metadata independently of the
// number of WAVs ever imported. A collision simply requires re-analysis.
fn receipt(dir: &Path, stamp: &[u8]) -> PathBuf {
    let hash = Sha256::digest(stamp);
    dir.join(format!("receipt-{:02x}{:01x}", hash[0], hash[1] >> 4))
}

fn regular(path: &Path, max: usize) -> io::Result<File> {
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
    Ok(file)
}

pub fn load(dir: &Path, source: &Path, stamp: &[u8], limit: usize) -> Option<Vec<u8>> {
    let mut expected = [0; 32];
    regular(&receipt(dir, stamp), 32)
        .ok()?
        .read_exact(&mut expected)
        .ok()?;
    let limit = limit.min(MAX_BYTES).checked_add(MAGIC.len())?;
    let file = regular(&adjacent(source), limit).ok()?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(usize::try_from(file.metadata().ok()?.len()).ok()?)
        .ok()?;
    file.take(limit as u64 + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() > limit || !bytes.starts_with(MAGIC) {
        return None;
    }
    let mut h = Sha256::new();
    h.update(stamp);
    h.update(&bytes);
    if h.finalize()[..] != expected {
        return None;
    }
    bytes.drain(..MAGIC.len());
    Some(bytes)
}

pub fn publish(dir: &Path, source: &Path, stamp: &[u8], bytes: &[u8]) -> io::Result<()> {
    if bytes.len() > MAX_BYTES {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let path = adjacent(source);
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(dir)?;
    let mut side = tempfile::NamedTempFile::new_in(parent)?;
    side.write_all(MAGIC)?;
    side.write_all(bytes)?;
    side.flush()?;
    match side.persist_noclobber(&path) {
        Ok(_) => {}
        Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => {
            replace_known_analysis(&path, bytes)?;
        }
        Err(e) => return Err(e.error),
    }
    let mut h = Sha256::new();
    h.update(stamp);
    h.update(MAGIC);
    h.update(bytes);
    let mut seal = tempfile::NamedTempFile::new_in(dir)?;
    seal.write_all(&h.finalize())?;
    seal.persist(receipt(dir, stamp)).map_err(|e| e.error)?;
    Ok(())
}

// Update only the same open, singly linked regular file whose signature was
// checked. A concurrent rename must never clobber the replacement at this path.
// A crash during an update results in a checksum miss on the next import.
#[cfg(unix)]
fn replace_known_analysis(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)?;
    file.try_lock().map_err(io::Error::from)?;
    let info = file.metadata()?;
    if !info.is_file() || info.nlink() != 1 || info.len() > (MAX_BYTES + MAGIC.len()) as u64 {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    let mut prefix = [0; 8];
    file.read_exact(&mut prefix)?;
    if &prefix != MAGIC {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    file.write_all(bytes)?;
    let length = file.stream_position()?;
    file.set_len(length)?;
    file.flush()
}

#[cfg(not(unix))]
fn replace_known_analysis(_path: &Path, _bytes: &[u8]) -> io::Result<()> {
    Err(io::ErrorKind::AlreadyExists.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_unchanged_locally_recorded_analysis_is_reused_and_foreign_files_survive() {
        let d = tempfile::tempdir().unwrap();
        let wav = d.path().join("kick.wav");
        let private = d.path().join("local");
        fs::write(&wav, b"original").unwrap();
        publish(&private, &wav, b"inode-and-time", b"peaks").unwrap();
        assert_eq!(
            load(&private, &wav, b"inode-and-time", 10).unwrap(),
            b"peaks"
        );
        assert!(load(&private, &wav, b"other", 10).is_none());
        assert!(load(&private, &wav, b"inode-and-time", 3).is_none());
        #[cfg(unix)]
        {
            publish(&private, &wav, b"other", b"x").unwrap();
            assert_eq!(load(&private, &wav, b"other", 1).unwrap(), b"x");
            let alias = d.path().join("unrelated");
            fs::hard_link(adjacent(&wav), &alias).unwrap();
            assert!(publish(&private, &wav, b"other", b"cannot mutate aliases").is_err());
            assert_eq!(fs::read(&alias).unwrap(), b"HEXWAV01x");
            fs::remove_file(alias).unwrap();
        }
        fs::write(adjacent(&wav), b"somebody else's file").unwrap();
        assert!(load(&private, &wav, b"inode-and-time", 100).is_none());
        assert!(publish(&private, &wav, b"other", b"new").is_err());
        assert_eq!(fs::read(adjacent(&wav)).unwrap(), b"somebody else's file");
        assert_eq!(fs::read(wav).unwrap(), b"original");
    }
}
