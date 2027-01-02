//! Small, independent recovery records for the PCM saved by each writer.
//! Alternating slots keep the last intact checkpoint across a torn update.
//! Only a worker opens, validates, copies or retires these files.
use super::{FRAME_BYTES, HEADER, MAX_FRAMES, Source, write_header, write_open_header};
use crate::sample_recording::console;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const MAGIC: &[u8; 8] = b"HEXTAKE1";
const SIZE: usize = 80;
pub(super) const RECEIPT_BYTES: u64 = (SIZE * 2) as u64;
const UNKNOWN: u64 = u64::MAX;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InterruptedTake {
    pub path: PathBuf,
    pub track: Option<u64>,
    pub scene: Option<u64>,
    pub anchor: Option<u64>,
    pub source_offset: u64,
    pub rate: u32,
    pub frames: u64,
    pub external: bool,
    checksum: u32,
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "incomplete recording could not be verified",
    )
}

impl InterruptedTake {
    fn record(&self) -> [u8; SIZE] {
        let mut bytes = [0; SIZE];
        bytes[..8].copy_from_slice(MAGIC);
        for (out, value) in bytes[8..64].chunks_exact_mut(8).zip([
            self.track.unwrap_or(UNKNOWN),
            self.scene.unwrap_or(UNKNOWN),
            self.anchor.unwrap_or(UNKNOWN),
            self.source_offset,
            self.frames,
            u64::from(self.rate),
            u64::from(self.external),
        ]) {
            out.copy_from_slice(&value.to_le_bytes());
        }
        bytes[64..68].copy_from_slice(&self.checksum.to_le_bytes());
        let hash = crc32fast::hash(&bytes[..76]);
        bytes[76..].copy_from_slice(&hash.to_le_bytes());
        bytes
    }

    fn decode(path: &Path, bytes: &[u8]) -> Option<Self> {
        if &bytes[..8] != MAGIC || crc32fast::hash(&bytes[..76]).to_le_bytes() != bytes[76..] {
            return None;
        }
        let number = |pos| u64::from_le_bytes(bytes[pos..pos + 8].try_into().expect("fixed field"));
        let known = |n| (n != UNKNOWN).then_some(n);
        let value = Self {
            path: path.to_owned(),
            track: known(number(8)),
            scene: known(number(16)),
            anchor: known(number(24)),
            source_offset: number(32),
            frames: number(40),
            rate: u32::try_from(number(48)).ok()?,
            external: number(56) == 1,
            checksum: u32::from_le_bytes(bytes[64..68].try_into().ok()?),
        };
        (value.frames > value.source_offset
            && value.frames <= MAX_FRAMES
            && hex_lattice_contract::is_supported_device_sample_rate(value.rate)
            && value.record() == bytes)
            .then_some(value)
    }

    fn copy_checked(&self, destination: &mut impl Write) -> io::Result<()> {
        let mut file = regular(&self.path)?;
        let mut header = [0; HEADER as usize];
        file.read_exact(&mut header)?;
        let mut layout = Vec::with_capacity(HEADER as usize);
        write_open_header(&mut layout, self.rate)?;
        // Interrupted close may have updated either length field already.
        if header[..4] != layout[..4]
            || header[8..40] != layout[8..40]
            || file.metadata()?.len() < HEADER + self.frames * FRAME_BYTES
        {
            return Err(invalid());
        }
        let mut left = self.frames * FRAME_BYTES;
        let mut hash = crc32fast::Hasher::new();
        let mut buffer = [0; 8192];
        while left > 0 {
            let count = left.min(buffer.len() as u64) as usize;
            let block = &mut buffer[..count];
            file.read_exact(block)?;
            if block
                .chunks_exact(4)
                .any(|s| !f32::from_le_bytes(s.try_into().expect("float")).is_finite())
            {
                return Err(invalid());
            }
            hash.update(block);
            destination.write_all(block)?;
            left -= count as u64;
        }
        if hash.finalize() != self.checksum {
            return Err(invalid());
        }
        Ok(())
    }

    /// Retire the warning only after an independent, synced copy exists.
    pub fn save_copy(&self, destination: &Path) -> io::Result<()> {
        self.recover_to(destination)?;
        clear(&self.path)
    }

    /// The original stays untouched, including a partial packet or stale header.
    pub fn recover_to(&self, destination: &Path) -> io::Result<()> {
        if inspect(&self.path.with_extension("hextake"))? != *self {
            return Err(invalid());
        }
        let mut out = File::create_new(destination)?;
        let result = write_header(&mut out, self.rate, self.frames)
            .and_then(|_| self.copy_checked(&mut out))
            .and_then(|_| out.sync_all());
        drop(out);
        if result.is_err() {
            let _ = std::fs::remove_file(destination);
        }
        result
    }
}

