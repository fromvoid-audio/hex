//! Local browser preferences keyed by the exact library row identity. Paths
//! survive disconnected drives, but moves create new identities and reuse of
//! the same path and kind inherits the previous vote. No media access.
use crate::storage::{
    DOCUMENT_VERSION, PreferencesError, StoredPath, VersionedDocument, atomic_save,
    decode_versioned, read_bounded_document, validate_saved_path,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

const LIMIT: u64 = 16 * 1024 * 1024;
const INTERVAL: u64 = 30 * 86400;
pub const LOVED: i8 = 4;
pub const TRASHED: i8 = -5;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Kind {
    Sample,
    Preset,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rating {
    score: i8,
    voted_at: u64,
}

impl Rating {
    /// Unix seconds. A clock rollback cannot accelerate decay.
    pub fn effective(self, now: u64) -> i8 {
        if matches!(self.score, LOVED | TRASHED) {
            return self.score;
        }
        let steps = (now.saturating_sub(self.voted_at) / INTERVAL)
            .min(u64::from(self.score.unsigned_abs()));
        self.score - self.score.signum() * steps as i8
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Up,
    Down,
    Reset,
}

#[derive(Clone, Default)]
pub struct Ratings {
    votes: BTreeMap<Kind, BTreeMap<PathBuf, Rating>>,
    auditions: BTreeMap<PathBuf, u64>,
}

impl Ratings {
    pub fn last_audition(&self, path: &Path) -> Option<u64> {
        self.auditions.get(path).copied()
    }

    pub fn record_audition(&mut self, path: PathBuf, seconds: u64) -> bool {
        self.auditions.insert(path, seconds) != Some(seconds)
    }

    pub fn get(&self, kind: Kind, path: &Path) -> Option<Rating> {
        self.votes.get(&kind)?.get(path).copied()
    }

    pub fn entries(&self) -> impl Iterator<Item = (Kind, &Path, Rating)> {
        self.votes.iter().flat_map(|(&kind, rows)| {
            rows.iter()
                .map(move |(path, &rating)| (kind, path.as_path(), rating))
        })
    }

    pub fn apply(&mut self, kind: Kind, path: &Path, change: Change, now: u64) -> bool {
        let score = self.get(kind, path).map_or(0, |r| r.effective(now));
        let next = match change {
            Change::Reset => 0,
            _ if matches!(score, LOVED | TRASHED) => return false,
            Change::Up => score + 1,
            Change::Down => score - 1,
        };
        self.restore(
            kind,
            path,
            (next != 0).then_some(Rating {
                score: next,
                voted_at: now,
            }),
        );
        true
    }

    /// Restore the exact previous timestamp as well as the score for browser undo.
    pub fn restore(&mut self, kind: Kind, path: &Path, previous: Option<Rating>) {
        let rows = self.votes.entry(kind).or_default();
        if let Some(value) = previous {
            rows.insert(path.to_owned(), value);
        } else {
            rows.remove(path);
        }
    }

    pub fn load(path: &Path) -> Result<Self, PreferencesError> {
        let Some(bytes) = read_bounded_document(path, LIMIT)? else {
            return Ok(Self::default());
        };
        let doc: Document = decode_versioned(&bytes)?;
        let mut ratings = Self::default();
        for (kind, stored, rating) in doc.rows {
            let path = stored.into_path()?;
            validate_saved_path(&path)?;
            if !path.is_absolute()
                || !(TRASHED..=LOVED).contains(&rating.score)
                || rating.score == 0
                || ratings
                    .votes
                    .entry(kind)
                    .or_default()
                    .insert(path, rating)
                    .is_some()
            {
                return Err(PreferencesError::InvalidDocument(
                    "invalid or duplicate browser rating".into(),
                ));
            }
        }
        for (stored, seconds) in doc.auditions {
            let path = stored.into_path()?;
            validate_saved_path(&path)?;
            if !path.is_absolute() || ratings.auditions.insert(path, seconds).is_some() {
                return Err(PreferencesError::InvalidDocument(
                    "invalid or duplicate browser audition".into(),
                ));
            }
        }
        Ok(ratings)
    }

    pub fn save(&self, path: &Path) -> Result<(), PreferencesError> {
        Self::load(path)?;
        let mut rows = Vec::new();
        for (kind, path, rating) in self.entries() {
            validate_saved_path(path)?;
            if !path.is_absolute() {
                return Err(PreferencesError::InvalidDocument(
                    "relative rating path".into(),
                ));
            }
            rows.push((kind, StoredPath::from_path(path)?, rating));
        }
        let mut auditions = Vec::new();
        for (path, seconds) in &self.auditions {
            validate_saved_path(path)?;
            if !path.is_absolute() {
                return Err(PreferencesError::InvalidDocument(
                    "relative audition path".into(),
                ));
            }
            auditions.push((StoredPath::from_path(path)?, *seconds));
        }
        let bytes = serde_json::to_vec(&Document {
            version: DOCUMENT_VERSION,
            rows,
            auditions,
        })
        .map_err(|e| PreferencesError::InvalidDocument(e.to_string()))?;
        if bytes.len() as u64 > LIMIT {
            return Err(PreferencesError::DocumentTooLarge { maximum: LIMIT });
        }
        atomic_save(path, &bytes)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u32,
    auditions: Vec<(StoredPath, u64)>,
    rows: Vec<(Kind, StoredPath, Rating)>,
}
impl VersionedDocument for Document {
    fn version(&self) -> u32 {
        self.version
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn browser_rating_restart_identity_decay_locks_and_recency() {
        let root = std::env::temp_dir().join(format!("hex-rating-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let db = root.join("ratings.json");
        let file = root.join("kick.wav");
        let mut data = Ratings::default();
        for _ in 0..3 {
            data.apply(Kind::Sample, &file, Change::Up, 100);
            data.apply(Kind::Preset, &file, Change::Down, 100);
        }
        data.record_audition(file.clone(), 100 + INTERVAL);
        data.save(&db).unwrap();
        let mut data = Ratings::load(&db).unwrap();
        assert_eq!(data.get(Kind::Sample, &root.join("other/kick.wav")), None);
        for (kind, sign) in [(Kind::Sample, 1), (Kind::Preset, -1)] {
            let r = data.get(kind, &file).unwrap();
            assert_eq!(r.effective(0), 3 * sign);
            assert_eq!(r.effective(99 + INTERVAL), 3 * sign);
            assert_eq!(r.effective(100 + INTERVAL), 2 * sign);
            assert_eq!(r.effective(u64::MAX), 0);
            data.apply(kind, &file, Change::Up, 101 + INTERVAL);
            let voted = data.get(kind, &file).unwrap();
            assert_eq!(voted.effective(100 + 2 * INTERVAL), 2 * sign + 1);
            let (change, lock) = if sign == 1 {
                (Change::Up, LOVED)
            } else {
                (Change::Down, TRASHED)
            };
            for _ in 0..5 {
                data.apply(kind, &file, change, 101 + INTERVAL);
            }
            assert!(!data.apply(kind, &file, Change::Down, u64::MAX));
            assert!(!data.apply(kind, &file, Change::Up, u64::MAX));
            assert_eq!(data.get(kind, &file).unwrap().effective(u64::MAX), lock);
            data.apply(kind, &file, Change::Reset, u64::MAX);
            assert_eq!(data.get(kind, &file), None);
        }
        assert_eq!(data.last_audition(&file), Some(100 + INTERVAL));
        std::fs::write(&db, b"broken").unwrap();
        assert!(data.save(&db).is_err());
        assert_eq!(std::fs::read(&db).unwrap(), b"broken");
        std::fs::remove_file(db).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}
