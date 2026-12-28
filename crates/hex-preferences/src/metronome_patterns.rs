//! Named metronome grids shared by the user's projects. File I/O is for background tasks.
use crate::storage::{
    DOCUMENT_VERSION, PreferencesError, VersionedDocument, load_versioned, save_versioned,
};
use serde::{Deserialize, Serialize};
use std::{fs, io, path::Path};

pub const MAX_NAME_BYTES: usize = 128;
const MAX_PATTERNS: usize = 128;

/// Version 1 stores both complete masks so temporarily shortened grids keep their notes.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pattern {
    pub name: String,
    pub bars: u8,
    pub steps: u8,
    pub low: u16,
    pub high: u16,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u32,
    patterns: Vec<Pattern>,
}

impl VersionedDocument for Document {
    fn version(&self) -> u32 {
        self.version
    }
}

impl Document {
    fn validate_and_sort(&mut self) -> Result<(), PreferencesError> {
        let invalid = |message: &str| PreferencesError::InvalidDocument(message.into());
        if self.patterns.len() > MAX_PATTERNS {
            return Err(invalid("metronome pattern limit reached"));
        }
        for pattern in &self.patterns {
            let name = &pattern.name;
            if name.is_empty()
                || name.trim() != name
                || name.len() > MAX_NAME_BYTES
                || name.chars().any(char::is_control)
            {
                return Err(invalid("enter a valid pattern name"));
            }
            if !(1..=4).contains(&pattern.bars) || !(1..=16).contains(&pattern.steps) {
                return Err(invalid("invalid metronome pattern length"));
            }
        }
        self.patterns.sort_by_cached_key(|p| p.name.to_lowercase());
        if self
            .patterns
            .windows(2)
            .any(|pair| pair[0].name.to_lowercase() == pair[1].name.to_lowercase())
        {
            return Err(invalid("pattern name already in use"));
        }
        Ok(())
    }
}

pub fn load(path: &Path) -> Result<Vec<Pattern>, PreferencesError> {
    load_versioned::<Document, _>(path, Vec::new, |mut doc| {
        doc.validate_and_sort()?;
        Ok(doc.patterns)
    })
}

/// Read the latest set under a writer lock. Two editors may have opened different
/// snapshots, and replacing the document changes the identity of the data file.
pub fn save_as(path: &Path, pattern: Pattern) -> Result<Vec<Pattern>, PreferencesError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut options = fs::File::options();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    let lock = options.open(path.with_added_extension("lock"))?;
    lock.try_lock().map_err(io::Error::from)?;
    let mut doc = Document {
        version: DOCUMENT_VERSION,
        patterns: load(path)?,
    };
    doc.patterns.push(pattern);
    doc.validate_and_sort()?;
    save_versioned(path, |existing| load(existing).map(|_| ()), &doc)?;
    Ok(doc.patterns)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::TestDirectory;

    fn rhythm(name: &str) -> Pattern {
        Pattern {
            name: name.into(),
            bars: 3,
            steps: 7,
            low: 0x8101,
            high: 0x1131,
        }
    }

    #[test]
    fn saves_are_additive_sorted_and_retain_shortened_steps() {
        let dir = TestDirectory::new("hex-patterns");
        let path = dir.0.join("settings/patterns.json");
        let first = rhythm("Zig Zag");
        let second = Pattern {
            bars: 4,
            steps: 16,
            low: 0,
            ..rhythm("a Loop")
        };
        save_as(&path, first.clone()).unwrap();
        let saved = save_as(&path, second.clone()).unwrap();
        assert_eq!(saved, [second, first]);
        assert_eq!(load(&path).unwrap(), saved);
        let original = fs::read(&path).unwrap();
        for invalid in [
            rhythm("zig zag"),
            rhythm(""),
            rhythm("a\nb"),
            rhythm(&"x".repeat(MAX_NAME_BYTES + 1)),
        ] {
            assert!(save_as(&path, invalid).is_err());
            assert_eq!(fs::read(&path).unwrap(), original);
        }
        let writer = fs::File::options()
            .read(true)
            .write(true)
            .open(path.with_added_extension("lock"))
            .unwrap();
        writer.try_lock().unwrap();
        assert!(save_as(&path, rhythm("busy")).is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
    }

    #[test]
    fn rejects_invalid_grids_and_ambiguous_names_without_changing_the_file() {
        let dir = TestDirectory::new("hex-patterns");
        let path = dir.0.join("patterns.json");
        assert!(load(&path).unwrap().is_empty());
        assert!(!path.exists());
        let entry = |name: &str, bars: u8, steps: u8| {
            serde_json::json!({
                "name": name, "bars": bars, "steps": steps, "low": 65535, "high": 1
            })
        };
        for patterns in [
            vec![entry("test", 0, 16)],
            vec![entry("test", 5, 16)],
            vec![entry("test", 2, 0)],
            vec![entry("test", 2, 17)],
            vec![entry("  ", 2, 16)],
            vec![entry("beat", 2, 16), entry("Beat", 1, 4)],
        ] {
            let bytes = serde_json::json!({"version": 1, "patterns": patterns}).to_string();
            fs::write(&path, &bytes).unwrap();
            assert!(load(&path).is_err(), "{bytes}");
            assert!(save_as(&path, rhythm("new")).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), bytes);
        }
        for invalid in ["{", r#"{"version":2,"patterns":[]}"#] {
            fs::write(&path, invalid).unwrap();
            assert!(save_as(&path, rhythm("new")).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), invalid);
        }
    }
}
