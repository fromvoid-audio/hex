//! Bounded display metadata cache for hosted VST3 parameter names and order.
//!
//! Control-side persistence only: a cache hit is a display placeholder for the
//! current controller query. Saved values, editability, automation eligibility,
//! and revisions never cross this boundary.

use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

// Version 2 persisted page offsets for the former four-row controller pages.
const VERSION: u64 = 3;
const MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_ROWS: usize = 8_192;
const NAME_UTF16_UNITS: usize = 127;
const MAX_KEY_BYTES: usize = 256;
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// Display-only metadata for one cached VST3 parameter row.
#[derive(Clone, Debug, PartialEq)]
pub struct CachedParameterRow {
    pub id: u32,
    pub name: String,
    pub default_normalized: f64,
    pub steps: u32,
    pub page_first: u16,
}

/// Decoded VST3 parameter metadata cache payload.
#[derive(Clone, Debug, PartialEq)]
pub struct CachedParameterInventory {
    pub descriptor_signature: [u8; 32],
    pub rows: Vec<CachedParameterRow>,
}

/// Verify that `path` refers to an existing directory on control.
pub fn validate_directory_place(path: &Path) -> io::Result<()> {
    fs::metadata(path).and_then(|metadata| {
        if metadata.is_dir() {
            Ok(())
        } else {
            Err(io::Error::other("not a directory"))
        }
    })
}

/// Load a display-only metadata cache. Missing, old-version, and different-key
/// entries are misses; malformed or linked files return an error for fallback.
pub fn load(
    path: &Path,
    key: &str,
    page_size: usize,
) -> Result<Option<CachedParameterInventory>, String> {
    if page_size == 0 {
        return Err("vst3 parameter cache page size is invalid".into());
    }
    validate_key(key)?;
    plain_path(path)?;
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("vst3 parameter cache unavailable: {error}")),
    };
    if !metadata.file_type().is_file() || metadata.len() > MAX_BYTES as u64 {
        return Err("vst3 parameter cache is not a bounded regular file".into());
    }
    let mut bytes = Vec::new();
    open_regular_readonly(path)
        .and_then(|file| file.take((MAX_BYTES + 1) as u64).read_to_end(&mut bytes))
        .map_err(|error| format!("vst3 parameter cache read failed: {error}"))?;
    if bytes.len() > MAX_BYTES {
        return Err("vst3 parameter cache exceeds its byte limit".into());
    }
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|_| "vst3 parameter cache is malformed".to_owned())?;
    let object = value
        .as_object()
        .ok_or_else(|| "vst3 parameter cache is malformed".to_owned())?;
    let version = object
        .get("version")
        .and_then(Value::as_u64)
        .ok_or_else(|| "vst3 parameter cache version is malformed".to_owned())?;
    if version != VERSION {
        return Ok(None);
    }
    let stored_key = object
        .get("key")
        .and_then(Value::as_str)
        .ok_or_else(|| "vst3 parameter cache key is malformed".to_owned())?;
    if stored_key != key {
        return Ok(None);
    }
    if object.len() != 4 {
        return Err("vst3 parameter cache fields are malformed".into());
    }
    let digest = object
        .get("descriptor_signature")
        .and_then(Value::as_array)
        .filter(|digest| digest.len() == 32)
        .and_then(|digest| {
            let mut bytes = [0_u8; 32];
            for (index, byte) in digest.iter().enumerate() {
                bytes[index] = u8::try_from(byte.as_u64()?).ok()?;
            }
            Some(bytes)
        })
        .ok_or_else(|| "vst3 parameter cache signature is malformed".to_owned())?;
    let entries = object
        .get("rows")
        .and_then(Value::as_array)
        .ok_or_else(|| "vst3 parameter cache rows are malformed".to_owned())?;
    decode_rows(entries, page_size).map(|rows| {
        Some(CachedParameterInventory {
            descriptor_signature: digest,
            rows,
        })
    })
}

