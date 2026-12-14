//! Binary wire codec and zero-copy streaming sinks for sample catalog persistence.

use super::*;

const COMPARE_CHUNK_BYTES: usize = 16 * 1024;
const WRITE_BUFFER_BYTES: usize = 64 * 1024;

pub(super) trait CatalogSink {
    fn write_bytes(&mut self, data: &[u8]) -> io::Result<()>;
}

#[derive(Default)]
pub(super) struct CountingSink {
    written: usize,
}

impl CatalogSink for CountingSink {
    fn write_bytes(&mut self, data: &[u8]) -> io::Result<()> {
        self.written = self.written.saturating_add(data.len());
        if self.written > MAX_CATALOG_BYTES {
            return Err(invalid());
        }
        Ok(())
    }
}

/// Streams encoded catalog bytes directly against an existing cache file using
/// a fixed stack buffer so unchanged rescans allocate zero full-catalog buffers.
pub(super) struct CompareSink {
    file: File,
    buf: [u8; COMPARE_CHUNK_BYTES],
    pos: usize,
    filled: usize,
    written: usize,
    expected_len: u64,
    matched: bool,
}

impl CompareSink {
    pub(super) fn new(file: File, expected_len: u64) -> Self {
        Self {
            file,
            buf: [0; COMPARE_CHUNK_BYTES],
            pos: 0,
            filled: 0,
            written: 0,
            expected_len,
            matched: true,
        }
    }

    pub(super) fn is_exact_match(&mut self) -> bool {
        if !self.matched || self.written as u64 != self.expected_len || self.pos != self.filled {
            return false;
        }
        let mut trailing = [0_u8; 1];
        loop {
            match self.file.read(&mut trailing) {
                Ok(0) => return true,
                Ok(_) => return false,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return false,
            }
        }
    }
}

impl CatalogSink for CompareSink {
    fn write_bytes(&mut self, mut data: &[u8]) -> io::Result<()> {
        self.written = self.written.saturating_add(data.len());
        if self.written > MAX_CATALOG_BYTES {
            return Err(invalid());
        }
        if !self.matched {
            return Ok(());
        }
        if self.written as u64 > self.expected_len {
            self.matched = false;
            return Ok(());
        }
        while !data.is_empty() {
            if self.pos == self.filled {
                let read = loop {
                    match self.file.read(&mut self.buf) {
                        Ok(n) => break n,
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                        Err(_) => {
                            self.matched = false;
                            return Ok(());
                        }
                    }
                };
                if read == 0 {
                    self.matched = false;
                    return Ok(());
                }
                self.pos = 0;
                self.filled = read;
            }
            let avail = (self.filled - self.pos).min(data.len());
            if self.buf[self.pos..self.pos + avail] != data[..avail] {
                self.matched = false;
                return Ok(());
            }
            self.pos += avail;
            data = &data[avail..];
        }
        Ok(())
    }
}

pub(super) struct BufferedSink {
    writer: BufWriter<File>,
    written: usize,
}

impl BufferedSink {
    pub(super) fn new(file: File) -> Self {
        Self {
            writer: BufWriter::with_capacity(WRITE_BUFFER_BYTES, file),
            written: 0,
        }
    }

    pub(super) fn into_inner(self) -> io::Result<File> {
        self.writer
            .into_inner()
            .map_err(io::IntoInnerError::into_error)
    }
}

impl CatalogSink for BufferedSink {
    fn write_bytes(&mut self, data: &[u8]) -> io::Result<()> {
        self.written = self.written.saturating_add(data.len());
        if self.written > MAX_CATALOG_BYTES {
            return Err(invalid());
        }
        self.writer.write_all(data)
    }
}

