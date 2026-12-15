//! Validated main window geometry preferences, independent of project data.
//! Persisted off UI/audio callbacks using the versioned atomic storage helpers.
use crate::storage::{
    DOCUMENT_VERSION, PreferencesError, VersionedDocument, app_support_dir_from, load_versioned,
    save_versioned,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Default main editor window width in logical pixels.
pub const DEFAULT_WINDOW_WIDTH: f32 = 1_440.0;
/// Default main editor window height in logical pixels.
pub const DEFAULT_WINDOW_HEIGHT: f32 = 820.0;
/// Minimum valid main editor window width in logical pixels.
pub const MIN_WINDOW_WIDTH: f32 = 880.0;
/// Minimum valid main editor window height in logical pixels.
pub const MIN_WINDOW_HEIGHT: f32 = 540.0;
/// Maximum accepted logical window dimension.
pub const MAX_WINDOW_DIMENSION: f32 = 16_384.0;
/// Maximum accepted absolute logical window origin coordinate.
pub const MAX_WINDOW_COORDINATE: f32 = 65_536.0;

/// Restorable window presentation state. Fullscreen is intentionally excluded so
/// reopening never traps the user in fullscreen across monitor changes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowBoundsMode {
    #[default]
    Windowed,
    Maximized,
}

/// Persisted logical window frame and presentation mode.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowBoundsPreferences {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    mode: WindowBoundsMode,
}

impl WindowBoundsPreferences {
    /// Construct validated window bounds. Rejects non-finite coordinates,
    /// undersized frames, and absurd dimensions.
    pub fn new(
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        mode: WindowBoundsMode,
    ) -> Result<Self, PreferencesError> {
        if !x.is_finite() || !y.is_finite() || !width.is_finite() || !height.is_finite() {
            return Err(PreferencesError::InvalidDocument(
                "window bounds coordinates and dimensions must be finite".into(),
            ));
        }
        if x.abs() > MAX_WINDOW_COORDINATE || y.abs() > MAX_WINDOW_COORDINATE {
            return Err(PreferencesError::InvalidDocument(format!(
                "window origin ({x}, {y}) exceeds supported range ±{MAX_WINDOW_COORDINATE}"
            )));
        }
        if !(MIN_WINDOW_WIDTH..=MAX_WINDOW_DIMENSION).contains(&width)
            || !(MIN_WINDOW_HEIGHT..=MAX_WINDOW_DIMENSION).contains(&height)
        {
            return Err(PreferencesError::InvalidDocument(format!(
                "window size {width}x{height} must be within {MIN_WINDOW_WIDTH}x{MIN_WINDOW_HEIGHT}..={MAX_WINDOW_DIMENSION}x{MAX_WINDOW_DIMENSION}"
            )));
        }
        Ok(Self {
            x,
            y,
            width,
            height,
            mode,
        })
    }

    pub fn x(self) -> f32 {
        self.x
    }

    pub fn y(self) -> f32 {
        self.y
    }

    pub fn width(self) -> f32 {
        self.width
    }

    pub fn height(self) -> f32 {
        self.height
    }

