//! Sessions created in the VS Code Agents window.
//!
//! The agent host (`globalStorage/agent-host.db`) catalogs every session with its title and
//! workspace, but the conversation lives in each driver's own transcript: Copilot CLI
//! `events.jsonl`, a Claude SDK `.jsonl` or a Codex rollout. One adapter instance serves one
//! driver, so each driver is its own agent with its own icon and its own source id.

mod catalog;

use super::{
    AgentAdapter, candidate,
    claude::{ClaudeTranscript, Ownership},
    codex::{Files, Rollout},
    copilot_cli, jsonl, source,
};
use crate::model::*;
use anyhow::{Context, Result};
use catalog::Entry;
use jsonl::Segment;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Mutex,
};

pub use catalog::catalog_path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Driver {
    Copilot,
    Claude,
    Codex,
}

impl Driver {
    pub const ALL: [Driver; 3] = [Driver::Copilot, Driver::Claude, Driver::Codex];

    pub fn agent(self) -> &'static str {
        match self {
            Self::Copilot => "vscode-agents-copilot",
            Self::Claude => "vscode-agents-claude",
            Self::Codex => "vscode-agents-codex",
        }
    }

    pub fn from_agent(agent: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|driver| driver.agent() == agent)
    }

    /// The provider name the agent host files its sessions under.
    fn provider(self) -> &'static str {
        match self {
            Self::Copilot => "copilotcli",
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }
}

/// Where each driver keeps its own data.
#[derive(Clone, Debug)]
pub struct Homes {
    pub copilot: PathBuf,
    pub claude: PathBuf,
    pub codex: PathBuf,
}

impl Homes {
    pub fn detect() -> Result<Self> {
        Ok(Self {
            copilot: copilot_cli::default_home()?,
            // Both Claude adapters resolve the home the same way, so they cannot diverge.
            claude: super::claude::default_home()?,
            codex: super::codex::default_home()?,
        })
    }
}

#[derive(Clone, Default)]
struct Record {
    title: Option<String>,
    workspace: Option<String>,
}

/// Which Claude transcripts the agent host's own sessions already own: native Claude discovery
/// must not list them again. Visible host sessions keep owning theirs (cached native rows move
/// to the host's key); deleted host sessions keep owning theirs silently; sessions the host
/// merely discovered on disk own nothing.
pub fn claude_ownership(user_root: &Path) -> Result<Ownership> {
    let host = source(user_root, Driver::Claude.agent())?;
    let mut ownership = Ownership::default();
    for (sdk, session, tombstoned) in catalog::claude_sdk_sessions(user_root)? {
        ownership.owned.insert(sdk.clone());
        if !tombstoned {
            ownership.hosted.insert(
                sdk,
                SessionKey {
                    agent: Driver::Claude.agent().into(),
                    source: host.id.clone(),
                    native: session,
                },
            );
        }
    }
    Ok(ownership)
}

pub struct VsCodeAgents {
    source: Source,
    driver: Driver,
    homes: Homes,
    records: Mutex<HashMap<String, Record>>,
    codex: Files,
}

const MISSING: &str = "Local session transcript was not found";

impl VsCodeAgents {
    pub fn new(user_root: impl Into<PathBuf>, driver: Driver, homes: Homes) -> Result<Self> {
        Ok(Self {
            source: source(&user_root.into(), driver.agent())?,
            driver,
            codex: Files::new(homes.codex.clone()),
            homes,
            records: Mutex::new(HashMap::new()),
        })
    }

    /// A reader for an already-discovered session. It only needs the transcript, so it does not
    /// require the catalog or the original data directories to be present.
    pub fn for_candidate(candidate: &Candidate) -> Result<Self> {
        let driver = Driver::from_agent(&candidate.key.agent)
            .context("This agent provider is not installed")?;
        let root = candidate
            .events_path
            .parent()
            .context("Invalid VS Code Agents transcript location")?
            .to_owned();
        Ok(Self {
            source: Source {
                id: candidate.key.source.clone(),
                agent: candidate.key.agent.clone(),
                root,
            },
            driver,
            homes: Homes {
                copilot: PathBuf::new(),
                claude: PathBuf::new(),
                codex: PathBuf::new(),
            },
            codex: Files::new(PathBuf::new()),
            records: Mutex::new(HashMap::new()),
        })
    }