/// Atomically replace the bounded cache with stable display metadata only.
pub fn save(
    path: &Path,
    key: &str,
    page_size: usize,
    descriptor_signature: &[u8; 32],
    rows: &[CachedParameterRow],
) -> Result<(), String> {
    if page_size == 0 {
        return Err("vst3 parameter cache page size is invalid".into());
    }
    validate_key(key)?;
    let entries = encode_rows(rows, page_size)?;
    let bytes = serde_json::to_vec(&json!({
        "version": VERSION,
        "key": key,
        "descriptor_signature": descriptor_signature,
        "rows": entries,
    }))
    .map_err(|_| "vst3 parameter cache encoding failed".to_owned())?;
    if bytes.len() > MAX_BYTES {
        return Err("vst3 parameter cache exceeds its byte limit".into());
    }
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    plain_path(path)?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("vst3 parameter cache folder failed: {error}"))?;
    plain_path(path)?;

    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "vst3 parameter cache filename is invalid".to_owned())?;
    let mut temporary = None;
    for _ in 0..8 {
        let serial = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".{name}.{}-{serial}.pending", std::process::id()));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => {
                temporary = Some((PendingFile::new(candidate), file));
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(format!(
                    "vst3 parameter cache temporary file failed: {error}"
                ));
            }
        }
    }
    let (mut pending, mut file) = temporary
        .ok_or_else(|| "vst3 parameter cache temporary file capacity exceeded".to_owned())?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| format!("vst3 parameter cache write failed: {error}"))?;
    drop(file);
    plain_path(path)?;
    let pending_path = pending
        .path()
        .ok_or_else(|| "vst3 parameter cache temporary path missing".to_owned())?;
    fs::rename(pending_path, path)
        .map_err(|error| format!("vst3 parameter cache publication failed: {error}"))?;
    pending.disarm();
    let _ = crate::storage::sync_directory(parent);
    Ok(())
}

fn open_regular_readonly(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    if !file.metadata()?.file_type().is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    Ok(file)
}

struct PendingFile(Option<PathBuf>);
impl PendingFile {
    fn new(path: PathBuf) -> Self {
        Self(Some(path))
    }

    fn path(&self) -> Option<&Path> {
        self.0.as_deref()
    }

    fn disarm(&mut self) {
        self.0 = None;
    }
}
impl Drop for PendingFile {
    fn drop(&mut self) {
        if let Some(path) = self.0.as_ref() {
            let _ = fs::remove_file(path);
        }
    }
}

fn validate_key(key: &str) -> Result<(), String> {
    if key.is_empty() || key.len() > MAX_KEY_BYTES {
        return Err("vst3 parameter cache key is invalid".into());
    }
    Ok(())
}

fn plain_path(path: &Path) -> Result<(), String> {
    for member in path.ancestors() {
        match fs::symlink_metadata(member) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err("linked vst3 parameter cache path refused".into());
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("vst3 parameter cache path unavailable: {error}")),
        }
    }
    Ok(())
}

fn encode_rows(rows: &[CachedParameterRow], page_size: usize) -> Result<Vec<Value>, String> {
    if rows.len() > MAX_ROWS {
        return Err("vst3 parameter cache row limit exceeded".into());
    }
    let mut ids = HashSet::with_capacity(rows.len());
    let mut encoded = Vec::with_capacity(rows.len());
    for (index, row) in rows.iter().enumerate() {
        validate_row(index, row, page_size, &mut ids)?;
        encoded.push(json!({
            "id": row.id,
            "name": row.name,
            "default_normalized": row.default_normalized,
            "steps": row.steps,
            "page_first": row.page_first,
        }));
    }
    Ok(encoded)
}

fn decode_rows(entries: &[Value], page_size: usize) -> Result<Vec<CachedParameterRow>, String> {
    if entries.len() > MAX_ROWS {
        return Err("vst3 parameter cache row limit exceeded".into());
    }
    let mut ids = HashSet::with_capacity(entries.len());
    let mut rows = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        let object = entry
            .as_object()
            .ok_or_else(|| "vst3 parameter cache row is malformed".to_owned())?;
        if object.len() != 5 {
            return Err("vst3 parameter cache row fields are malformed".into());
        }
        let id = object
            .get("id")
            .and_then(Value::as_u64)
            .and_then(|id| u32::try_from(id).ok())
            .ok_or_else(|| "vst3 parameter cache ID is malformed".to_owned())?;
        let name = object
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| "vst3 parameter cache name is malformed".to_owned())?
            .to_owned();
        let default_normalized = object
            .get("default_normalized")
            .and_then(Value::as_f64)
            .ok_or_else(|| "vst3 parameter cache default is malformed".to_owned())?;
        let steps = object
            .get("steps")
            .and_then(Value::as_u64)
            .and_then(|steps| u32::try_from(steps).ok())
            .ok_or_else(|| "vst3 parameter cache steps are malformed".to_owned())?;
        let page_first = object
            .get("page_first")
            .and_then(Value::as_u64)
            .and_then(|first| u16::try_from(first).ok())
            .ok_or_else(|| "vst3 parameter cache page is malformed".to_owned())?;
        let row = CachedParameterRow {
            id,
            name,
            default_normalized,
            steps,
            page_first,
        };
        validate_row(index, &row, page_size, &mut ids)?;
        rows.push(row);
    }
    Ok(rows)
}

