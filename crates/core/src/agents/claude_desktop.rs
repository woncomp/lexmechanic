//! Claude Desktop local-agent sessions.
//!
//! Desktop stores one `local_<uuid>.json` metadata record per session and keeps the Claude Code
//! transcript in an embedded `.claude/projects/session/` directory. The metadata owns the display
//! title and user-selected workspace; the transcript owns the messages and timestamps.

use super::{AgentAdapter, candidate, claude::ClaudeTranscript, jsonl, source};
use crate::model::*;
use anyhow::{Context, Result};
use serde::Deserialize;
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
};
use uuid::Uuid;

/// The Desktop local-agent catalog, normally under `%LOCALAPPDATA%\Claude-3p`.
pub fn default_home() -> Result<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .or_else(|| std::env::var_os("HOME"))
                .map(|home| PathBuf::from(home).join("AppData").join("Local"))
        })
        .context("Cannot locate the local application data directory; choose a Claude Desktop data directory")?;
    Ok(local.join("Claude-3p").join("local-agent-mode-sessions"))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DesktopMetadata {
    session_id: String,
    cli_session_id: String,
    title: Option<String>,
    #[serde(default)]
    user_selected_folders: Vec<String>,
}

#[derive(Clone, Debug, Default)]
struct DesktopRecord {
    title: Option<String>,
    workspace: Option<String>,
}

