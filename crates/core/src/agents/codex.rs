//! Codex sessions: `rollout-<time>-<thread>[_<page>].jsonl[.zst]` under `sessions/Y/M/D/` and
//! `archived_sessions/` of the Codex home.
//!
//! The rollout format and the page chain are shared with the VS Code Agents adapter, which reads
//! the rollouts of sessions created in the Agents window; this adapter lists the others.

use super::{
    AgentAdapter, candidate,
    copilot_cli::visible_content,
    jsonl::{self, Format, Header, Segment, is_compressed},
    open_read_only, source,
};
use crate::model::*;
use anyhow::{Context, Result};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

/// The `originator` of rollouts written for sessions created in the VS Code Agents window.
const AGENT_HOST: &str = "vscode_agent_host";

pub fn default_home() -> Result<PathBuf> {
    if let Some(home) = std::env::var_os("CODEX_HOME").filter(|value| !value.is_empty()) {
        return Ok(home.into());
    }
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"));
    home.map(|home| PathBuf::from(home).join(".codex"))
        .context("Cannot locate the user home directory; choose a Codex data directory")
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// The `item_completed` events carry exactly the user prompts and agent messages. The parallel
/// `response_item` records also hold injected AGENTS.md and developer text.
pub(super) struct Rollout;

fn item(record: &Value) -> Option<(Role, String, Vec<Value>)> {
    if record.get("type").and_then(Value::as_str)? != "event_msg" {
        return None;
    }
    let payload = record.get("payload")?;
    if payload.get("type").and_then(Value::as_str)? != "item_completed" {
        return None;
    }
    let item = payload.get("item")?;
    let role = match item.get("type").and_then(Value::as_str)? {
        "UserMessage" => Role::User,
        "AgentMessage" => Role::Assistant,
        _ => return None,
    };
    let mut text = Vec::new();
    let mut attachments = Vec::new();
    for part in item.get("content")?.as_array()? {
        match part.get("type").and_then(Value::as_str) {
            Some(kind) if kind.eq_ignore_ascii_case("text") => {
                text.extend(part.get("text").and_then(Value::as_str));
            }
            Some(kind @ ("local_image" | "image")) => {
                attachments.push(serde_json::json!({ "type": kind, "path": part.get("path") }));
            }
            _ => {}
        }
    }
    Some((role, text.join("\n\n"), attachments))
}

/// The model a `turn_context` record puts into effect for its turn. The reasoning effort lives
/// in the collaboration mode settings; older rollouts may carry neither field.
fn turn_model(record: &Value) -> Option<MessageModel> {
    let payload = record.get("payload")?;
    let name = payload
        .get("model")
        .and_then(Value::as_str)
        .filter(|name| !name.trim().is_empty())?;
    let effort = payload
        .pointer("/collaboration_mode/settings/reasoning_effort")
        .and_then(Value::as_str)
        .filter(|effort| !effort.trim().is_empty())
        .map(str::to_owned);
    Some(MessageModel {
        name: name.to_owned(),
        effort,
    })
}

/// The cumulative usage a `token_usage_record` reports for its turn; the last record of a
/// turn holds the whole turn's consumption.
fn turn_usage_of(record: &Value) -> Option<MessageUsage> {
    let usage = record.pointer("/payload/turn_token_usage")?;
    let input = usage.get("input_tokens").and_then(Value::as_u64);
    let cached = usage.get("cached_input_tokens").and_then(Value::as_u64);
    let written = usage.get("cache_write_input_tokens").and_then(Value::as_u64);
    let output = usage.get("output_tokens").and_then(Value::as_u64);
    let reasoning = usage.get("reasoning_output_tokens").and_then(Value::as_u64);
    (input.is_some() || output.is_some()).then(|| MessageUsage {
        input,
        input_cached: cached,
        input_cache_write: written,
        output,
        output_reasoning: reasoning,
    })
}

/// What a streaming read accumulates: the current turn's model, plus the turn boundaries
/// and per-turn usage a snapshot replay needs to attribute the turn consumption afterwards.
#[derive(Clone, Default)]
pub(super) struct TurnState {
    pub model: Option<MessageModel>,
    /// The byte offset and id of every `turn_context` seen, in stream order.
    pub turn_starts: Vec<(u64, String)>,
    /// The latest `turn_token_usage` seen per turn id; the last one is the whole turn.
    pub turn_usage: HashMap<String, MessageUsage>,
}

/// The model of the rollout turn being read, from its `turn_context` record.
pub(super) type TurnModel = Option<MessageModel>;

impl Format for Rollout {
    type State = TurnState;

    fn message(
        record: &Value,
        offset: u64,
        end: u64,
        state: &mut TurnState,
    ) -> Option<Message> {
        // A turn_context precedes each user turn; its model answers that turn's messages.
        if record.get("type").and_then(Value::as_str) == Some("turn_context") {
            state.model = turn_model(record);
            if let Some(turn_id) = record
                .pointer("/payload/turn_id")
                .and_then(Value::as_str)
            {
                state.turn_starts.push((offset, turn_id.to_owned()));
            }
            return None;
        }
        // Usage records trail their response; a snapshot replay collects them here and
        // attributes the whole turn afterwards. Resumed plain-file reads use an index.
        if record.get("type").and_then(Value::as_str) == Some("token_usage_record") {
            if let (Some(turn_id), Some(usage)) = (
                record.pointer("/payload/turn_id").and_then(Value::as_str),
                turn_usage_of(record),
            ) {
                state.turn_usage.insert(turn_id.to_owned(), usage);
            }
            return None;
        }
        let (role, raw, attachments) = item(record)?;
        let content = visible_content(&raw);
        if content.trim().is_empty() && attachments.is_empty() {
            return None;
        }
        Some(Message {
            // Agent message ids are long opaque tokens; the per-file ordinal is stable and short.
            id: record.get("ordinal").and_then(Value::as_u64).map_or_else(
                || format!("byte-{offset}"),
                |ordinal| format!("ordinal-{ordinal}"),
            ),
            role,
            time: MessageTime::parse(record.get("timestamp").and_then(Value::as_str)),
            content,
            attachments,
            offset,
            end,
            model: state.model.clone(),
            usage: None,
        })
    }

    fn raw(record: &Value) -> Option<String> {
        item(record).map(|(_, raw, _)| raw)
    }

    fn wants(line: &[u8]) -> bool {
        // Most lines are tool traffic and token counts; only these four kinds are read.
        contains(line, b"\"item_completed\"")
            || contains(line, b"\"session_meta\"")
            || contains(line, b"\"turn_context\"")
            || contains(line, b"\"token_usage_record\"")
    }

    fn header(record: &Value, header: &mut Header) {
        if record.get("type").and_then(Value::as_str) != Some("session_meta") {
            return;
        }
        let Some(meta) = record.get("payload") else {
            return;
        };
        if header.created.is_none() {
            header.created = meta
                .get("timestamp")
                .and_then(Value::as_str)
                .map(str::to_owned);
        }
        if header.workspace.is_none() {
            // Some writers store extended-length paths; show the ordinary form.
            header.workspace = meta
                .get("cwd")
                .and_then(Value::as_str)
                .map(|cwd| cwd.strip_prefix(r"\\?\").unwrap_or(cwd).to_owned());
        }
    }
}

#[derive(Default)]
pub(super) struct Rollouts {
    /// Every rollout file by its own id: the thread id for a first file, the page id for a page.
    pub files: HashMap<String, PathBuf>,
    /// The newest file of each thread, which holds its latest history.
    pub heads: HashMap<String, PathBuf>,
}

/// Indexes `sessions/Y/M/D/` and `archived_sessions/` rollouts.
pub(super) fn index_rollouts(home: &Path) -> Rollouts {
    let mut directories = vec![home.join("archived_sessions")];
    for years in fs::read_dir(home.join("sessions"))
        .into_iter()
        .flatten()
        .flatten()
    {
        for months in fs::read_dir(years.path()).into_iter().flatten().flatten() {
            for days in fs::read_dir(months.path()).into_iter().flatten().flatten() {
                directories.push(days.path());
            }
        }
    }
    let mut rollouts = Rollouts::default();
    let mut newest: HashMap<String, (String, PathBuf)> = HashMap::new();
    // Active sessions come first so that they win over an archived copy of the same file.
    directories.rotate_left(1);
    for directory in directories {
        for file in fs::read_dir(directory).into_iter().flatten().flatten() {
            let path = file.path();
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let Some(stem) = name
                .strip_prefix("rollout-")
                .and_then(|name| name.strip_suffix(".zst").or(Some(name)))
                .and_then(|name| name.strip_suffix(".jsonl"))
            else {
                continue;
            };
            let Some((thread, own)) = ids_of(stem) else {
                continue;
            };
            rollouts.files.entry(own).or_insert_with(|| path.clone());
            // Names start with the creation time, so the greatest name is the latest page.
            if newest
                .get(&thread)
                .is_none_or(|(latest, _)| stem > latest.as_str())
            {
                newest.insert(thread, (stem.to_owned(), path));
            }
        }
    }
    rollouts.heads = newest
        .into_iter()
        .map(|(thread, (_, path))| (thread, path))
        .collect();
    rollouts
}

/// Splits `<timestamp>-<thread>` or `<timestamp>-<thread>_<page>` into the thread id and the
/// file's own id (the page id for a page, otherwise the thread id).
fn ids_of(stem: &str) -> Option<(String, String)> {
    let uuid = |end: usize| {
        let start = end.checked_sub(36)?;
        let candidate = stem.get(start..end)?;
        (uuid::Uuid::parse_str(candidate).is_ok() && stem.get(..start)?.ends_with(['-', '_']))
            .then(|| candidate.to_lowercase())
    };
    let last = uuid(stem.len())?;
    if stem.get(..stem.len() - 36)?.ends_with('-') {
        return Some((last.clone(), last));
    }
    // `…-<thread>_<page>`: the character before the page uuid is the underscore.
    let thread = uuid(stem.len() - 37)?;
    Some((thread, last))
}

/// What a rollout's first record says about the thread.
#[derive(Default)]
pub(super) struct Meta {
    pub originator: Option<String>,
    /// Spawned by another thread (sub-agents, guardian reviews), not started by the user.
    pub subagent: bool,
    /// The file this one continues and where that file's share of the history ends.
    pub base: Option<(String, u64)>,
}

pub(super) fn first_meta(path: &Path) -> Result<Meta> {
    let file = fs::File::open(path)?;
    let mut reader: Box<dyn BufRead> = if is_compressed(path) {
        let decoder = ruzstd::decoding::StreamingDecoder::new(file)
            .map_err(|error| anyhow::anyhow!("Cannot decompress: {error}"))?;
        Box::new(BufReader::new(decoder))
    } else {
        Box::new(BufReader::new(file))
    };
    let mut line = Vec::new();
    // The first record carries the whole system prompt, but never approaches this bound.
    (&mut reader)
        .take(16 * 1024 * 1024)
        .read_until(b'\n', &mut line)?;
    let record: Value = serde_json::from_slice(&line).context("Invalid first record")?;
    let Some(meta) = record.get("payload") else {
        return Ok(Meta::default());
    };
    let base = match meta.get("history_base") {
        None | Some(Value::Null) => None,
        Some(base) => Some((
            base.get("thread_id")
                .and_then(Value::as_str)
                .context("history_base has no thread_id")?
                .to_lowercase(),
            base.get("end_byte_offset")
                .and_then(Value::as_u64)
                .context("history_base has no end_byte_offset")?,
        )),
    };
    Ok(Meta {
        originator: meta
            .get("originator")
            .and_then(Value::as_str)
            .map(str::to_owned),
        subagent: meta
            .get("source")
            .is_some_and(|source| source.get("subagent").is_some()),
        base,
    })
}

/// The earlier files that a rollout's history continues from, oldest first.
pub(super) struct Chain {
    pub base: Vec<Segment>,
    /// Set when the history could not be completed, so the reader shows only part of it.
    pub warning: Option<String>,
}

pub(super) fn chain(
    rollouts: &Rollouts,
    head: &Path,
    meta_of: &dyn Fn(&Path) -> Result<Arc<Meta>>,
) -> Chain {
    let mut base = Vec::new();
    let mut seen = HashSet::from([head.to_owned()]);
    let mut current = head.to_owned();
    let warning = loop {
        let (from, limit) = match meta_of(&current).as_deref() {
            Ok(Meta {
                base: Some(found), ..
            }) => found.clone(),
            Ok(_) => break None,
            Err(error) => {
                break Some(format!(
                    "Cannot read the history base of this rollout: {error:#}"
                ));
            }
        };
        let Some(path) = rollouts.files.get(&from) else {
            break Some(format!(
                "Codex history continues from {from}, which is not on disk; only the later part is shown"
            ));
        };
        if base.len() >= 32 || !seen.insert(path.clone()) {
            break Some(
                "Codex history chain is cyclic or too long; only part of it is shown".into(),
            );
        }
        base.push(Segment {
            path: path.clone(),
            limit,
        });
        current = path.clone();
    };
    base.reverse();
    Chain { base, warning }
}

/// The full usage of each turn of a rollout, keyed by the byte offset of the turn's last
/// agent message, from one filtered pass over the file.
fn scan_turn_usages(rollout: &Path, size: u64) -> Result<HashMap<u64, MessageUsage>> {
    let file = fs::File::open(rollout)?;
    anyhow::ensure!(
        file.metadata()?.len() >= size,
        "Transcript was truncated during this operation; refresh to retry"
    );
    let mut reader = BufReader::new(file.take(size));
    let mut line = Vec::new();
    let mut offset = 0_u64;
    // The last agent message of each turn id, and the latest cumulative usage per turn id.
    let mut last_agent: HashMap<String, u64> = HashMap::new();
    let mut usage: HashMap<String, MessageUsage> = HashMap::new();
    loop {
        line.clear();
        let count = reader.read_until(b'\n', &mut line)?;
        if count == 0 {
            break;
        }
        let start = offset;
        offset += count as u64;
        if !contains(&line, b"\"AgentMessage\"") && !contains(&line, b"\"token_usage_record\"") {
            continue;
        }
        let Ok(record) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        let payload = record.get("payload");
        let turn_id = payload
            .and_then(|payload| payload.get("turn_id"))
            .and_then(Value::as_str);
        match record.get("type").and_then(Value::as_str) {
            Some("event_msg") => {
                let agent = payload
                    .and_then(|payload| payload.get("item"))
                    .is_some_and(|item| item.get("type").and_then(Value::as_str) == Some("AgentMessage"));
                if agent
                    && let Some(turn_id) = turn_id
                {
                    last_agent.insert(turn_id.to_owned(), start);
                }
            }
            Some("token_usage_record") => {
                if let (Some(turn_id), Some(usage_of_turn)) =
                    (turn_id, turn_usage_of(&record))
                {
                    usage.insert(turn_id.to_owned(), usage_of_turn);
                }
            }
            _ => {}
        }
    }
    Ok(last_agent
        .into_iter()
        .filter_map(|(turn, start)| usage.remove(&turn).map(|usage| (start, usage)))
        .collect())
}

/// Attaches each turn's full usage to the turn's last agent message.
fn attribute_turn_usage(batch: &mut ReadBatch, state: &TurnState) {
    if state.turn_starts.is_empty() || state.turn_usage.is_empty() {
        return;
    }
    // A record belongs to the turn whose context starts at or before it.
    let turn_of = |offset: u64| -> Option<&String> {
        let index = state
            .turn_starts
            .partition_point(|(start, _)| *start <= offset)
            .checked_sub(1)?;
        Some(&state.turn_starts[index].1)
    };
    let mut last: HashMap<&String, usize> = HashMap::new();
    for (index, message) in batch.messages.iter().enumerate() {
        if message.role == Role::Assistant
            && let Some(turn) = turn_of(message.offset)
        {
            last.insert(turn, index);
        }
    }
    for (turn, index) in last {
        if batch.messages[index].usage.is_none()
            && let Some(usage) = state.turn_usage.get(turn)
        {
            batch.messages[index].usage = Some(usage.clone());
        }
    }
}

/// The rollout read both Codex adapters serve: the shared streaming read with turn state,
/// plus the turn-usage attribution that a resumed read cannot derive from its state.
pub(super) fn read_batch(
    files: &Files,
    candidate: &Candidate,
    cursor: u64,
    budget: usize,
    cancel: &Cancellation,
) -> Result<ReadBatch> {
    let (base, _) = files.base(&candidate.events_path, false)?;
    let mut state = TurnState {
        model: files.turn_state(&candidate.events_path, cursor)?,
        ..Default::default()
    };
    let batch = jsonl::read_batch::<Rollout>(candidate, &base, cursor, budget, cancel, &mut state);
    match batch {
        Ok(mut batch) => {
            files.keep_turn_state(&candidate.events_path, batch.cursor, &state.model);
            // Snapshot replays yield the whole stream at once, so the state saw every
            // turn's usage record. Resumed plain-file reads take the whole-file index.
            if base.is_empty() && !jsonl::is_compressed(&candidate.events_path) {
                if let Ok(index) = files.turn_usages(&candidate.events_path, candidate.size) {
                    for message in &mut batch.messages {
                        if message.usage.is_none()
                            && let Some(usage) = index.get(&message.offset)
                        {
                            message.usage = Some(usage.clone());
                        }
                    }
                }
            } else if cursor == 0 {
                attribute_turn_usage(&mut batch, &state);
            }
            Ok(batch)
        }
        Err(error) => Err(error),
    }
}

/// The rollout index and history chains of one Codex home, shared by both Codex adapters.
pub(super) struct Files {
    /// The Codex home, or empty when it must be inferred from a rollout path.
    home: PathBuf,
    rollouts: Mutex<Option<Arc<Rollouts>>>,
    chains: Mutex<HashMap<PathBuf, Vec<Segment>>>,
    metas: Mutex<HashMap<PathBuf, Arc<Meta>>>,
    /// The turn model a resumed read continues with, per rollout, and the cursor it is valid at.
    turn_models: Mutex<HashMap<PathBuf, (u64, TurnModel)>>,
    /// The full usage of each turn, keyed by the byte offset of the turn's last agent
    /// message, per rollout. Rollouts only grow, so the file size gates the cache.
    turn_usages: Mutex<HashMap<PathBuf, (u64, Arc<HashMap<u64, MessageUsage>>)>>,
}

impl Files {
    pub(super) fn new(home: PathBuf) -> Self {
        Self {
            home,
            rollouts: Mutex::new(None),
            chains: Mutex::new(HashMap::new()),
            metas: Mutex::new(HashMap::new()),
            turn_models: Mutex::new(HashMap::new()),
            turn_usages: Mutex::new(HashMap::new()),
        }
    }

    /// A rollout's first-record facts, read once per scan.
    pub(super) fn meta(&self, path: &Path) -> Result<Arc<Meta>> {
        if let Some(meta) = self
            .metas
            .lock()
            .map_err(|_| anyhow::anyhow!("Codex rollout metadata failed"))?
            .get(path)
        {
            return Ok(meta.clone());
        }
        let meta = Arc::new(first_meta(path)?);
        self.metas
            .lock()
            .map_err(|_| anyhow::anyhow!("Codex rollout metadata failed"))?
            .insert(path.to_owned(), meta.clone());
        Ok(meta)
    }

    /// The Codex data directory: the configured one, else the one that holds this rollout.
    fn home_of(&self, rollout: &Path) -> Option<PathBuf> {
        if !self.home.as_os_str().is_empty() {
            return Some(self.home.clone());
        }
        let folder = rollout.parent()?.file_name()?;
        let home = if folder == "archived_sessions" {
            rollout.ancestors().nth(2)?
        } else {
            // sessions/<year>/<month>/<day>/rollout-*.jsonl
            let sessions = rollout.ancestors().nth(4)?;
            if sessions.file_name()? != "sessions" {
                return None;
            }
            sessions.parent()?
        };
        Some(home.to_owned())
    }

    /// Re-reads what is on disk and forgets every resolved chain.
    pub(super) fn rescan(&self) -> Result<Arc<Rollouts>> {
        let rollouts = Arc::new(index_rollouts(&self.home));
        *self
            .rollouts
            .lock()
            .map_err(|_| anyhow::anyhow!("Codex rollout index failed"))? = Some(rollouts.clone());
        self.chains
            .lock()
            .map_err(|_| anyhow::anyhow!("Codex history chain failed"))?
            .clear();
        self.metas
            .lock()
            .map_err(|_| anyhow::anyhow!("Codex rollout metadata failed"))?
            .clear();
        self.turn_models
            .lock()
            .map_err(|_| anyhow::anyhow!("Codex rollout metadata failed"))?
            .clear();
        Ok(rollouts)
    }

    /// The turn model in effect at `cursor`, for a streaming read that resumes there. Reads of
    /// one rollout advance a shared state, so a finished batch stores where it left off.
    pub(super) fn turn_state(&self, rollout: &Path, cursor: u64) -> Result<TurnModel> {
        if let Some((at, state)) = self
            .turn_models
            .lock()
            .map_err(|_| anyhow::anyhow!("Codex rollout metadata failed"))?
            .get(rollout)
            && *at == cursor
        {
            return Ok(state.clone());
        }
        let state = if cursor == 0 {
            TurnModel::default()
        } else {
            let mut model = TurnModel::default();
            let file = fs::File::open(rollout)?;
            anyhow::ensure!(
                file.metadata()?.len() >= cursor,
                "Transcript was truncated during this operation; refresh to retry"
            );
            let mut reader = BufReader::new(file.take(cursor));
            let mut line = Vec::new();
            loop {
                line.clear();
                if reader.read_until(b'\n', &mut line)? == 0 {
                    break;
                }
                if !contains(&line, b"\"turn_context\"") {
                    continue;
                }
                if let Ok(record) = serde_json::from_slice::<Value>(&line) {
                    // The same rule the streaming read follows: a turn_context without a model
                    // leaves the turn unknown rather than carry the previous one forward.
                    model = turn_model(&record);
                }
            }
            model
        };
        self.turn_models
            .lock()
            .map_err(|_| anyhow::anyhow!("Codex rollout metadata failed"))?
            .insert(rollout.to_owned(), (cursor, state.clone()));
        Ok(state)
    }

    /// Stores the turn model a finished batch left off with at its end cursor.
    pub(super) fn keep_turn_state(&self, rollout: &Path, cursor: u64, state: &TurnModel) {
        if let Ok(mut models) = self.turn_models.lock() {
            models.insert(rollout.to_owned(), (cursor, state.clone()));
        }
    }

    /// The full usage of each turn, keyed by the byte offset of the turn's last agent
    /// message. A resumed plain-file read cannot wait for usage records that trail their
    /// messages across a batch boundary, so this index answers from a whole-file scan.
    pub(super) fn turn_usages(
        &self,
        rollout: &Path,
        size: u64,
    ) -> Result<Arc<HashMap<u64, MessageUsage>>> {
        let mut cached = self
            .turn_usages
            .lock()
            .map_err(|_| anyhow::anyhow!("Codex rollout metadata failed"))?;
        if let Some((at, index)) = cached.get(rollout)
            && *at == size
        {
            return Ok(index.clone());
        }
        let index = Arc::new(scan_turn_usages(rollout, size)?);
        cached.insert(rollout.to_owned(), (size, index.clone()));
        Ok(index)
    }

    fn rollouts(&self, rollout: &Path) -> Result<Arc<Rollouts>> {
        let mut cached = self
            .rollouts
            .lock()
            .map_err(|_| anyhow::anyhow!("Codex rollout index failed"))?;
        if let Some(index) = cached.as_ref() {
            return Ok(index.clone());
        }
        let home = self
            .home_of(rollout)
            .context("Cannot locate the Codex data directory for this rollout")?;
        Ok(cached.insert(Arc::new(index_rollouts(&home))).clone())
    }

    /// The earlier files that a rollout continues from, oldest first, and a warning when the
    /// history could not be completed. `rescan` re-reads the files' own history markers.
    pub(super) fn base(
        &self,
        rollout: &Path,
        rescan: bool,
    ) -> Result<(Vec<Segment>, Option<String>)> {
        if !rescan
            && let Some(base) = self
                .chains
                .lock()
                .map_err(|_| anyhow::anyhow!("Codex history chain failed"))?
                .get(rollout)
        {
            return Ok((base.clone(), None));
        }
        let index = self.rollouts(rollout)?;
        let chain = chain(&index, rollout, &|path| self.meta(path));
        self.chains
            .lock()
            .map_err(|_| anyhow::anyhow!("Codex history chain failed"))?
            .insert(rollout.to_owned(), chain.base.clone());
        Ok((chain.base, chain.warning))
    }

    /// The session's candidate: its own file, with the change time of everything it replays.
    pub(super) fn candidate(
        &self,
        source: &Source,
        native: &str,
        path: &Path,
        rescan: bool,
    ) -> Result<(Candidate, Option<String>)> {
        let (base, warning) = self.base(path, rescan)?;
        let mode = if base.is_empty() && !is_compressed(path) {
            ReadMode::Append
        } else {
            ReadMode::Snapshot
        };
        let mut found = candidate(source, native.to_owned(), path, mode)?;
        for segment in &base {
            let earlier = candidate(source, native.to_owned(), &segment.path, mode)?;
            found.modified_ns = found.modified_ns.max(earlier.modified_ns);
        }
        Ok((found, warning))
    }
}

/// What Codex's own bookkeeping says about a thread, without opening its rollout.
struct Known {
    name: Option<String>,
    /// A sub-agent or the Agents window's own session: not listed here.
    skip: bool,
}

/// Thread names and kinds. The app's index names win over the state database's.
fn known(home: &Path, diagnostics: &mut Vec<Diagnostic>) -> HashMap<String, Known> {
    let mut known = HashMap::new();
    // `state_<n>.sqlite` is versioned; the highest version is the live one.
    let state = fs::read_dir(home)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let version = name
                .strip_prefix("state_")?
                .strip_suffix(".sqlite")?
                .parse::<u32>()
                .ok()?;
            Some((version, entry.path()))
        })
        .max();
    if let Some((_, path)) = state {
        let read = || -> Result<Vec<(String, String, String, String)>> {
            let database = open_read_only(&path)?;
            let mut statement = database.prepare(
                "SELECT id, COALESCE(name, ''), COALESCE(source, ''), COALESCE(originator, '') FROM threads",
            )?;
            let rows = statement.query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        };
        match read() {
            Ok(rows) => {
                for (id, name, source, originator) in rows {
                    let subagent = serde_json::from_str::<Value>(&source)
                        .is_ok_and(|source| source.get("subagent").is_some());
                    known.insert(
                        id.to_lowercase(),
                        Known {
                            name: Some(name).filter(|name| !name.trim().is_empty()),
                            skip: subagent || originator == AGENT_HOST,
                        },
                    );
                }
            }
            Err(error) => diagnostics.push(Diagnostic {
                path,
                offset: None,
                description: format!("Cannot read Codex thread names: {error:#}"),
            }),
        }
    }
    let index = home.join("session_index.jsonl");
    if let Ok(text) = fs::read_to_string(&index) {
        // Later entries supersede earlier ones for the same thread.
        for entry in text
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        {
            if let (Some(id), Some(name)) = (
                entry.get("id").and_then(Value::as_str),
                entry
                    .get("thread_name")
                    .and_then(Value::as_str)
                    .filter(|name| !name.trim().is_empty()),
            ) {
                known
                    .entry(id.to_lowercase())
                    .or_insert(Known {
                        name: None,
                        skip: false,
                    })
                    .name = Some(name.to_owned());
            }
        }
    }
    known
}

pub struct Codex {
    source: Source,
    files: Files,
    titles: Mutex<HashMap<String, String>>,
}

impl Codex {
    pub fn new(home: impl Into<PathBuf>) -> Result<Self> {
        let home = home.into();
        Ok(Self {
            source: source(&home, "codex")?,
            files: Files::new(home),
            titles: Mutex::new(HashMap::new()),
        })
    }

    /// A reader for an already-discovered session; it only needs the rollout files.
    pub fn for_candidate(candidate: &Candidate) -> Result<Self> {
        let root = candidate
            .events_path
            .parent()
            .context("Invalid Codex rollout location")?
            .to_owned();
        Ok(Self {
            source: Source {
                id: candidate.key.source.clone(),
                agent: candidate.key.agent.clone(),
                root,
            },
            files: Files::new(PathBuf::new()),
            titles: Mutex::new(HashMap::new()),
        })
    }

    /// The name Codex's own bookkeeping gives the thread, if any.
    fn title_of(&self, native: &str) -> Result<Option<String>> {
        Ok(self
            .titles
            .lock()
            .map_err(|_| anyhow::anyhow!("Codex name reader failed"))?
            .get(native)
            .cloned())
    }
}

impl AgentAdapter for Codex {
    fn source(&self) -> &Source {
        &self.source
    }

    fn probe(&self, previous: &Candidate, cancel: &Cancellation) -> Result<Candidate> {
        cancel.check()?;
        Ok(self
            .files
            .candidate(
                &self.source,
                &previous.key.native,
                &previous.events_path,
                true,
            )?
            .0)
    }

    fn discover(&self, cancel: &Cancellation) -> Result<Discovery> {
        let rollouts = self.files.rescan()?;
        let mut diagnostics = Vec::new();
        let known = known(&self.source.root, &mut diagnostics);
        let mut candidates = Vec::new();
        let mut kept = HashMap::new();
        for (thread, head) in &rollouts.heads {
            cancel.check()?;
            // Sub-agent and review threads are not conversations of their own, and sessions from
            // the Agents window belong to the VS Code Agents adapter. Codex's own records say
            // so without opening the rollout; the rollout's first record decides otherwise.
            let skip = match known.get(thread) {
                Some(known) => known.skip,
                None => match self.files.meta(head) {
                    Ok(meta) => meta.subagent || meta.originator.as_deref() == Some(AGENT_HOST),
                    Err(error) => {
                        diagnostics.push(Diagnostic {
                            path: head.clone(),
                            offset: None,
                            description: format!("{error:#}"),
                        });
                        true
                    }
                },
            };
            if skip {
                continue;
            }
            match self.files.candidate(&self.source, thread, head, false) {
                Ok((found, warning)) => {
                    diagnostics.extend(warning.map(|description| Diagnostic {
                        path: head.clone(),
                        offset: None,
                        description,
                    }));
                    if let Some(name) = known.get(thread).and_then(|known| known.name.clone()) {
                        kept.insert(thread.clone(), name);
                    }
                    candidates.push(found);
                }
                Err(error) => diagnostics.push(Diagnostic {
                    path: head.clone(),
                    offset: None,
                    description: format!("{error:#}"),
                }),
            }
        }
        *self
            .titles
            .lock()
            .map_err(|_| anyhow::anyhow!("Codex name reader failed"))? = kept;
        candidates
            .sort_unstable_by(|a, b| b.modified_ns.cmp(&a.modified_ns).then(a.key.cmp(&b.key)));
        Ok(Discovery {
            candidates,
            diagnostics,
            reclassified: Vec::new(),
        })
    }

    fn summarize(&self, candidate: &Candidate, cancel: &Cancellation) -> Result<Session> {
        let name = self.title_of(&candidate.key.native)?;
        let (base, _) = self.files.base(&candidate.events_path, false)?;
        jsonl::summarize::<Rollout>(candidate, &base, name, cancel)
    }

    fn refresh(&self, session: &mut Session) -> Result<()> {
        if let Some(title) = self.title_of(&session.candidate.key.native)? {
            session.name = title;
        }
        Ok(())
    }

    fn read_batch(
        &self,
        candidate: &Candidate,
        cursor: u64,
        budget: usize,
        cancel: &Cancellation,
    ) -> Result<ReadBatch> {
        read_batch(&self.files, candidate, cursor, budget, cancel)
    }

    fn original_message(&self, candidate: &Candidate, cached: &Message) -> Result<String> {
        let (base, _) = self.files.base(&candidate.events_path, false)?;
        jsonl::original_message::<Rollout>(candidate, &base, cached)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_completed_prompts_and_agent_messages_only() {
        let user: Value = serde_json::from_str(
            r#"{"timestamp":"2026-11-20T03:48:05.524Z","ordinal":9,"type":"event_msg","payload":{"type":"item_completed","item":{"type":"UserMessage","id":"u","content":[{"type":"text","text":"hello"},{"type":"local_image","path":"C:\\a.png"}]}}}"#,
        )
        .unwrap();
        let mut state = TurnState::default();
        let message = Rollout::message(&user, 0, 1, &mut state).unwrap();
        assert_eq!(
            (message.role, message.content.as_str(), message.id.as_str()),
            (Role::User, "hello", "ordinal-9")
        );
        assert_eq!(message.attachments[0]["path"], "C:\\a.png");

        let agent: Value = serde_json::from_str(
            r#"{"timestamp":"2026-11-20T03:48:09.686Z","ordinal":12,"type":"event_msg","payload":{"type":"item_completed","item":{"type":"AgentMessage","id":"x","phase":"commentary","content":[{"type":"Text","text":"on it"}]}}}"#,
        )
        .unwrap();
        assert_eq!(
            Rollout::message(&agent, 0, 1, &mut state)
                .unwrap()
                .content,
            "on it"
        );

        for skipped in [
            r##"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"# AGENTS.md instructions"}]}}"##,
            r#"{"type":"event_msg","payload":{"type":"item_completed","item":{"type":"CommandExecution"}}}"#,
            r#"{"type":"event_msg","payload":{"type":"token_count"}}"#,
        ] {
            let record: Value = serde_json::from_str(skipped).unwrap();
            assert!(
                Rollout::message(&record, 0, 0, &mut state).is_none(),
                "{skipped}"
            );
        }
    }

    #[test]
    fn turn_contexts_name_the_model_of_the_turn_they_precede() {
        let turn = |model: &str, effort: &str| {
            serde_json::from_str::<Value>(&format!(
                r#"{{"timestamp":"2026-11-20T03:48:05.500Z","ordinal":8,"type":"turn_context","payload":{{"turn_id":"t","model":"{model}","collaboration_mode":{{"mode":"default","settings":{{"model":"{model}","reasoning_effort":"{effort}"}}}}}}}}"#
            ))
            .unwrap()
        };
        let agent = |text: &str| {
            serde_json::from_str::<Value>(&format!(
                r#"{{"timestamp":"2026-11-20T03:48:09.686Z","ordinal":12,"type":"event_msg","payload":{{"type":"item_completed","item":{{"type":"AgentMessage","id":"x","content":[{{"type":"Text","text":"{text}"}}]}}}}}}"#
            ))
            .unwrap()
        };
        let mut state = TurnState::default();
        // Before any turn context, the turn's model is unknown.
        assert_eq!(Rollout::message(&agent("early"), 0, 1, &mut state).unwrap().model, None);
        let first = turn("gpt-6-luna", "high");
        assert!(Rollout::message(&first, 0, 1, &mut state).is_none());
        let message = Rollout::message(&agent("answered"), 0, 1, &mut state).unwrap();
        assert_eq!(
            message.model,
            Some(MessageModel {
                name: "gpt-6-luna".into(),
                effort: Some("high".into()),
            })
        );
        // A later turn replaces the model; a context without a model leaves the turn unknown.
        let second = turn("gpt-5.4-mini", "low");
        assert!(Rollout::message(&second, 0, 1, &mut state).is_none());
        assert_eq!(
            Rollout::message(&agent("again"), 0, 1, &mut state)
                .unwrap()
                .model,
            Some(MessageModel {
                name: "gpt-5.4-mini".into(),
                effort: Some("low".into()),
            })
        );
        state.model = None;
        let bare: Value = serde_json::from_str(
            r#"{"timestamp":"2026-11-20T03:48:20.000Z","ordinal":14,"type":"turn_context","payload":{"turn_id":"t2"}}"#,
        )
        .unwrap();
        assert!(Rollout::message(&bare, 0, 1, &mut state).is_none());
        assert_eq!(
            Rollout::message(&agent("last"), 0, 1, &mut state)
                .unwrap()
                .model,
            None
        );
        // The raw-line filter admits turn contexts without re-reading tool traffic.
        assert!(Rollout::wants(br#"{"type":"turn_context","payload":{"model":"m"}}"#));
        assert!(Rollout::wants(br#"{"type":"event_msg","payload":{"type":"item_completed"}}"#));
        assert!(!Rollout::wants(br#"{"type":"event_msg","payload":{"type":"token_count"}}"#));
    }

    #[test]
    fn rollout_names_map_to_threads_and_own_ids() {
        let thread = "01a1f711-81a5-7723-ad58-21611e1d29db";
        let page = "01a1f78c-7b37-70a1-ad85-0e71e723a7e5";
        // A first file is its own thread; a page belongs to the thread but has its own id.
        assert_eq!(
            ids_of(&format!("2026-11-20T11-48-02-{thread}")),
            Some((thread.into(), thread.into()))
        );
        assert_eq!(
            ids_of(&format!("2026-11-20T14-02-21-{thread}_{page}")),
            Some((thread.into(), page.into()))
        );
        assert_eq!(ids_of("2026-11-20T14-02-21-not-a-uuid"), None);
    }

    #[test]
    fn extended_length_workspace_paths_are_shown_in_the_ordinary_form() {
        let record: Value = serde_json::from_str(
            r#"{"type":"session_meta","payload":{"timestamp":"2026-11-20T03:48:02.389Z","cwd":"\\\\?\\D:\\Work"}}"#,
        )
        .unwrap();
        let mut header = Header::default();
        Rollout::header(&record, &mut header);
        assert_eq!(header.workspace.as_deref(), Some("D:\\Work"));
    }

    #[test]
    fn turn_usage_lands_on_the_last_agent_message_of_each_turn() {
        let mut state = TurnState::default();
        state.turn_starts = vec![(0, "t1".into()), (100, "t2".into())];
        state.turn_usage.insert(
            "t1".into(),
            MessageUsage {
                input: Some(1000),
                output: Some(50),
                ..Default::default()
            },
        );
        state.turn_usage.insert(
            "t2".into(),
            MessageUsage {
                output: Some(20),
                ..Default::default()
            },
        );
        let message = |id: &str, offset: u64| Message {
            id: id.into(),
            role: Role::Assistant,
            time: MessageTime::Missing,
            content: id.into(),
            attachments: Vec::new(),
            offset,
            end: offset + 1,
            model: None,
            usage: None,
        };
        let mut batch = ReadBatch {
            messages: vec![
                message("before-any-turn", 90),
                message("mid-turn", 60),
                message("ends-t1", 70),
                message("ends-t2", 120),
            ],
            cursor: 0,
            eof: true,
            incomplete_tail: false,
            diagnostics: Vec::new(),
        };
        attribute_turn_usage(&mut batch, &state);
        assert_eq!(batch.messages[0].usage, None);
        assert_eq!(batch.messages[1].usage, None);
        assert_eq!(
            batch.messages[2].usage.as_ref().unwrap().output,
            Some(50),
            "the last agent message of the first turn carries the turn's usage"
        );
        assert_eq!(
            batch.messages[3].usage.as_ref().unwrap().output,
            Some(20),
            "the second turn's usage lands on its own last message"
        );
    }

    #[test]
    fn the_turn_usage_index_answers_for_resumed_reads() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("rollout.jsonl");
        let first = r#"{"ordinal":1,"type":"event_msg","payload":{"type":"item_completed","turn_id":"t1","item":{"type":"AgentMessage","id":"a","content":[{"type":"Text","text":"early"}]}}}"#;
        let second = r#"{"ordinal":2,"type":"event_msg","payload":{"type":"item_completed","turn_id":"t1","item":{"type":"AgentMessage","id":"b","content":[{"type":"Text","text":"final"}]}}}"#;
        let usage_line = r#"{"ordinal":3,"type":"token_usage_record","payload":{"turn_id":"t1","usage":{},"turn_token_usage":{"input_tokens":1000,"cached_input_tokens":800,"output_tokens":60,"reasoning_output_tokens":12}}}"#;
        fs::write(
            &path,
            format!("{first}\n{second}\n{usage_line}\n{{\"unrelated\":true}}\n"),
        )
        .unwrap();
        let files = Files::new(directory.path().to_path_buf());
        let size = fs::metadata(&path).unwrap().len();
        let index = files.turn_usages(&path, size).unwrap();
        // The turn's usage sits at its last agent message, which the second line starts.
        let at = first.len() as u64 + 1;
        let usage = index.get(&at).expect("usage keyed by the last message offset");
        assert_eq!(
            usage,
            &MessageUsage {
                input: Some(1000),
                input_cached: Some(800),
                output: Some(60),
                output_reasoning: Some(12),
                ..Default::default()
            }
        );
        assert_eq!(index.len(), 1);
        // A grown file rescans instead of serving the stale index.
        fs::write(&path, format!("{first}\n{second}\n{usage_line}\n")).unwrap();
        let grown = files
            .turn_usages(&path, fs::metadata(&path).unwrap().len())
            .unwrap();
        assert_eq!(grown.len(), 1);
    }
}