fn validate_row(
    index: usize,
    row: &CachedParameterRow,
    page_size: usize,
    ids: &mut HashSet<u32>,
) -> Result<(), String> {
    let name_units = row.name.encode_utf16().count();
    if row.id > i32::MAX as u32
        || name_units == 0
        || name_units > NAME_UTF16_UNITS
        || row.name.contains('\0')
        || row.steps > i32::MAX as u32
        || !row.default_normalized.is_finite()
        || !(0.0..=1.0).contains(&row.default_normalized)
        || usize::from(row.page_first) != (index / page_size) * page_size
        || !ids.insert(row.id)
    {
        return Err("vst3 parameter cache row is invalid".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    const PAGE_SIZE: usize = 16;
    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TestDir {
        root: PathBuf,
        canonical: PathBuf,
    }

    impl TestDir {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "hex-pref-vst3-cache-{}-{}",
                std::process::id(),
                TEST_SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&root).unwrap();
            let canonical = fs::canonicalize(&root).unwrap();
            Self { root, canonical }
        }

        fn file(&self) -> PathBuf {
            self.canonical.join("parameters.json")
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn row(id: u32, name: &str, page_first: u16) -> CachedParameterRow {
        CachedParameterRow {
            id,
            name: name.into(),
            default_normalized: 0.25,
            steps: 7,
            page_first,
        }
    }

    #[test]
    fn round_trip_and_large_inventory_bounds_work() {
        let directory = TestDir::new();
        let rows: Vec<_> = (0..3_000_u32)
            .map(|index| {
                row(
                    index,
                    &format!("param {index}"),
                    ((index as usize / PAGE_SIZE) * PAGE_SIZE) as u16,
                )
            })
            .collect();
        save(&directory.file(), "synth-v1", PAGE_SIZE, &[7; 32], &rows).unwrap();
        let cached = load(&directory.file(), "synth-v1", PAGE_SIZE)
            .unwrap()
            .unwrap();
        assert_eq!(cached.descriptor_signature, [7; 32]);
        assert_eq!(cached.rows.len(), 3_000);
        assert_eq!(cached.rows[2_999].id, 2_999);

        let oversized: Vec<_> = (0..(MAX_ROWS as u32 + 1))
            .map(|index| {
                row(
                    index,
                    "p",
                    ((index as usize / PAGE_SIZE) * PAGE_SIZE) as u16,
                )
            })
            .collect();
        assert!(
            save(
                &directory.file(),
                "oversized",
                PAGE_SIZE,
                &[7; 32],
                &oversized
            )
            .is_err()
        );
    }

    #[test]
    fn missing_different_key_old_version_and_malformed_inputs_behave_explicitly() {
        let directory = TestDir::new();
        assert_eq!(load(&directory.file(), "key", PAGE_SIZE), Ok(None));
        save(
            &directory.file(),
            "one",
            PAGE_SIZE,
            &[4; 32],
            &[row(1, "gain", 0)],
        )
        .unwrap();
        assert_eq!(load(&directory.file(), "two", PAGE_SIZE), Ok(None));
        fs::write(directory.file(), br#"{"version":2,"key":"one","rows":[]}"#).unwrap();
        assert_eq!(load(&directory.file(), "one", PAGE_SIZE), Ok(None));

        fs::write(directory.file(), b"not json").unwrap();
        assert!(load(&directory.file(), "one", PAGE_SIZE).is_err());

        assert!(validate_directory_place(&directory.canonical).is_ok());
        assert!(validate_directory_place(&directory.file()).is_err());
    }

    #[test]
    fn pending_file_disarm_skips_unlink_on_drop() {
        let directory = TestDir::new();
        let armed_path = directory.canonical.join("armed.pending");
        fs::write(&armed_path, b"temp").unwrap();
        {
            let armed = PendingFile::new(armed_path.clone());
            assert_eq!(armed.path(), Some(armed_path.as_path()));
        }
        assert!(!armed_path.exists());

        let disarmed_path = directory.canonical.join("disarmed.pending");
        fs::write(&disarmed_path, b"published").unwrap();
        {
            let mut disarmed = PendingFile::new(disarmed_path.clone());
            disarmed.disarm();
            assert_eq!(disarmed.path(), None);
        }
        assert!(disarmed_path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn linked_cache_path_is_refused() {
        use std::os::unix::fs::symlink;
        let directory = TestDir::new();
        let target = directory.canonical.join("target.json");
        fs::write(&target, b"{}").unwrap();
        let linked = directory.canonical.join("linked.json");
        symlink(&target, &linked).unwrap();
        assert!(load(&linked, "key", PAGE_SIZE).is_err());
        assert!(save(&linked, "key", PAGE_SIZE, &[4; 32], &[row(1, "gain", 0)]).is_err());
    }
}