impl SampleCatalog {
    /// Move a refused cache aside to `<name>.corrupt` (replacing an older one)
    /// before it is rebuilt, so its bytes stay available for diagnosis. Returns
    /// the preserved path, or `None` when there was no file. Refuses symbolic
    /// links and non-regular files at either the source or preserved path, and
    /// syncs the parent directory after rename.
    pub fn preserve_corrupt(path: &Path) -> io::Result<Option<std::path::PathBuf>> {
        let name = path.file_name().ok_or_else(invalid)?;
        let meta = match fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "sample database path must be a regular file, not a symlink",
            ));
        }
        let mut preserved = name.to_owned();
        preserved.push(".corrupt");
        let preserved = path.with_file_name(preserved);
        match fs::symlink_metadata(&preserved) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.file_type().is_file() => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "sample database corrupt destination must be a regular file, not a symlink",
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        #[cfg(unix)]
        let parent_dir = {
            let parent = path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            open_parent_dir_no_follow(parent)?
        };
        match fs::rename(path, &preserved) {
            Ok(()) => {
                #[cfg(unix)]
                parent_dir.sync_all()?;
                Ok(Some(preserved))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }
}

pub(super) fn write_record<S: CatalogSink>(
    sink: &mut S,
    record: Option<&SampleRecord>,
) -> io::Result<()> {
    let Some(record) = record else {
        return sink.write_bytes(&[NO_RECORD]);
    };
    let tag = match (record.fingerprint, record.audio) {
        (Some(_), Some(_)) => RECORD_FINGERPRINTED_WITH_AUDIO,
        (Some(_), None) => RECORD_FINGERPRINTED,
        (None, _) => RECORD_UNREADABLE,
    };
    let mut buf = [0_u8; 42];
    buf[0] = tag;
    buf[1..9].copy_from_slice(&record.size.to_le_bytes());
    buf[9..17].copy_from_slice(&record.modified_ns.to_le_bytes());
    let mut len = 17;
    if let Some(fingerprint) = record.fingerprint {
        buf[17..25].copy_from_slice(&fingerprint.value().to_le_bytes());
        len = 25;
        if let Some(audio) = record.audio {
            buf[25..29].copy_from_slice(&audio.sample_rate.to_le_bytes());
            buf[29..31].copy_from_slice(&audio.channels.to_le_bytes());
            buf[31..33].copy_from_slice(&audio.bit_depth.to_le_bytes());
            buf[33..41].copy_from_slice(&audio.frame_count.to_le_bytes());
            buf[41] = audio.codec as u8;
            len = 42;
        }
    }
    sink.write_bytes(&buf[..len])
}

pub(super) fn read_record(reader: &mut &[u8], version: u8) -> io::Result<Option<SampleRecord>> {
    let mut tag = [0];
    reader.read_exact(&mut tag)?;
    if tag[0] == NO_RECORD {
        return Ok(None);
    }
    let valid_tag = match tag[0] {
        RECORD_UNREADABLE | RECORD_FINGERPRINTED => true,
        RECORD_FINGERPRINTED_WITH_AUDIO => version >= 3,
        _ => false,
    };
    if !valid_tag {
        return Err(invalid());
    }
    let size = read_u64(reader)?;
    let modified_ns = read_u64(reader)?;
    let fingerprint = if tag[0] == RECORD_FINGERPRINTED || tag[0] == RECORD_FINGERPRINTED_WITH_AUDIO
    {
        Some(Fingerprint::from_value(read_u64(reader)?))
    } else {
        None
    };
    let audio = if tag[0] == RECORD_FINGERPRINTED_WITH_AUDIO {
        let sample_rate = read_u32(reader)?;
        let channels = read_u16(reader)?;
        let bit_depth = read_u16(reader)?;
        let frame_count = read_u64(reader)?;
        let mut codec_byte = [0];
        reader.read_exact(&mut codec_byte)?;
        let codec = AudioCodec::from_u8(codec_byte[0]).ok_or_else(invalid)?;
        if sample_rate == 0 || channels == 0 || bit_depth == 0 {
            return Err(invalid());
        }
        Some(AudioHeaderMetadata {
            sample_rate,
            channels,
            bit_depth,
            frame_count,
            codec,
        })
    } else {
        None
    };
    let audio_inspected = version >= 3 && tag[0] != RECORD_UNREADABLE;
    Ok(Some(SampleRecord {
        size,
        modified_ns,
        fingerprint,
        audio,
        audio_inspected,
    }))
}

