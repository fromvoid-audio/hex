//! Order one browser's catalog snapshots by capture time. Only background
//! writers take the publication lock, including the atomic save itself.

use hex_library::catalog::SampleCatalog;
use std::{
    io,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

/// Rebuilding is safe only after the refused input has been kept aside.
pub(super) fn load_for_scan(path: &Path) -> io::Result<SampleCatalog> {
    match SampleCatalog::load(path) {
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof
            ) =>
        {
            SampleCatalog::preserve_corrupt(path).map_err(|error| {
                io::Error::other(format!(
                    "could not preserve invalid sample database · {error}"
                ))
            })?;
            Ok(SampleCatalog::default())
        }
        result => result,
    }
}

#[derive(Default)]
pub(super) struct CatalogWrites {
    reserved: u64,
    published: Arc<Mutex<u64>>,
}

impl CatalogWrites {
    /// Reserve on the editor thread while capturing the corresponding catalog.
    pub(super) fn reserve(&mut self) -> io::Result<CatalogWrite> {
        self.reserved = self
            .reserved
            .checked_add(1)
            .ok_or_else(|| io::Error::other("sample catalog write sequence exhausted"))?;
        Ok(CatalogWrite {
            order: self.reserved,
            published: Arc::clone(&self.published),
        })
    }
}

pub(super) struct CatalogWrite {
    order: u64,
    published: Arc<Mutex<u64>>,
}

impl CatalogWrite {
    pub(super) fn save(
        self,
        catalog: &SampleCatalog,
        path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> io::Result<bool> {
        let mut published = self
            .published
            .lock()
            .map_err(|_| io::Error::other("sample catalog write interrupted"))?;
        if self.order <= *published || cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            return Ok(false);
        }
        let changed = catalog.save(path)?;
        // An unchanged-file comparison also confirms this snapshot is on disk.
        *published = self.order;
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_temp::TestTempDir;

    #[test]
    fn catalog_startup_distinguishes_truncated_bytes_from_an_unreadable_directory() {
        let directory = TestTempDir::new("catalog-bootstrap");
        let database = directory.path().join("samples.db");
        let backup = directory.path().join("samples.db.corrupt");
        std::fs::create_dir(&database).unwrap();
        assert!(load_for_scan(&database).is_err());
        assert!(database.is_dir() && !backup.exists());
        std::fs::remove_dir(&database).unwrap();
        std::fs::write(&database, b"hex").unwrap();
        assert!(load_for_scan(&database).unwrap().entries().is_empty());
        assert_eq!(std::fs::read(backup).unwrap(), b"hex");
        assert!(!database.exists());
    }

    #[test]
    fn only_a_successful_publication_supersedes_earlier_catalog_snapshots() {
        let directory = TestTempDir::new("catalog-order");
        let database = directory.path().join("samples.db");
        let sample = directory.path().join("kick.wav");
        let mut writes = CatalogWrites::default();
        let initial = SampleCatalog::default();
        let mut edited = initial.clone();
        edited.add_tag(&sample, "favorite").unwrap();
        let earlier = writes.reserve().unwrap();
        let cancelled = writes.reserve().unwrap();
        let failed = writes.reserve().unwrap();
        assert!(
            !cancelled
                .save(&initial, &database, Some(&AtomicBool::new(true)))
                .unwrap()
        );
        assert!(failed.save(&initial, directory.path(), None).is_err());
        assert!(earlier.save(&edited, &database, None).unwrap());
        let stale = writes.reserve().unwrap();
        let latest = writes.reserve().unwrap();
        assert!(!latest.save(&edited, &database, None).unwrap());
        assert!(!stale.save(&initial, &database, None).unwrap());
        assert_eq!(SampleCatalog::load(&database).unwrap(), edited);
    }
}
