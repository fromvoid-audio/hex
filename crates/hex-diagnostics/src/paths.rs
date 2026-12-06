//! Centralized platform application-support, state, and log directory resolution.
//!
//! Shared across `hex-diagnostics`, `hex-preferences`, and `hex-report` so all
//! Hex support services follow one consistent platform convention.

use std::{
    env,
    ffi::OsString,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlatformPaths {
    MacOs,
    Windows,
    OtherUnix,
}

impl PlatformPaths {
    pub const fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(windows) {
            Self::Windows
        } else {
            Self::OtherUnix
        }
    }
}

/// Resolve the user's home directory from standard platform environment variables.
pub fn home_dir() -> Option<PathBuf> {
    let raw = if cfg!(windows) {
        env::var_os("USERPROFILE")
            .filter(|value| !value.is_empty())
            .or_else(|| env::var_os("HOME").filter(|value| !value.is_empty()))
    } else {
        env::var_os("HOME").filter(|value| !value.is_empty())
    };
    raw.map(PathBuf::from)
}

/// Centralized application support directory derived from an explicit home path.
///
/// - macOS: `<home>/Library/Application Support/hex`
/// - Windows: `<home>/AppData/Roaming/hex`
/// - Linux / other Unix: `<home>/.local/share/hex`
pub fn app_support_dir_from(home: &Path) -> PathBuf {
    app_support_dir_from_for_platform(PlatformPaths::current(), home)
}

pub fn app_support_dir_from_for_platform(platform: PlatformPaths, home: &Path) -> PathBuf {
    match platform {
        PlatformPaths::MacOs => home.join("Library").join("Application Support").join("hex"),
        PlatformPaths::Windows => home.join("AppData").join("Roaming").join("hex"),
        PlatformPaths::OtherUnix => home.join(".local").join("share").join("hex"),
    }
}

/// Resolve the application support directory from explicit environment values.
pub fn app_support_dir_for_platform(
    platform: PlatformPaths,
    home: Option<OsString>,
    user_profile: Option<OsString>,
    app_data: Option<OsString>,
    xdg_data_home: Option<OsString>,
) -> Result<PathBuf, String> {
    match platform {
        PlatformPaths::MacOs => {
            let home = home
                .filter(|value| !value.is_empty())
                .ok_or_else(|| "home directory is unavailable".to_owned())?;
            Ok(app_support_dir_from_for_platform(
                platform,
                Path::new(&home),
            ))
        }
        PlatformPaths::Windows => {
            if let Some(appdata) = app_data.filter(|value| !value.is_empty()) {
                return Ok(PathBuf::from(appdata).join("hex"));
            }
            let base = user_profile
                .filter(|value| !value.is_empty())
                .or_else(|| home.filter(|value| !value.is_empty()))
                .ok_or_else(|| "home directory is unavailable".to_owned())?;
            Ok(app_support_dir_from_for_platform(
                platform,
                Path::new(&base),
            ))
        }
        PlatformPaths::OtherUnix => {
            if let Some(xdg) = xdg_data_home
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
            {
                return Ok(xdg.join("hex"));
            }
            let home = home
                .filter(|value| !value.is_empty())
                .ok_or_else(|| "home directory is unavailable".to_owned())?;
            Ok(app_support_dir_from_for_platform(
                platform,
                Path::new(&home),
            ))
        }
    }
}

/// Resolve the application support directory for the current platform from explicit env values.
pub fn app_support_dir_with_env(
    home: Option<OsString>,
    user_profile: Option<OsString>,
    app_data: Option<OsString>,
    xdg_data_home: Option<OsString>,
) -> Result<PathBuf, String> {
    app_support_dir_for_platform(
        PlatformPaths::current(),
        home,
        user_profile,
        app_data,
        xdg_data_home,
    )
}

