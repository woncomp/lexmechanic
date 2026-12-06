use anyhow::{Context, Result};
use lexmechanic_core::model::{Role, TimeMode};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub sources: Vec<PathBuf>,
    pub vscode_sources: Option<Vec<PathBuf>>,
    pub codex_sources: Option<Vec<PathBuf>>,
    /// Claude Code homes: `None` means the default home, an empty list disables native Claude.
    pub claude_sources: Option<Vec<PathBuf>>,
    /// Claude Desktop local-agent catalogs, independently configurable from Claude Code.
    pub claude_desktop_sources: Option<Vec<PathBuf>>,
    pub mode: TimeMode,
    pub dark: Option<bool>,
    pub font_size: Option<f32>,
    pub positions: HashMap<String, ReadingPosition>,
    pub column_widths: Vec<f32>,
    pub sidebar_width: Option<f32>,
    pub bookmarks: Vec<Bookmark>,
    /// Recently viewed sessions, newest first, with the last message activated in each.
    pub recents: Vec<RecentSession>,
    /// How many recently viewed sessions are kept; adjustable on the Settings tab.
    pub recent_limit: usize,
    /// Debug switch: also list sessions that are hidden by default because they have no
    /// assistant messages (see `Session::excluded_by_default`).
    pub show_excluded_sessions: bool,
}

/// How many recently viewed sessions are kept unless the user changes it.
const DEFAULT_RECENT_LIMIT: usize = 30;

impl Default for Settings {
    fn default() -> Self {
        Self {
            sources: Vec::new(),
            vscode_sources: None,
            codex_sources: None,
            claude_sources: None,
            claude_desktop_sources: None,
            mode: TimeMode::Latest,
            dark: None,
            font_size: None,
            positions: HashMap::new(),
            column_widths: Vec::new(),
            sidebar_width: None,
            bookmarks: Vec::new(),
            recents: Vec::new(),
            recent_limit: DEFAULT_RECENT_LIMIT,
            show_excluded_sessions: false,
        }
    }
}

/// A user bookmark on a single message, identified by its session and native message id so it
/// survives re-indexing (unlike SQLite rowids). `ordinal`, `role` and `preview` are captured at
/// bookmark time for display in the bookmark list.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Bookmark {
    pub session: String,
    pub message_id: String,
    pub ordinal: usize,
    pub role: Role,
    pub preview: String,
}

impl Default for Bookmark {
    fn default() -> Self {
        Self {
            session: String::new(),
            message_id: String::new(),
            ordinal: 0,
            role: Role::User,
            preview: String::new(),
        }
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ReadingPosition {
    pub message_id: String,
    pub block: usize,
    pub offset: f32,
    pub collapsed: Vec<String>,
}

/// A recently viewed session, identified by its storage key like bookmarks and reading
/// positions, together with the last message that was activated in it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RecentSession {
    pub key: String,
    /// When the session was last activated, as unix seconds in UTC.
    pub viewed_at: i64,
    /// Native id of the last activated message, kept with its role and short preview so the
    /// history can show what the reading stopped at and jump back to it.
    pub message_id: String,
    pub role: Role,
    pub preview: String,
}

impl Default for RecentSession {
    fn default() -> Self {
        Self {
            key: String::new(),
            viewed_at: 0,
            message_id: String::new(),
            role: Role::User,
            preview: String::new(),
        }
    }
}

pub fn load(path: &Path) -> Result<Settings> {
    match fs::read(path) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).context("Cannot parse saved application settings")
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Settings::default()),
        Err(error) => Err(error).context("Cannot read saved application settings"),
    }
}

pub fn save(path: &Path, settings: &Settings) -> Result<()> {
    let directory = path.parent().context("Settings path has no parent")?;
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    serde_json::to_writer_pretty(temporary.as_file_mut(), settings)?;
    temporary.as_file().sync_all()?;
    temporary
        .persist(path)
        .map_err(|error| error.error)
        .context("Cannot save application settings")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_written_before_claude_sources_default_to_the_claude_home() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("settings.json");
        fs::write(&path, br#"{"sources":[]}"#).unwrap();
        let settings = load(&path).unwrap();
        assert_eq!(settings.claude_sources, None);
        assert_eq!(settings.claude_desktop_sources, None);
        assert_eq!(settings.codex_sources, None);
    }

    #[test]
    fn explicit_empty_claude_sources_survive_a_save_and_load() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("settings.json");
        let settings = Settings {
            claude_sources: Some(Vec::new()),
            claude_desktop_sources: Some(Vec::new()),
            ..Default::default()
        };
        save(&path, &settings).unwrap();
        let loaded = load(&path).unwrap();
        assert_eq!(loaded.claude_sources, Some(Vec::new()));
        assert_eq!(loaded.claude_desktop_sources, Some(Vec::new()));
    }

    #[test]
    fn recents_survive_a_save_and_load() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("settings.json");
        let settings = Settings {
            recents: vec![
                RecentSession {
                    key: "claude:native:abc".into(),
                    viewed_at: 1_700_000_000,
                    message_id: "msg-9".into(),
                    role: Role::Assistant,
                    preview: "The index rebuild finished in 2.4s".into(),
                },
                RecentSession {
                    key: "codex:native:def".into(),
                    viewed_at: 1_699_999_999,
                    message_id: "msg-4".into(),
                    role: Role::User,
                    preview: "Why does the scan skip empty sessions?".into(),
                },
            ],
            ..Default::default()
        };
        save(&path, &settings).unwrap();
        let loaded = load(&path).unwrap();
        assert_eq!(loaded.recents, settings.recents);
        assert_eq!(loaded.recent_limit, 30);
    }

    #[test]
    fn a_settings_file_without_a_recent_limit_defaults_to_thirty() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("settings.json");
        fs::write(&path, br#"{"sources":[]}"#).unwrap();
        let loaded = load(&path).unwrap();
        assert_eq!(loaded.recent_limit, 30);
        assert!(loaded.recents.is_empty());
    }
}