pub(super) fn write_path<S: CatalogSink>(sink: &mut S, path: &Path) -> io::Result<()> {
    if !path.is_absolute() {
        return Err(invalid());
    }
    let raw = encode_path(path);
    if raw.is_empty() || raw.len() > MAX_PATH_BYTES {
        return Err(invalid());
    }
    sink.write_bytes(&(raw.len() as u32).to_le_bytes())?;
    sink.write_bytes(&raw)
}

pub(super) fn read_path(reader: &mut &[u8]) -> io::Result<PathBuf> {
    let length = read_u32(reader)? as usize;
    if length == 0 || length > MAX_PATH_BYTES || length > reader.len() {
        return Err(invalid());
    }
    let (raw, remaining) = reader.split_at(length);
    *reader = remaining;
    decode_path(raw)
}

pub(super) fn write_label<S: CatalogSink>(sink: &mut S, label: &str) -> io::Result<()> {
    let raw = label.as_bytes();
    if raw.is_empty() || raw.len() > MAX_TAG_BYTES {
        return Err(invalid());
    }
    sink.write_bytes(&(raw.len() as u16).to_le_bytes())?;
    sink.write_bytes(raw)
}

pub(super) fn read_label(reader: &mut &[u8]) -> io::Result<String> {
    let length = usize::from(read_u16(reader)?);
    if length == 0 || length > MAX_TAG_BYTES || length > reader.len() {
        return Err(invalid());
    }
    let (raw, remaining) = reader.split_at(length);
    *reader = remaining;
    let text = std::str::from_utf8(raw).map_err(|_| invalid())?;
    let normalized = normalize_label(text).map_err(|_| invalid())?;
    if normalized != text {
        return Err(invalid());
    }
    Ok(normalized)
}

pub(super) fn write_item_key<S: CatalogSink>(sink: &mut S, key: &str) -> io::Result<()> {
    validate_item_key(key).map_err(|_| invalid())?;
    let raw = key.as_bytes();
    let len = u16::try_from(raw.len()).map_err(|_| invalid())?;
    sink.write_bytes(&len.to_le_bytes())?;
    sink.write_bytes(raw)
}

pub(super) fn read_item_key(reader: &mut &[u8]) -> io::Result<String> {
    let length = usize::from(read_u16(reader)?);
    if length == 0 || length > MAX_ITEM_KEY_BYTES || length > reader.len() {
        return Err(invalid());
    }
    let (raw, remaining) = reader.split_at(length);
    *reader = remaining;
    let text = std::str::from_utf8(raw).map_err(|_| invalid())?;
    validate_item_key(text).map_err(|_| invalid())?;
    Ok(text.to_owned())
}

pub(super) fn read_u64(reader: &mut &[u8]) -> io::Result<u64> {
    let mut bytes = [0; 8];
    reader.read_exact(&mut bytes)?;
    Ok(u64::from_le_bytes(bytes))
}

pub(super) fn read_u32(reader: &mut &[u8]) -> io::Result<u32> {
    let mut bytes = [0; 4];
    reader.read_exact(&mut bytes)?;
    Ok(u32::from_le_bytes(bytes))
}

pub(super) fn read_u16(reader: &mut &[u8]) -> io::Result<u16> {
    let mut bytes = [0; 2];
    reader.read_exact(&mut bytes)?;
    Ok(u16::from_le_bytes(bytes))
}

pub(super) fn encode_path(path: &Path) -> Cow<'_, [u8]> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Cow::Borrowed(path.as_os_str().as_bytes())
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        Cow::Owned(
            path.as_os_str()
                .encode_wide()
                .flat_map(u16::to_le_bytes)
                .collect(),
        )
    }
    #[cfg(not(any(unix, windows)))]
    {
        Cow::Owned(path.to_string_lossy().into_owned().into_bytes())
    }
}

pub(super) fn decode_path(bytes: &[u8]) -> io::Result<std::path::PathBuf> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Ok(OsString::from_vec(bytes.to_vec()).into())
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        if !bytes.len().is_multiple_of(2) {
            return Err(invalid());
        }
        let units: Vec<_> = bytes
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        Ok(OsString::from_wide(&units).into())
    }
    #[cfg(not(any(unix, windows)))]
    {
        Ok(std::str::from_utf8(bytes).map_err(|_| invalid())?.into())
    }
}
