//! Thin view-side adapter over `hex-preferences`'s bounded VST3 parameter
//! display metadata cache.
//!
//! All filesystem I/O, symlink checks, and atomic publication live in
//! `hex_preferences::vst3_parameter_cache`. A cache hit supplies display names
//! and order only; saved values, editability, automation eligibility, and
//! revisions never cross this boundary.

use hex_audio::plugin_worker::PARAMETER_PAGE_SIZE as PAGE_SIZE;
use hex_preferences::vst3_parameter_cache::{self, CachedParameterRow};
use hex_session::service::PluginParameterRow;
use std::path::Path;

#[derive(Debug, PartialEq)]
pub struct CachedInventory {
    pub descriptor_signature: [u8; 32],
    pub rows: Vec<PluginParameterRow>,
}

/// Load a display-only metadata cache via `hex-preferences`.
pub fn load(path: &Path, key: &str) -> Result<Option<CachedInventory>, String> {
    let Some(cached) = vst3_parameter_cache::load(path, key, PAGE_SIZE)? else {
        return Ok(None);
    };
    let rows = cached
        .rows
        .into_iter()
        .map(|row| PluginParameterRow {
            id: row.id,
            name: row.name,
            value: String::new(),
            normalized: row.default_normalized,
            default_normalized: row.default_normalized,
            steps: row.steps,
            editable: false,
            automation_class: None,
            page_first: row.page_first,
            metadata_revision: 0,
            editor_sequence: 0,
        })
        .collect();
    Ok(Some(CachedInventory {
        descriptor_signature: cached.descriptor_signature,
        rows,
    }))
}

/// Atomically replace the bounded display cache via `hex-preferences`.
pub fn save(
    path: &Path,
    key: &str,
    descriptor_signature: &[u8; 32],
    rows: &[PluginParameterRow],
) -> Result<(), String> {
    let encoded: Vec<CachedParameterRow> = rows
        .iter()
        .map(|row| CachedParameterRow {
            id: row.id,
            name: row.name.clone(),
            default_normalized: row.default_normalized,
            steps: row.steps,
            page_first: row.page_first,
        })
        .collect();
    vst3_parameter_cache::save(path, key, PAGE_SIZE, descriptor_signature, &encoded)
}

#[cfg(all(test, feature = "ui-unit-tier"))]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct TestDir {
        _guard: crate::test_temp::TestTempDir,
        canonical: PathBuf,
    }
    impl TestDir {
        fn new() -> Self {
            let guard = crate::test_temp::TestTempDir::new("hex-vst3-parameter-cache");
            let canonical = std::fs::canonicalize(guard.path()).unwrap();
            Self {
                _guard: guard,
                canonical,
            }
        }
        fn file(&self) -> PathBuf {
            self.canonical.join("parameters.json")
        }
    }

    fn row(id: u32, name: &str, page_first: u16) -> PluginParameterRow {
        PluginParameterRow {
            id,
            name: name.into(),
            value: "live value".into(),
            normalized: 0.75,
            default_normalized: 0.25,
            steps: 7,
            editable: true,
            automation_class: Some([9; 16]),
            page_first,
            metadata_revision: 42,
            editor_sequence: 0,
        }
    }

    #[test]
    fn round_trip_restores_display_metadata_without_live_authority() {
        let directory = TestDir::new();
        let rows: Vec<_> = (0..6).map(|id| row(id, "gain", 0)).collect();
        save(&directory.file(), "binary-class-v1", &[4; 32], &rows).unwrap();
        let cached = load(&directory.file(), "binary-class-v1").unwrap().unwrap();
        assert_eq!(cached.descriptor_signature, [4; 32]);
        assert_eq!(cached.rows.len(), rows.len());
        assert_eq!(cached.rows[0].name, "gain");
        assert_eq!(cached.rows[0].default_normalized, 0.25);
        assert_eq!(cached.rows[0].normalized, 0.25);
        assert!(cached.rows[0].value.is_empty());
        assert!(!cached.rows[0].editable);
        assert_eq!(cached.rows[0].automation_class, None);
        assert_eq!(cached.rows[0].metadata_revision, 0);
    }
}