    pub fn mode(self) -> WindowBoundsMode {
        self.mode
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredBounds {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    #[serde(default)]
    mode: WindowBoundsMode,
}

impl StoredBounds {
    fn into_preferences(self) -> Result<WindowBoundsPreferences, PreferencesError> {
        WindowBoundsPreferences::new(self.x, self.y, self.width, self.height, self.mode)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u32,
    #[serde(default)]
    bounds: Option<StoredBounds>,
}

impl VersionedDocument for Document {
    fn version(&self) -> u32 {
        self.version
    }
}

pub fn window_bounds_preferences_path(home: &Path) -> PathBuf {
    app_support_dir_from(home).join("window-bounds.json")
}

/// Missing documents and version-1 documents without `bounds` return `Ok(None)`
/// without writing to disk.
pub fn load_window_bounds_preferences(
    path: &Path,
) -> Result<Option<WindowBoundsPreferences>, PreferencesError> {
    load_versioned::<Document, _>(
        path,
        || None,
        |document| {
            document
                .bounds
                .map(StoredBounds::into_preferences)
                .transpose()
        },
    )
}

/// Refuse to overwrite an unsupported or malformed document; publish atomically.
pub fn save_window_bounds_preferences(
    path: &Path,
    bounds: WindowBoundsPreferences,
) -> Result<(), PreferencesError> {
    let bounds =
        WindowBoundsPreferences::new(bounds.x, bounds.y, bounds.width, bounds.height, bounds.mode)?;
    save_versioned(
        path,
        |existing| load_window_bounds_preferences(existing).map(|_| ()),
        &Document {
            version: DOCUMENT_VERSION,
            bounds: Some(StoredBounds {
                x: bounds.x,
                y: bounds.y,
                width: bounds.width,
                height: bounds.height,
                mode: bounds.mode,
            }),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::TestDirectory;

    #[test]
    fn missing_and_absent_bounds_return_none_and_valid_bounds_roundtrip() {
        let dir = TestDirectory::new("hex-window-bounds");
        let path = dir.0.join("window-bounds.json");
        assert_eq!(load_window_bounds_preferences(&path).unwrap(), None);
        assert!(!path.exists());

        std::fs::write(&path, br#"{"version":1}"#).unwrap();
        assert_eq!(load_window_bounds_preferences(&path).unwrap(), None);

        for mode in [WindowBoundsMode::Windowed, WindowBoundsMode::Maximized] {
            let saved = WindowBoundsPreferences::new(120.0, 64.0, 1600.0, 960.0, mode).unwrap();
            save_window_bounds_preferences(&path, saved).unwrap();
            assert_eq!(load_window_bounds_preferences(&path).unwrap(), Some(saved));
        }

        // Negative origin coordinates on secondary left/upper monitors are valid.
        let secondary =
            WindowBoundsPreferences::new(-1440.0, 0.0, 1440.0, 900.0, WindowBoundsMode::Windowed)
                .unwrap();
        save_window_bounds_preferences(&path, secondary).unwrap();
        assert_eq!(
            load_window_bounds_preferences(&path).unwrap(),
            Some(secondary)
        );
    }

    #[test]
    fn invalid_bounds_and_malformed_documents_are_refused_without_overwrite() {
        let dir = TestDirectory::new("hex-window-bounds");
        let path = dir.0.join("window-bounds.json");

        assert!(
            WindowBoundsPreferences::new(f32::NAN, 0.0, 1440.0, 820.0, WindowBoundsMode::Windowed)
                .is_err()
        );
        assert!(
            WindowBoundsPreferences::new(0.0, 0.0, 400.0, 820.0, WindowBoundsMode::Windowed)
                .is_err()
        );
        assert!(
            WindowBoundsPreferences::new(0.0, 0.0, 1440.0, 300.0, WindowBoundsMode::Windowed)
                .is_err()
        );
        assert!(
            WindowBoundsPreferences::new(100_000.0, 0.0, 1440.0, 820.0, WindowBoundsMode::Windowed)
                .is_err()
        );

        let fallback =
            WindowBoundsPreferences::new(0.0, 0.0, 1440.0, 820.0, WindowBoundsMode::Windowed)
                .unwrap();
        for data in [
            b"not json".as_slice(),
            br#"{"version":2,"bounds":{"x":0,"y":0,"width":1440,"height":820}}"#,
            br#"{"version":1,"bounds":{"x":0,"y":0,"width":200,"height":820}}"#,
            br#"{"version":1,"bounds":{"x":0,"y":0,"width":1440,"height":820,"extra":true}}"#,
        ] {
            std::fs::write(&path, data).unwrap();
            assert!(load_window_bounds_preferences(&path).is_err());
            assert!(save_window_bounds_preferences(&path, fallback).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), data);
        }
    }
}
