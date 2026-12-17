//! Persistent user settings.
//!
//! Secrets are deliberately absent: the server password comes from the
//! environment or is typed per run and is never written to disk.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    /// Last server URL.
    pub server: Option<String>,
    /// Last location directory.
    pub directory: Option<String>,
    /// Session reopened at startup.
    pub last_session: Option<String>,
    /// Files panel visibility.
    pub files_open: bool,
}

/// `%APPDATA%\opaline\settings.json` on Windows, XDG config elsewhere.
pub fn path() -> PathBuf {
    let base = if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else {
        std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from)
    }
    .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
    .unwrap_or_else(std::env::temp_dir);
    base.join("opaline").join("settings.json")
}

impl Settings {
    /// Read the saved settings; `None` when the file is missing or invalid
    /// (a corrupt file must not prevent startup with defaults).
    pub fn load() -> Option<Self> {
        let text = std::fs::read_to_string(path()).ok()?;
        Self::from_json(&text)
    }

    pub fn save(&self) -> std::io::Result<()> {
        let p = path();
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(p, self.to_json())
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }

    pub fn from_json(text: &str) -> Option<Self> {
        serde_json::from_str(text).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_all_fields() {
        let s = Settings {
            server: Some("http://127.0.0.1:4196".into()),
            directory: Some(r"D:\work\proj".into()),
            last_session: Some("ses_123".into()),
            files_open: true,
        };
        assert_eq!(Settings::from_json(&s.to_json()), Some(s));
    }

    #[test]
    fn partial_and_malformed_json() {
        let s = Settings::from_json(r#"{"server": "http://x:1"}"#).unwrap();
        assert_eq!(s.server.as_deref(), Some("http://x:1"));
        assert_eq!(s.directory, None);
        assert!(!s.files_open);
        assert_eq!(Settings::from_json("not json"), None);
        assert_eq!(Settings::from_json("{}"), Some(Settings::default()));
    }

    #[test]
    fn no_secrets_are_persisted() {
        let json = Settings {
            server: Some("http://x".into()),
            ..Default::default()
        }
        .to_json();
        assert!(!json.to_lowercase().contains("password"));
        assert!(!json.to_lowercase().contains("token"));
    }

    #[test]
    fn path_is_under_opaline() {
        assert!(path().ends_with(std::path::Path::new("opaline").join("settings.json")));
    }
}