    /// The earlier files that a Codex rollout continues from; other drivers have none.
    fn base(&self, rollout: &Path) -> Result<Vec<Segment>> {
        match self.driver {
            Driver::Codex => Ok(self.codex.base(rollout, false)?.0),
            _ => Ok(Vec::new()),
        }
    }

    /// The catalog record for a session, when the agent host's catalog knows it.
    fn record_of(&self, native: &str) -> Result<Record> {
        Ok(self
            .records
            .lock()
            .map_err(|_| anyhow::anyhow!("VS Code Agents metadata reader failed"))?
            .get(native)
            .cloned()
            .unwrap_or_default())
    }

    /// The session's candidate, and a warning when its history could not be completed.
    fn build_candidate(
        &self,
        native: &str,
        path: &Path,
        rescan: bool,
    ) -> Result<(Candidate, Option<String>)> {
        match self.driver {
            Driver::Codex => self.codex.candidate(&self.source, native, path, rescan),
            _ => Ok((
                candidate(&self.source, native.to_owned(), path, ReadMode::Append)?,
                None,
            )),
        }
    }

    /// Transcripts by session id, plus the sessions another adapter already lists.
    fn transcripts(&self, entries: &[Entry]) -> (HashMap<String, PathBuf>, HashSet<String>) {
        let user_root = &self.source.root;
        let mut found = HashMap::new();
        let mut foreign = HashSet::new();
        match self.driver {
            Driver::Copilot => {
                for entry in entries {
                    let directory = self
                        .homes
                        .copilot
                        .join("session-state")
                        .join(entry.sdk_id.as_deref().unwrap_or(&entry.id));
                    let claimed = copilot_cli::WorkspaceMetadata::read(&directory)
                        .map(|metadata| !metadata.claimed_by_cli())
                        .unwrap_or(true);
                    let events = directory.join("events.jsonl");
                    if !events.is_file() {
                        continue;
                    }
                    if claimed {
                        found.insert(entry.id.clone(), events);
                    } else {
                        foreign.insert(entry.id.clone());
                    }
                }
            }
            Driver::Claude => {
                let files = catalog::claude_transcripts(&self.homes.claude);
                for entry in entries {
                    if let Some(path) = entry.sdk_id.as_ref().and_then(|sdk| files.get(sdk)) {
                        found.insert(entry.id.clone(), path.clone());
                    }
                }
            }
            Driver::Codex => {
                // Each discovery starts from what is on disk now.
                let Ok(rollouts) = self.codex.rescan() else {
                    return (found, foreign);
                };
                for entry in entries {
                    let Some(thread) = catalog::codex_thread(user_root, &entry.id) else {
                        continue;
                    };
                    // The newest page holds the thread's latest history; `base` finds the rest.
                    if let Some(path) = rollouts.heads.get(&thread) {
                        found.insert(entry.id.clone(), path.clone());
                    }
                }
            }
        }
        (found, foreign)
    }

    fn unavailable(candidate: &Candidate, record: Record) -> Session {
        let mut session = Session::unreadable(candidate.clone(), MISSING.into());
        if let Some(title) = record.title {
            session.name = title;
        }
        session.workspace = record.workspace;
        session
    }
}

impl AgentAdapter for VsCodeAgents {
    fn source(&self) -> &Source {
        &self.source
    }

    fn probe(&self, previous: &Candidate, cancel: &Cancellation) -> Result<Candidate> {
        cancel.check()?;
        // A missing transcript is represented by the catalog file, which must never be read as one.
        anyhow::ensure!(is_transcript(&previous.events_path), MISSING);
        Ok(self
            .build_candidate(&previous.key.native, &previous.events_path, true)?
            .0)
    }

