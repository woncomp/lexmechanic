use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::{
    cmp::Ordering,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering as AtomicOrdering},
    },
};

#[derive(Clone, Debug, Default)]
pub struct Cancellation(Arc<AtomicBool>);

impl Cancellation {
    pub fn cancel(&self) {
        self.0.store(true, AtomicOrdering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(AtomicOrdering::Relaxed)
    }

    pub fn check(&self) -> anyhow::Result<()> {
        anyhow::ensure!(!self.is_cancelled(), "Operation cancelled");
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd, Serialize, Deserialize)]
pub struct SessionKey {
    pub agent: String,
    pub source: String,
    pub native: String,
}

impl SessionKey {
    pub fn storage_key(&self) -> String {
        format!("{}:{}:{}", self.agent, self.source, self.native)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MessageTime {
    #[default]
    Pending,
    Known(DateTime<Utc>),
    Missing,
    Invalid,
}

impl MessageTime {
    pub fn parse(value: Option<&str>) -> Self {
        match value.filter(|value| !value.trim().is_empty()) {
            None => Self::Missing,
            Some(value) => match DateTime::parse_from_rfc3339(value) {
                Ok(time) => Self::Known(time.with_timezone(&Utc)),
                Err(_) => Self::Invalid,
            },
        }
    }

    pub fn value(&self) -> Option<DateTime<Utc>> {
        match self {
            Self::Known(time) => Some(*time),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum TimeMode {
    #[default]
    Latest,
    FirstAssistant,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Source {
    pub id: String,
    pub agent: String,
    pub root: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candidate {
    pub key: SessionKey,
    pub events_path: PathBuf,
    pub size: u64,
    pub modified_ns: i128,
    #[serde(default)]
    pub file_identity: Option<u128>,
    #[serde(default)]
    pub read_mode: ReadMode,
    /// Adapter-specific version of the metadata extracted by `summarize`. Changing it makes an
    /// unchanged transcript produce a fresh summary without invalidating its message index.
    #[serde(default)]
    pub summary_version: Option<u32>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReadMode {
    #[default]
    Append,
    Snapshot,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub candidate: Candidate,
    pub name: String,
    pub workspace: Option<String>,
    pub created: MessageTime,
    pub latest: MessageTime,
    pub first_assistant: MessageTime,
    pub indexed: bool,
    pub available: bool,
    #[serde(default)]
    pub content_error: Option<String>,
    /// Assistant messages of the main conversation, counted from the index once it
    /// reached the end of the transcript. Unknown (zero) before that.
    #[serde(default)]
    pub assistant_messages: usize,
    /// Session-level consumption, known once indexing reached the end (or from the
    /// driver's own bookkeeping).
    #[serde(default)]
    pub usage: Option<SessionUsage>,
}

impl Session {
    pub fn unreadable(candidate: Candidate, reason: String) -> Self {
        Self {
            name: candidate.key.native.chars().take(8).collect(),
            candidate,
            workspace: None,
            created: MessageTime::Missing,
            latest: MessageTime::Missing,
            first_assistant: MessageTime::Missing,
            indexed: false,
            available: false,
            content_error: Some(reason),
            assistant_messages: 0,
            usage: None,
        }
    }

    /// Whether the session list hides the session by default. Only a fully indexed session
    /// is known to have no assistant messages; while indexing is under way the count is
    /// still unknown, so such sessions stay listed until their transcript ends.
    pub fn excluded_by_default(&self) -> bool {
        self.indexed && self.assistant_messages == 0
    }

    /// Why [`Session::excluded_by_default`] holds, for display in the session info card.
    pub fn exclusion_reason(&self) -> &'static str {
        "0 assistant messages"
    }

    pub fn time(&self, mode: TimeMode) -> Option<DateTime<Utc>> {
        match mode {
            TimeMode::Latest => self.latest.value().or_else(|| {
                (!matches!(self.latest, MessageTime::Pending))
                    .then(|| self.created.value())
                    .flatten()
            }),
            TimeMode::FirstAssistant => self.first_assistant.value(),
        }
    }

    pub fn compare(&self, other: &Self, mode: TimeMode) -> Ordering {
        other
            .time(mode)
            .cmp(&self.time(mode))
            .then_with(|| self.candidate.key.cmp(&other.candidate.key))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Role {
    User,
    Assistant,
}

impl Role {
    pub fn label(self) -> &'static str {
        match self {
            Self::User => "User",
            Self::Assistant => "Assistant",
        }
    }
}

/// Token consumption behind a message or a whole session, as the transcript records it.
/// Every field is absent when the driver does not record it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageUsage {
    /// Total prompt tokens, including any cached portion.
    pub input: Option<u64>,
    /// The prompt tokens served from the provider cache.
    pub input_cached: Option<u64>,
    /// The prompt tokens newly written to the provider cache.
    pub input_cache_write: Option<u64>,
    /// Completion tokens, including reasoning output.
    pub output: Option<u64>,
    /// The reasoning share of `output`.
    pub output_reasoning: Option<u64>,
}

impl MessageUsage {
    /// Field-wise sum of two usages; absent fields pass through.
    pub fn add(self, other: &MessageUsage) -> MessageUsage {
        fn add(a: Option<u64>, b: Option<u64>) -> Option<u64> {
            match (a, b) {
                (None, None) => None,
                (a, b) => Some(a.unwrap_or(0).saturating_add(b.unwrap_or(0))),
            }
        }
        MessageUsage {
            input: add(self.input, other.input),
            input_cached: add(self.input_cached, other.input_cached),
            input_cache_write: add(self.input_cache_write, other.input_cache_write),
            output: add(self.output, other.output),
            output_reasoning: add(self.output_reasoning, other.output_reasoning),
        }
    }
}

/// Session-level consumption for the info card: token totals plus the credit figures a
/// driver records about the whole session.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionUsage {
    pub tokens: MessageUsage,
    /// Copilot's recorded nano-AIU for the session.
    pub aiu: Option<u64>,
    /// Copilot's recorded premium request count for the session.
    pub premium_requests: Option<u64>,
}

/// The model behind a message, as the transcript records it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageModel {
    pub name: String,
    pub effort: Option<String>,
}

impl MessageModel {
    /// The display form: `name (effort)`, or just `name`.
    pub fn label(&self) -> String {
        match &self.effort {
            Some(effort) => format!("{} ({})", self.name, effort),
            None => self.name.clone(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    pub role: Role,
    pub time: MessageTime,
    pub content: String,
    pub attachments: Vec<serde_json::Value>,
    pub offset: u64,
    pub end: u64,
    /// The model that produced this message, when its transcript records one.
    #[serde(default)]
    pub model: Option<MessageModel>,
    /// The consumption of the span this message ends, when its transcript records it.
    #[serde(default)]
    pub usage: Option<MessageUsage>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Diagnostic {
    pub path: PathBuf,
    pub offset: Option<u64>,
    pub description: String,
}

pub struct Discovery {
    pub candidates: Vec<Candidate>,
    pub diagnostics: Vec<Diagnostic>,
    pub reclassified: Vec<ReclassifiedSession>,
}

#[derive(Clone, Debug)]
pub struct ReclassifiedSession {
    pub previous: SessionKey,
    pub current: SessionKey,
}

#[derive(Debug)]
pub struct ReadBatch {
    pub messages: Vec<Message>,
    pub cursor: u64,
    pub eof: bool,
    pub incomplete_tail: bool,
    pub diagnostics: Vec<Diagnostic>,
}