impl DesktopRecord {
    fn read(metadata: &DesktopMetadata) -> Self {
        let title = metadata
            .title
            .as_ref()
            .filter(|title| !title.trim().is_empty())
            .cloned();
        let folders: Vec<_> = metadata
            .user_selected_folders
            .iter()
            .map(|folder| folder.trim())
            .filter(|folder| !folder.is_empty())
            .map(|folder| folder.strip_prefix(r"\\?\").unwrap_or(folder))
            .collect();
        let workspace = (!folders.is_empty()).then(|| folders.join(" · "));
        Self { title, workspace }
    }
}

pub struct ClaudeDesktop {
    source: Source,
    records: Mutex<HashMap<String, DesktopRecord>>,
}

impl ClaudeDesktop {
    pub fn new(home: impl Into<PathBuf>) -> Result<Self> {
        Ok(Self {
            source: source(&home.into(), "claude-desktop")?,
            records: Mutex::new(HashMap::new()),
        })
    }

    /// Cached opens and reloads only need the embedded transcript, not the Desktop metadata.
    pub fn for_candidate(candidate: &Candidate) -> Result<Self> {
        let session = candidate
            .events_path
            .parent()
            .context("Invalid Claude Desktop transcript location")?;
        anyhow::ensure!(
            session.file_name().is_some_and(|name| name == "session"),
            "Invalid Claude Desktop transcript location"
        );
        let projects = session
            .parent()
            .context("Invalid Claude Desktop transcript location")?;
        anyhow::ensure!(
            projects.file_name().is_some_and(|name| name == "projects"),
            "Invalid Claude Desktop transcript location"
        );
        let claude = projects
            .parent()
            .context("Invalid Claude Desktop transcript location")?;
        anyhow::ensure!(
            claude.file_name().is_some_and(|name| name == ".claude"),
            "Invalid Claude Desktop transcript location"
        );
        let root = claude
            .parent()
            .and_then(Path::parent)
            .and_then(Path::parent)
            .and_then(Path::parent)
            .context("Invalid Claude Desktop transcript location")?;
        let adapter = Self::new(root)?;
        anyhow::ensure!(
            adapter.source.id == candidate.key.source,
            "Claude Desktop source location changed"
        );
        Ok(adapter)
    }

    fn record(&self, native: &str) -> Result<DesktopRecord> {
        self.records
            .lock()
            .map_err(|_| anyhow::anyhow!("Claude Desktop metadata reader failed"))?
            .get(native)
            .cloned()
            .context("Claude Desktop session is no longer registered")
    }

    fn apply_record(session: &mut Session, record: DesktopRecord) {
        if let Some(title) = record.title {
            session.name = title;
        }
        session.workspace = record.workspace.or_else(|| session.workspace.take());
    }
}

fn metadata_ids(metadata: &DesktopMetadata) -> Result<(String, Uuid, Uuid)> {
    let raw = metadata
        .session_id
        .strip_prefix("local_")
        .context("Claude Desktop session id has no local_ prefix")?;
    let desktop = Uuid::parse_str(raw).context("Invalid Claude Desktop session id")?;
    let cli = Uuid::parse_str(&metadata.cli_session_id)
        .context("Invalid Claude Desktop CLI session id")?;
    Ok((format!("local_{}", desktop.hyphenated()), desktop, cli))
}

impl AgentAdapter for ClaudeDesktop {
    fn source(&self) -> &Source {
        &self.source
    }

    fn discover(&self, cancel: &Cancellation) -> Result<Discovery> {
        let mut diagnostics = Vec::new();
        let mut kept: HashMap<String, (Candidate, DesktopRecord)> = HashMap::new();
        for account in fs::read_dir(&self.source.root)
            .into_iter()
            .flatten()
            .flatten()
        {
            if !account.path().is_dir() {
                continue;
            }
            for bucket in fs::read_dir(account.path()).into_iter().flatten().flatten() {
                if !bucket.path().is_dir() {
                    continue;
                }
                for entry in fs::read_dir(bucket.path()).into_iter().flatten().flatten() {
                    cancel.check()?;
                    let metadata_path = entry.path();
                    let is_metadata = metadata_path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with("local_") && name.ends_with(".json"));
                    if !is_metadata {
                        continue;
                    }
                    let located = (|| -> Result<(String, Candidate, DesktopRecord)> {
                        let bytes = fs::read(&metadata_path).with_context(|| {
                            format!(
                                "Cannot read Claude Desktop metadata {}",
                                metadata_path.display()
                            )
                        })?;
                        let metadata: DesktopMetadata = serde_json::from_slice(&bytes)
                            .with_context(|| {
                                format!(
                                    "Cannot parse Claude Desktop metadata {}",
                                    metadata_path.display()
                                )
                            })?;
                        let (native, desktop, cli) = metadata_ids(&metadata)?;
                        let short = desktop.hyphenated().to_string()[..8].to_owned();
                        let transcript = bucket
                            .path()
                            .join(short)
                            .join(".claude")
                            .join("projects")
                            .join("session")
                            .join(format!("{}.jsonl", cli.hyphenated()));
                        let mut found =
                            candidate(&self.source, native.clone(), &transcript, ReadMode::Append)?;
                        // Version 1 reads the Desktop title and selected folders from metadata.
                        found.summary_version = Some(1);
                        Ok((native, found, DesktopRecord::read(&metadata)))
                    })();
                    match located {
                        Ok((native, found, record)) => match kept.get(&native) {
                            Some((existing, _)) if existing.modified_ns >= found.modified_ns => {
                                diagnostics.push(Diagnostic {
                                        path: found.events_path.clone(),
                                        offset: None,
                                        description: format!(
                                            "A newer Desktop transcript with the same session id is already listed; {} is skipped",
                                            found.events_path.display()
                                        ),
                                    });
                            }
                            Some((existing, _)) => {
                                diagnostics.push(Diagnostic {
                                        path: existing.events_path.clone(),
                                        offset: None,
                                        description: format!(
                                            "A newer Desktop transcript with the same session id replaces it; {} is skipped",
                                            existing.events_path.display()
                                        ),
                                    });
                                kept.insert(native, (found, record));
                            }
                            None => {
                                kept.insert(native, (found, record));
                            }
                        },
                        Err(error) => diagnostics.push(Diagnostic {
                            path: metadata_path,
                            offset: None,
                            description: format!("{error:#}"),
                        }),
                    }
                }
            }
        }
        let mut candidates = Vec::with_capacity(kept.len());
        let mut records = HashMap::with_capacity(kept.len());
        for (native, (found, record)) in kept {
            candidates.push(found);
            records.insert(native, record);
        }
        candidates
            .sort_unstable_by(|a, b| b.modified_ns.cmp(&a.modified_ns).then(a.key.cmp(&b.key)));
        *self
            .records
            .lock()
            .map_err(|_| anyhow::anyhow!("Claude Desktop metadata reader failed"))? = records;
        Ok(Discovery {
            candidates,
            diagnostics,
            reclassified: Vec::new(),
        })
    }

    fn summarize(&self, candidate: &Candidate, cancel: &Cancellation) -> Result<Session> {
        let record = self.record(&candidate.key.native)?;
        let mut session =
            jsonl::summarize::<ClaudeTranscript>(candidate, &[], record.title.clone(), cancel)?;
        Self::apply_record(&mut session, record);
        Ok(session)
    }

    fn refresh(&self, session: &mut Session) -> Result<()> {
        let record = self.record(&session.candidate.key.native)?;
        Self::apply_record(session, record);
        Ok(())
    }

    fn read_batch(
        &self,
        candidate: &Candidate,
        cursor: u64,
        budget: usize,
        cancel: &Cancellation,
    ) -> Result<ReadBatch> {
        jsonl::read_batch::<ClaudeTranscript>(candidate, &[], cursor, budget, cancel, &mut ())
    }

    fn original_message(&self, candidate: &Candidate, cached: &Message) -> Result<String> {
        jsonl::original_message::<ClaudeTranscript>(candidate, &[], cached)
    }
}