fn regular(path: &Path) -> io::Result<File> {
    if !path.symlink_metadata()?.is_file() {
        return Err(invalid());
    }
    File::open(path)
}

/// The project stores interface WAVs directly and each routed take or
/// scene in its own directory. Do not follow links or walk a media library.
pub fn discover(root: &Path) -> Vec<InterruptedTake> {
    fn scan(dir: &Path, nested: bool, found: &mut Vec<InterruptedTake>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_file() {
                if entry.path().extension().is_some_and(|ext| ext == "hextake")
                    && let Ok(take) = inspect(&entry.path())
                {
                    found.push(take);
                }
            } else if kind.is_dir() && !nested {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name.starts_with("track-take-") || name.starts_with("scene-take-") {
                    scan(&entry.path(), true, found);
                }
            }
        }
    }
    let mut found = Vec::new();
    if root.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
        scan(root, false, &mut found);
    }
    found.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    found
}

pub fn inspect(record: &Path) -> io::Result<InterruptedTake> {
    if record.extension().is_none_or(|s| s != "hextake") {
        return Err(invalid());
    }
    let mut slots = [0; SIZE * 2];
    let mut manifest = regular(record)?;
    manifest.try_lock_shared().map_err(io::Error::from)?;
    manifest.read_exact(&mut slots)?;
    let source = record.with_extension("wav");
    let latest = slots
        .chunks_exact(SIZE)
        .filter_map(|s| InterruptedTake::decode(&source, s))
        .max_by_key(|r| r.frames)
        .ok_or_else(invalid)?;
    latest.copy_checked(&mut io::sink())?;
    Ok(latest)
}

pub(crate) struct TakeFile {
    pub(crate) wav: File,
    log: File,
    info: InterruptedTake,
    take: Option<Arc<console::Take>>,
    hash: crc32fast::Hasher,
    saved: u64,
    slot: u64,
    cursor: u64,
}

impl TakeFile {
    pub(crate) fn new(
        mut wav: File,
        path: &Path,
        rate: u32,
        source: Option<Source>,
        take: Option<&Arc<console::Take>>,
        offset: u64,
    ) -> io::Result<Self> {
        let cursor = wav.stream_position()?;
        let mut log = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(path.with_extension("hextake"))?;
        log.try_lock().map_err(io::Error::from)?;
        log.write_all(&[0; SIZE * 2])?;
        let track = match source {
            Some(Source::Track(id)) => Some(id),
            _ => take.map(|t| t.scene_track()),
        };
        Ok(Self {
            wav,
            log,
            info: InterruptedTake {
                path: path.to_owned(),
                track,
                scene: take.map(|t| t.recorded_scene()),
                external: source.is_none(),
                anchor: None,
                source_offset: offset,
                rate,
                frames: 0,
                checksum: 0,
            },
            take: take.cloned(),
            hash: crc32fast::Hasher::new(),
            saved: 0,
            slot: 0,
            cursor,
        })
    }

    pub(crate) fn interface(&mut self, track: u64, anchor: Option<u64>) {
        self.info.track = Some(track);
        self.info.anchor = anchor;
    }

    pub(super) fn timeline(&mut self, start: Option<u64>) {
        if self.info.frames == 0 && self.info.scene.is_none() {
            self.info.anchor = start;
        }
    }

    fn checkpoint(&mut self) -> io::Result<()> {
        if self.info.frames == 0 {
            return Ok(());
        }
        if let Some(take) = &self.take {
            self.info.anchor = take.punch().map(|(frame, _)| frame);
        }
        self.info.checksum = self.hash.clone().finalize();
        self.log.seek(SeekFrom::Start(self.slot * SIZE as u64))?;
        self.log.write_all(&self.info.record())?;
        self.saved = self.info.frames;
        self.slot ^= 1;
        Ok(())
    }

    pub(crate) fn finish_data(&mut self, frames: u64) -> io::Result<()> {
        if frames < self.info.frames {
            // A sibling failed after this lane's write. Keep only the common
            // confirmed extent, even if the following header rewrite fails.
            self.hash = crc32fast::Hasher::new();
            let mut wav = File::open(&self.info.path)?;
            wav.seek(SeekFrom::Start(HEADER))?;
            let mut left = frames * FRAME_BYTES;
            let mut buffer = [0; 8192];
            while left != 0 {
                let read = left.min(buffer.len() as u64) as usize;
                wav.read_exact(&mut buffer[..read])?;
                self.hash.update(&buffer[..read]);
                left -= read as u64;
            }
            self.info.frames = frames;
            self.checkpoint()?;
        }
        self.checkpoint()?;
        self.log.sync_data()
    }
}

