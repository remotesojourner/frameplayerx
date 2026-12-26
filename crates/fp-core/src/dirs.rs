//! Folders for config, data and cache: the XDG ones, and on Windows those
//! under `%APPDATA%` and `%LOCALAPPDATA%` unless an XDG variable is set.

use std::path::PathBuf;

fn from_env(var: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// The user's home folder.
pub fn home() -> Option<PathBuf> {
    from_env(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
}

/// `$var`, else `windows` there and `fallback` in the home folder elsewhere.
fn xdg(var: &str, fallback: &str, windows: &str) -> PathBuf {
    from_env(var)
        .or_else(|| from_env(windows).filter(|_| cfg!(windows)))
        .unwrap_or_else(|| home().unwrap_or_else(|| PathBuf::from(".")).join(fallback))
}

/// `$XDG_CONFIG_HOME/frameplayerx` (settings, sources, credentials).
pub fn config_dir() -> PathBuf {
    xdg("XDG_CONFIG_HOME", ".config", "APPDATA").join("frameplayerx")
}

/// `$XDG_DATA_HOME/frameplayerx` (library database).
pub fn data_dir() -> PathBuf {
    xdg("XDG_DATA_HOME", ".local/share", "LOCALAPPDATA").join("frameplayerx")
}

/// `$XDG_CACHE_HOME/frameplayerx` (thumbnails, previews).
pub fn cache_dir() -> PathBuf {
    if cfg!(windows) && from_env("XDG_CACHE_HOME").is_none() {
        return data_dir().join("cache");
    }
    xdg("XDG_CACHE_HOME", ".cache", "LOCALAPPDATA").join("frameplayerx")
}

/// Default folder scanned for scripts when none sit next to the video
/// (DeoVR's convention).
pub fn interactive_dir() -> PathBuf {
    data_dir().join("Interactive")
}