    fn discover(&self, cancel: &Cancellation) -> Result<Discovery> {
        let entries = catalog::entries(&self.source.root, self.driver, cancel)?;
        let mut diagnostics = Vec::new();
        let (transcripts, foreign) = self.transcripts(&entries);
        let mut records = HashMap::new();
        let mut candidates = Vec::new();
        for entry in entries {
            cancel.check()?;
            // Sessions the Copilot CLI adapter owns, and empty stubs, are not worth a row.
            if foreign.contains(&entry.id)
                || (entry.title.is_none() && !transcripts.contains_key(&entry.id))
            {
                continue;
            }
            let found = match transcripts.get(&entry.id) {
                Some(path) => {
                    self.build_candidate(&entry.id, path, false)
                        .map(|(found, warning)| {
                            diagnostics.extend(warning.map(|description| Diagnostic {
                                path: path.clone(),
                                offset: None,
                                description,
                            }));
                            found
                        })
                }
                // The catalog outlives deleted transcripts; keep the row but mark it unreadable.
                None => candidate(
                    &self.source,
                    entry.id.clone(),
                    &catalog::catalog_path(&self.source.root),
                    ReadMode::Snapshot,
                )
                .map(|mut missing| {
                    missing.size = 0;
                    missing.file_identity = None;
                    missing.modified_ns = i128::from(entry.modified_ms) * 1_000_000;
                    missing
                }),
            };
            match found {
                Ok(found) => {
                    candidates.push(found);
                    records.insert(
                        entry.id,
                        Record {
                            title: entry.title,
                            workspace: entry.workspace,
                        },
                    );
                }
                Err(error) => diagnostics.push(Diagnostic {
                    path: catalog::catalog_path(&self.source.root),
                    offset: None,
                    description: format!("{error:#}"),
                }),
            }
        }
        *self
            .records
            .lock()
            .map_err(|_| anyhow::anyhow!("VS Code Agents metadata reader failed"))? = records;
        candidates
            .sort_unstable_by(|a, b| b.modified_ns.cmp(&a.modified_ns).then(a.key.cmp(&b.key)));
        Ok(Discovery {
            candidates,
            diagnostics,
            reclassified: Vec::new(),
        })
    }

    fn summarize(&self, candidate: &Candidate, cancel: &Cancellation) -> Result<Session> {
        let record = self.record_of(&candidate.key.native)?;
        if candidate.size == 0 && !is_transcript(&candidate.events_path) {
            return Ok(Self::unavailable(candidate, record));
        }
        let mut session = match self.driver {
            Driver::Copilot => copilot_cli::summarize_log(candidate, record.title, cancel)?,
            Driver::Claude => {
                jsonl::summarize::<ClaudeTranscript>(candidate, &[], record.title, cancel)?
            }
            Driver::Codex => {
                let base = self.base(&candidate.events_path)?;
                jsonl::summarize::<Rollout>(candidate, &base, record.title, cancel)?
            }
        };
        // The transcript knows the working directory in the same form as the other agents.
        session.workspace = session.workspace.or(record.workspace);
        Ok(session)
    }

    fn refresh(&self, session: &mut Session) -> Result<()> {
        let record = self.record_of(&session.candidate.key.native)?;
        if let Some(title) = record.title {
            session.name = title;
        }
        session.workspace = session.workspace.take().or(record.workspace);
        Ok(())
    }

    fn read_batch(
        &self,
        candidate: &Candidate,
        cursor: u64,
        budget: usize,
        cancel: &Cancellation,
    ) -> Result<ReadBatch> {
        match self.driver {
            Driver::Copilot => copilot_cli::read_log(candidate, cursor, budget, cancel),
            Driver::Claude => {
                jsonl::read_batch::<ClaudeTranscript>(
                    candidate,
                    &[],
                    cursor,
                    budget,
                    cancel,
                    &mut (),
                )
            }
            Driver::Codex => {
                let base = self.base(&candidate.events_path)?;
                let mut state = self.codex.turn_state(&candidate.events_path, cursor)?;
                let batch = jsonl::read_batch::<Rollout>(
                    candidate,
                    &base,
                    cursor,
                    budget,
                    cancel,
                    &mut state,
                );
                // The state now stands at the batch's end cursor, seeding the next resumed read.
                if let Ok(batch) = &batch {
                    self.codex
                        .keep_turn_state(&candidate.events_path, batch.cursor, &state);
                }
                batch
            }
        }
    }

    fn original_message(&self, candidate: &Candidate, cached: &Message) -> Result<String> {
        match self.driver {
            Driver::Copilot => copilot_cli::original_message(&candidate.events_path, cached),
            Driver::Claude => jsonl::original_message::<ClaudeTranscript>(candidate, &[], cached),
            Driver::Codex => {
                let base = self.base(&candidate.events_path)?;
                jsonl::original_message::<Rollout>(candidate, &base, cached)
            }
        }
    }
}

/// Transcripts are `.jsonl` / `.jsonl.zst`; the placeholder for a missing one is the catalog.
fn is_transcript(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension == "jsonl" || extension == "zst")
}