impl Drop for TakeFile {
    fn drop(&mut self) {
        if self.saved == 0 {
            let _ = clear(&self.info.path);
        }
    }
}

impl Write for TakeFile {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.write_all(bytes)?;
        Ok(bytes.len())
    }
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.wav.write_all(bytes)?;
        let skip = HEADER.saturating_sub(self.cursor).min(bytes.len() as u64);
        self.cursor += bytes.len() as u64;
        let pcm = &bytes[skip as usize..];
        if !pcm.is_empty() {
            if !(pcm.len() as u64).is_multiple_of(FRAME_BYTES) {
                return Err(invalid());
            }
            self.hash.update(pcm);
            self.info.frames += pcm.len() as u64 / FRAME_BYTES;
            if self.saved == 0 || self.info.frames - self.saved >= u64::from(self.info.rate / 4) {
                self.checkpoint()?;
            }
        }
        Ok(())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.wav.flush()
    }
}
impl Seek for TakeFile {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.cursor = self.wav.seek(position)?;
        Ok(self.cursor)
    }
}

pub(crate) fn clear(wav: &Path) -> io::Result<()> {
    match std::fs::remove_file(wav.with_extension("hextake")) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// Simulate losing a linear input after its first checkpoint.
#[cfg(any(test, feature = "worker-test-support"))]
pub fn interrupt_fixture(path: &Path, track: u64) -> io::Result<()> {
    let mut file = TakeFile::new(File::create_new(path)?, path, 48_000, None, None, 0)?;
    file.interface(track, Some(580));
    write_open_header(&mut file, 48_000)?;
    file.write_all(&[0; 512])?;
    assert!(inspect(&path.with_extension("hextake")).is_err());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn discovery_excludes_active_and_unrelated_files_and_preserves_a_failed_save() {
        let temp = crate::test_temp::TestTempDir::uncreated("hex-take-discovery");
        let root = temp.path();
        let scene = root.join("scene-take-22");
        let other = root.join("media");
        std::fs::create_dir_all(&scene).unwrap();
        std::fs::create_dir(&other).unwrap();
        for (dir, id) in [(root, 7), (&scene, 8), (&other, 9)] {
            interrupt_fixture(&dir.join("input.wav"), id).unwrap();
        }
        let found = discover(root);
        assert_eq!(found.len(), 2);
        let first = &found[0];
        assert_eq!(
            (first.track, first.anchor, first.frames, first.external),
            (Some(7), Some(580), 64, true)
        );
        assert_eq!(found[1].track, Some(8));
        assert!(first.save_copy(&found[1].path).is_err());
        assert_eq!(discover(root), found);
        first.save_copy(&root.join("incomplete.wav")).unwrap();
        assert_eq!(discover(root), found[1..]);
        assert!(first.path.is_file());
    }

    #[test]
    fn interruption_and_torn_metadata_keep_only_verified_audio() {
        let temp = crate::test_temp::TestTempDir::uncreated("hex-take-reopen");
        std::fs::create_dir(temp.path()).unwrap();
        let path = temp.path().join("track-19.wav");
        let mut wav = File::create_new(&path).unwrap();
        write_open_header(&mut wav, 48000).unwrap();
        let mut file = TakeFile::new(wav, &path, 48000, Some(Source::Track(19)), None, 2).unwrap();
        file.timeline(Some(64000));
        file.write_all(&[0; 512]).unwrap();
        file.write_all(&[0; 96_000]).unwrap();
        // Simulate power loss halfway through one record and one PCM frame.
        file.log.seek(SeekFrom::Start(SIZE as u64 + 36)).unwrap();
        file.log.write_all(&[0xFF; 6]).unwrap();
        file.wav.write_all(&[0x22; 3]).unwrap();
        drop(file);
        let receipt = path.with_extension("hextake");
        let found = inspect(&receipt).unwrap();
        assert_eq!(found.track, Some(19));
        assert_eq!(
            (found.anchor, found.source_offset, found.frames),
            (Some(64000), 2, 64)
        );
        let copy = temp.path().join("incomplete.wav");
        found.recover_to(&copy).unwrap();
        assert_eq!(copy.metadata().unwrap().len(), HEADER + 64 * 8);
        let mut damaged = OpenOptions::new().write(true).open(&path).unwrap();
        damaged.seek(SeekFrom::Start(HEADER + 11)).unwrap();
        damaged.write_all(&[1]).unwrap();
        assert!(inspect(&receipt).is_err());
        let retry = temp.path().join("retry.wav");
        assert!(found.recover_to(&retry).is_err());
        assert!(!retry.exists());
    }
}