/// Resolve the application support directory from standard platform environment variables.
pub fn app_support_dir() -> Result<PathBuf, String> {
    app_support_dir_with_env(
        env::var_os("HOME"),
        env::var_os("USERPROFILE"),
        env::var_os("APPDATA"),
        env::var_os("XDG_DATA_HOME"),
    )
}

/// Resolve the persistent application state directory (e.g. report outbox, Linux XDG state).
///
/// - macOS: `<HOME>/Library/Application Support/hex`
/// - Windows: `%APPDATA%\hex` (fallback `%USERPROFILE%\AppData\Roaming\hex` / `<HOME>\AppData\Roaming\hex`)
/// - Linux / other Unix: `$XDG_STATE_HOME/hex` (when absolute), else `<HOME>/.local/state/hex`
pub fn app_state_dir_for_platform(
    platform: PlatformPaths,
    home: Option<OsString>,
    user_profile: Option<OsString>,
    app_data: Option<OsString>,
    xdg_state_home: Option<OsString>,
) -> Result<PathBuf, String> {
    match platform {
        PlatformPaths::MacOs | PlatformPaths::Windows => {
            app_support_dir_for_platform(platform, home, user_profile, app_data, None)
        }
        PlatformPaths::OtherUnix => {
            if let Some(xdg) = xdg_state_home
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
            {
                return Ok(xdg.join("hex"));
            }
            let home = home
                .filter(|value| !value.is_empty())
                .ok_or_else(|| "home directory is unavailable".to_owned())?;
            Ok(PathBuf::from(home).join(".local").join("state").join("hex"))
        }
    }
}

/// Resolve the persistent application state directory from standard platform environment variables.
pub fn app_state_dir() -> Result<PathBuf, String> {
    app_state_dir_for_platform(
        PlatformPaths::current(),
        env::var_os("HOME"),
        env::var_os("USERPROFILE"),
        env::var_os("APPDATA"),
        env::var_os("XDG_STATE_HOME"),
    )
}

/// Resolve the default session log directory from explicit environment values.
///
/// - macOS: `<HOME>/Library/Logs/hex`
/// - Windows: `%APPDATA%\hex\logs` (fallback `%USERPROFILE%\AppData\Roaming\hex\logs` / `<HOME>\AppData\Roaming\hex\logs`)
/// - Linux / other Unix: `$XDG_STATE_HOME/hex/logs` (when absolute), else `<HOME>/.local/state/hex/logs`
pub fn logs_dir_for_platform(
    platform: PlatformPaths,
    home: Option<OsString>,
    user_profile: Option<OsString>,
    app_data: Option<OsString>,
    xdg_state_home: Option<OsString>,
) -> Result<PathBuf, String> {
    match platform {
        PlatformPaths::MacOs => {
            let home = home
                .filter(|value| !value.is_empty())
                .ok_or_else(|| "home directory is unavailable".to_owned())?;
            Ok(PathBuf::from(home).join("Library").join("Logs").join("hex"))
        }
        PlatformPaths::Windows | PlatformPaths::OtherUnix => {
            app_state_dir_for_platform(platform, home, user_profile, app_data, xdg_state_home)
                .map(|dir| dir.join("logs"))
        }
    }
}

/// Resolve the default session log directory for the current platform from explicit env values.
pub fn logs_dir_from(
    home: Option<OsString>,
    user_profile: Option<OsString>,
    app_data: Option<OsString>,
    xdg_state_home: Option<OsString>,
) -> Result<PathBuf, String> {
    logs_dir_for_platform(
        PlatformPaths::current(),
        home,
        user_profile,
        app_data,
        xdg_state_home,
    )
}

/// Resolve the default session log directory from standard platform environment variables.
pub fn logs_dir() -> Result<PathBuf, String> {
    logs_dir_from(
        env::var_os("HOME"),
        env::var_os("USERPROFILE"),
        env::var_os("APPDATA"),
        env::var_os("XDG_STATE_HOME"),
    )
}
