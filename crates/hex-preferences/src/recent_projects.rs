//! Independent bounded recent-project history preferences.
use crate::storage::{
    DOCUMENT_VERSION, MAX_DOCUMENT_BYTES, MAX_TOTAL_PATH_BYTES, PreferencesError, StoredPath,
    VersionedDocument, app_support_dir_from, load_versioned, native_path_len, save_versioned,
    total_native_path_bytes, validate_saved_path,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

pub const MAX_RECENT_PROJECTS: usize = 10;

/// Stable app-support location for the independent recent-project history.
pub fn recent_projects_path(home: &Path) -> PathBuf {
    app_support_dir_from(home).join("recent-projects.json")
}

/// Most recently used projects first, with the highest known build of each.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecentProjects {
    paths: Vec<PathBuf>,
    /// Reopen the first menu entry once at application launch.
    pub open_most_recent_on_startup: bool,
}

// Match ordinary Save's terminal _b<decimal> convention. Keep the original
// native path for display and opening, including non-Unicode directory names.
fn project_build(path: &Path) -> (&std::ffi::OsStr, u64) {
    let stem = path.file_stem().unwrap_or(path.as_os_str());
    if let Some((base, digits)) = stem.to_str().and_then(|name| name.rsplit_once("_b"))
        && !base.is_empty()
        && digits.bytes().all(|byte| byte.is_ascii_digit())
        && let Ok(build) = digits.parse()
    {
        return (base.as_ref(), build);
    }
    (stem, 0)
}

impl RecentProjects {
    /// Build an ordered list, deduplicating exact native paths and rejecting
    /// empty, NUL-bearing, malformed, or excessive saved data rather than truncating it.
    pub fn new(paths: impl IntoIterator<Item = PathBuf>) -> Result<Self, PreferencesError> {
        let mut recent = Vec::new();
        let mut seen = HashSet::new();
        let mut total_path_bytes = 0_usize;
        for path in paths {
            validate_saved_path(&path)?;
            if seen.insert(path.clone()) {
                total_path_bytes = total_path_bytes.checked_add(native_path_len(&path)).ok_or(
                    PreferencesError::DocumentTooLarge {
                        maximum: MAX_DOCUMENT_BYTES,
                    },
                )?;
                if total_path_bytes > MAX_TOTAL_PATH_BYTES {
                    return Err(PreferencesError::DocumentTooLarge {
                        maximum: MAX_DOCUMENT_BYTES,
                    });
                }
                if recent.len() == MAX_RECENT_PROJECTS {
                    return Err(PreferencesError::TooManyRecentProjects {
                        maximum: MAX_RECENT_PROJECTS,
                    });
                }
                recent.push(path);
            }
        }
        // Validate the original history before folding older preferences.
        let mut projects = Self::default();
        for path in recent.into_iter().rev() {
            projects.record_opened(path)?;
        }
        Ok(projects)
    }

    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    /// Promote the project without downgrading its build and evict the oldest
    /// item when the bounded menu is full.
    pub fn record_opened(&mut self, path: PathBuf) -> Result<bool, PreferencesError> {
        validate_saved_path(&path)?;
        let (base, build) = project_build(&path);
        let existing = self.paths.iter().position(|item| {
            item.parent() == path.parent()
                && item.extension() == path.extension()
                && project_build(item).0 == base
        });
        if let Some(index) = existing {
            let current = &mut self.paths[index];
            if *current != path && project_build(current).1 <= build {
                *current = path;
            } else if index == 0 {
                return Ok(false);
            }
            self.paths[..=index].rotate_right(1);
        } else {
            self.paths.insert(0, path);
            self.paths.truncate(MAX_RECENT_PROJECTS);
        }
        while total_native_path_bytes(&self.paths) > MAX_TOTAL_PATH_BYTES {
            self.paths.pop();
        }
        Ok(true)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecentProjectsDocument {
    version: u32,
    paths: Vec<StoredPath>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    open_most_recent_on_startup: bool,
}

impl VersionedDocument for RecentProjectsDocument {
    fn version(&self) -> u32 {
        self.version
    }
}

/// Load recent project paths. Missing settings are empty; malformed files are
/// returned as errors without modification.
pub fn load_recent_projects(path: &Path) -> Result<RecentProjects, PreferencesError> {
    load_versioned::<RecentProjectsDocument, _>(path, RecentProjects::default, |document| {
        let paths = document
            .paths
            .into_iter()
            .map(StoredPath::into_path)
            .collect::<Result<Vec<_>, _>>()?;
        let mut recent = RecentProjects::new(paths)?;
        recent.open_most_recent_on_startup = document.open_most_recent_on_startup;
        Ok(recent)
    })
}

/// Atomically save the recent-project document without replacing malformed or
/// future-version settings.
pub fn save_recent_projects(path: &Path, recent: &RecentProjects) -> Result<(), PreferencesError> {
    let paths = recent
        .paths
        .iter()
        .map(|path| {
            validate_saved_path(path)?;
            StoredPath::from_path(path)
        })
        .collect::<Result<Vec<_>, PreferencesError>>()?;
    let document = RecentProjectsDocument {
        version: DOCUMENT_VERSION,
        open_most_recent_on_startup: recent.open_most_recent_on_startup,
        paths,
    };
    save_versioned(
        path,
        |existing| load_recent_projects(existing).map(|_| ()),
        &document,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::TestDirectory;
    use std::fs;

    #[test]
    fn recent_projects_keep_highest_build_at_most_recent_position() {
        let mut recent = RecentProjects::new(
            [
                "/mix.v2_b2.hex",
                "/other.hex",
                "/mix.v2_b10.hex",
                "/mix.v2.hex",
                "/else/mix.v2_b3.hex",
                "/mix.v2_b3x.hex",
            ]
            .map(PathBuf::from),
        )
        .unwrap();
        assert_eq!(
            recent.paths(),
            [
                "/mix.v2_b10.hex",
                "/other.hex",
                "/else/mix.v2_b3.hex",
                "/mix.v2_b3x.hex"
            ]
            .map(PathBuf::from)
        );
        assert!(!recent.record_opened("/mix.v2_b1.hex".into()).unwrap());
        recent.record_opened("/other.hex".into()).unwrap();
        assert!(recent.record_opened("/mix.v2_b2.hex".into()).unwrap());
        assert_eq!(recent.paths()[0], Path::new("/mix.v2_b10.hex"));
        for build in 11..25 {
            recent
                .record_opened(format!("/mix.v2_b{build}.hex").into())
                .unwrap();
        }
        assert_eq!(recent.paths().len(), 4);
        assert_eq!(recent.paths()[0], Path::new("/mix.v2_b24.hex"));
        assert_eq!(recent.paths()[1], Path::new("/other.hex"));
    }

    #[test]
    fn recent_projects_promote_exact_paths_deduplicate_and_evict_oldest() {
        let mut recent = RecentProjects::default();
        for index in 0..=MAX_RECENT_PROJECTS {
            assert!(
                recent
                    .record_opened(PathBuf::from(format!("/project-{index}.hex")))
                    .expect("record opened path")
            );
        }
        assert_eq!(recent.paths().len(), MAX_RECENT_PROJECTS);
        assert_eq!(recent.paths()[0], PathBuf::from("/project-10.hex"));
        assert_eq!(
            recent.paths()[MAX_RECENT_PROJECTS - 1],
            PathBuf::from("/project-1.hex")
        );
        assert!(
            recent
                .record_opened(PathBuf::from("/project-5.hex"))
                .expect("promote existing path")
        );
        assert_eq!(recent.paths()[0], PathBuf::from("/project-5.hex"));
        assert_eq!(recent.paths().len(), MAX_RECENT_PROJECTS);
        assert!(
            !recent
                .record_opened(PathBuf::from("/project-5.hex"))
                .expect("same most-recent path is unchanged")
        );
        assert_eq!(recent.paths()[0], PathBuf::from("/project-5.hex"));
        assert!(matches!(
            RecentProjects::new([PathBuf::from("/bad\0project.hex")]),
            Err(PreferencesError::InvalidDocument(_))
        ));
        assert!(matches!(
            recent.record_opened(PathBuf::from("/bad\0project.hex")),
            Err(PreferencesError::InvalidDocument(_))
        ));
    }

    #[test]
    fn recent_project_promotion_evicts_oldest_to_keep_combined_path_bytes_bounded() {
        let long_a = PathBuf::from(format!("/{}", "a".repeat(4_090)));
        let long_b = PathBuf::from(format!("/{}", "b".repeat(4_090)));
        let mut recent = RecentProjects::new([long_a.clone(), PathBuf::from("/short.hex")])
            .expect("initial recent projects");
        recent
            .record_opened(long_b.clone())
            .expect("promote valid long path");
        assert_eq!(
            recent.paths(),
            &[long_b.clone(), long_a.clone(), PathBuf::from("/short.hex")]
        );
        recent
            .record_opened(PathBuf::from("/new.hex"))
            .expect("promote short path");
        assert_eq!(recent.paths(), &[PathBuf::from("/new.hex"), long_b, long_a]);
    }

    #[test]
    fn startup_choice_survives_history_updates() {
        let directory = TestDirectory::new("hex-recent-projects");
        let path = directory.0.join("recent-projects.json");
        fs::write(&path, br#"{"version":1,"paths":[]}"#).unwrap();
        assert!(
            !load_recent_projects(&path)
                .unwrap()
                .open_most_recent_on_startup
        );
        fs::write(
            &path,
            br#"{"version":1,"paths":[],"open_most_recent_on_startup":true}"#,
        )
        .unwrap();
        let mut recent = load_recent_projects(&path).expect("enabled startup preference");
        recent.record_opened("/mix.hex".into()).unwrap();
        save_recent_projects(&path, &recent).unwrap();
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(saved["open_most_recent_on_startup"], true);
    }

    #[test]
    fn recent_projects_round_trip_paths_without_requiring_files_to_exist() {
        let directory = TestDirectory::new("hex-recent-projects");
        let config = directory.0.join("recent-projects.json");
        let recent = RecentProjects::new([
            PathBuf::from("/offline/session.hex"),
            PathBuf::from("/other/session.hex"),
        ])
        .expect("recent projects");
        save_recent_projects(&config, &recent).expect("save recent projects");
        assert_eq!(load_recent_projects(&config).expect("load recents"), recent);
    }

    #[cfg(unix)]
    #[test]
    fn recent_projects_preserve_non_utf8_path_bytes() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        let directory = TestDirectory::new("hex-recent-projects");
        let config = directory.0.join("recent-projects.json");
        let path = PathBuf::from(OsString::from_vec(b"/tmp/session-\xff.hex".to_vec()));
        let recent = RecentProjects::new([path]).expect("native path");
        save_recent_projects(&config, &recent).expect("save native path");
        assert_eq!(
            load_recent_projects(&config).expect("load native path"),
            recent
        );
    }

    #[test]
    fn recent_projects_refuse_to_overwrite_malformed_document() {
        let directory = TestDirectory::new("hex-recent-projects");
        let config = directory.0.join("recent-projects.json");
        let corrupt = b"not json";
        fs::write(&config, corrupt).expect("write malformed document");
        let mut recent = RecentProjects::default();
        recent
            .record_opened(PathBuf::from("/opened.hex"))
            .expect("record path");
        assert!(matches!(
            save_recent_projects(&config, &recent),
            Err(PreferencesError::InvalidDocument(_))
        ));
        assert_eq!(fs::read(&config).expect("read preserved document"), corrupt);
    }
}
