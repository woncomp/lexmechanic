//! Standalone Claude Code sessions: `projects/<slug>/<session>.jsonl` in the Claude home.
//!
//! The transcript format is shared with the VS Code Agents adapter, which reads the SDK
//! transcripts of the sessions created in the Agents window; this adapter lists the others.
//! Only real prompts and assistant text are messages. Tool results, thinking, tool calls, the
//! `attachment` records that carry injected reminders, compaction summaries and sidechain
//! transcripts are bookkeeping and stay out of the reader.

use super::{
    AgentAdapter, candidate,
    copilot_cli::visible_content,
    jsonl::{self, Format, Header},
    source,
};
use crate::model::*;
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::PathBuf,
};

/// The Claude home: `CLAUDE_CONFIG_DIR`, or `.claude` in the user home.
pub fn default_home() -> Result<PathBuf> {
    if let Some(home) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|value| !value.is_empty()) {
        return Ok(home.into());
    }
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"));
    home.map(|home| PathBuf::from(home).join(".claude"))
        .context("Cannot locate the user home directory; choose a Claude data directory")
}

/// The Claude transcript format, shared with the VS Code Agents adapter.
pub(super) struct ClaudeTranscript;

fn text_blocks(record: &Value) -> Option<(Role, String, Vec<Value>)> {
    if record.get("isSidechain").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let role = match record.get("type").and_then(Value::as_str)? {
        "user" => {
            let is_meta = record.get("isMeta").and_then(Value::as_bool) == Some(true);
            let system = record.get("promptSource").and_then(Value::as_str) == Some("system");
            let compact = record.get("isCompactSummary").and_then(Value::as_bool) == Some(true);
            if is_meta || system || compact {
                return None;
            }
            Role::User
        }
        "assistant" => Role::Assistant,
        _ => return None,
    };
    let content = record.pointer("/message/content")?;
    let mut text = Vec::new();
    let mut attachments = Vec::new();
    match content {
        Value::String(value) => text.push(value.as_str()),
        Value::Array(blocks) => {
            for block in blocks {
                match block.get("type").and_then(Value::as_str) {
                    Some("text") => text.extend(block.get("text").and_then(Value::as_str)),
                    // Image bytes stay in the source file; only their presence is recorded.
                    Some("image") => attachments.push(json!({
                        "type": "image",
                        "media_type": block.pointer("/source/media_type"),
                    })),
                    _ => {}
                }
            }
        }
        _ => return None,
    }
    Some((role, text.join("\n\n"), attachments))
}

/// The API usage an assistant row reports, normalized so `input` counts every prompt
/// token: Claude reports the cached shares beside `input_tokens`, not inside it.
fn usage_of(record: &Value) -> Option<MessageUsage> {
    let usage = record.pointer("/message/usage")?;
    let plain = usage.get("input_tokens").and_then(Value::as_u64);
    let cached = usage
        .get("cache_read_input_tokens")
        .and_then(Value::as_u64);
    let written = usage
        .get("cache_creation_input_tokens")
        .and_then(Value::as_u64);
    let input = match (plain, cached, written) {
        (None, None, None) => None,
        (plain, cached, written) => Some(
            plain.unwrap_or(0)
                .saturating_add(cached.unwrap_or(0))
                .saturating_add(written.unwrap_or(0)),
        ),
    };
    let output = usage.get("output_tokens").and_then(Value::as_u64);
    (input.is_some() || output.is_some()).then(|| MessageUsage {
        input,
        input_cached: cached,
        input_cache_write: written,
        output,
        output_reasoning: usage
            .pointer("/output_tokens_details/thinking_tokens")
            .and_then(Value::as_u64),
    })
}

impl Format for ClaudeTranscript {
    const SUPPORTS_TITLES: bool = true;
    type State = ();
    fn message(record: &Value, offset: u64, end: u64, _state: &mut ()) -> Option<Message> {
        let (role, raw, attachments) = text_blocks(record)?;
        let content = visible_content(&raw);
        if content.trim().is_empty() && attachments.is_empty() {
            return None;
        }
        // Assistant rows wrap the raw API message, which names the model and reports its
        // own token usage. Every visible row has carried its response's usage so far.
        let model = if role == Role::Assistant {
            record
                .pointer("/message/model")
                .and_then(Value::as_str)
                .filter(|model| !model.trim().is_empty())
                .map(|model| MessageModel {
                    name: model.to_owned(),
                    effort: None,
                })
        } else {
            None
        };
        let usage = if role == Role::Assistant {
            usage_of(record)
        } else {
            None
        };
        Some(Message {
            // Assistant rows can share one API message id, so the row's own uuid is the id.
            id: record
                .get("uuid")
                .and_then(Value::as_str)
                .map_or_else(|| format!("byte-{offset}"), str::to_owned),
            role,
            time: MessageTime::parse(record.get("timestamp").and_then(Value::as_str)),
            content,
            attachments,
            offset,
            end,
            model,
            usage,
        })
    }

    fn raw(record: &Value) -> Option<String> {
        text_blocks(record).map(|(_, raw, _)| raw)
    }

    fn header(record: &Value, header: &mut Header) {
        if header.created.is_none() {
            header.created = record
                .get("timestamp")
                .and_then(Value::as_str)
                .map(str::to_owned);
        }
        if header.workspace.is_none() {
            // Some writers store extended-length paths; show the ordinary form.
            header.workspace = record
                .get("cwd")
                .and_then(Value::as_str)
                .map(|cwd| cwd.strip_prefix(r"\\?\").unwrap_or(cwd).to_owned());
        }
    }

    fn title(record: &Value, title: &mut Option<String>) {
        if record.get("type").and_then(Value::as_str) == Some("ai-title")
            && let Some(found) = record
                .get("aiTitle")
                .or_else(|| record.get("title"))
                .and_then(Value::as_str)
                .filter(|found| !found.trim().is_empty())
        {
            *title = Some(found.to_owned());
        }
    }
}

/// What the VS Code Agents host already owns of a Claude home's transcripts. Native discovery
/// skips owned transcripts so a session is never listed by both adapters.
#[derive(Clone, Default)]
pub struct Ownership {
    /// SDK session ids a host catalog lists, including its deleted sessions.
    pub owned: HashSet<String>,
    /// SDK session id of a visible host session: any cached native row moves to this key.
    pub hosted: HashMap<String, SessionKey>,
}

impl Ownership {
    /// Adds what one host catalog owns.
    pub fn extend(&mut self, other: Ownership) {
        self.owned.extend(other.owned);
        self.hosted.extend(other.hosted);
    }
}

pub struct Claude {
    source: Source,
    ownership: Ownership,
}

impl Claude {
    pub fn new(home: impl Into<PathBuf>, ownership: Ownership) -> Result<Self> {
        let home = home.into();
        Ok(Self {
            source: source(&home, "claude")?,
            ownership,
        })
    }

    /// A reader for an already-discovered session; it only needs the transcript location, so it
    /// does not require the home or any host catalog to be present.
    pub fn for_candidate(candidate: &Candidate) -> Result<Self> {
        // The transcript lives at <home>/projects/<slug>/<session>.jsonl.
        let slug = candidate
            .events_path
            .parent()
            .context("Invalid Claude transcript location")?;
        let projects = slug
            .parent()
            .context("Invalid Claude transcript location")?;
        anyhow::ensure!(
            projects.file_name().is_some_and(|name| name == "projects"),
            "Invalid Claude transcript location"
        );
        let home = projects
            .parent()
            .context("Invalid Claude transcript location")?
            .to_owned();
        Ok(Self {
            source: Source {
                id: candidate.key.source.clone(),
                agent: candidate.key.agent.clone(),
                root: home,
            },
            ownership: Ownership::default(),
        })
    }
}

impl AgentAdapter for Claude {
    fn source(&self) -> &Source {
        &self.source
    }

    fn discover(&self, cancel: &Cancellation) -> Result<Discovery> {
        let mut diagnostics = Vec::new();
        let mut kept: HashMap<String, Candidate> = HashMap::new();
        for project in fs::read_dir(self.source.root.join("projects"))
            .into_iter()
            .flatten()
            .flatten()
        {
            // `<session>/subagents/` holds sidechain transcripts; only root files are sessions.
            for file in fs::read_dir(project.path()).into_iter().flatten().flatten() {
                cancel.check()?;
                let path = file.path();
                let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
                    continue;
                };
                if path
                    .extension()
                    .is_none_or(|extension| extension != "jsonl")
                    || uuid::Uuid::parse_str(stem).is_err()
                {
                    continue;
                }
                let native = stem.to_lowercase();
                let found = match candidate(&self.source, native.clone(), &path, ReadMode::Append) {
                    Ok(mut found) => {
                        // Version 2 reads aiTitle and finds titles between conversation turns.
                        found.summary_version = Some(2);
                        found
                    }
                    Err(error) => {
                        diagnostics.push(Diagnostic {
                            path,
                            offset: None,
                            description: format!("{error:#}"),
                        });
                        continue;
                    }
                };
                match kept.get(&native) {
                    // The same session id in two projects: keep the newest and say so.
                    Some(existing) if existing.modified_ns >= found.modified_ns => {
                        diagnostics.push(Diagnostic {
                            path: found.events_path.clone(),
                            offset: None,
                            description: format!(
                                "A newer transcript with the same session id is already listed; {} is skipped",
                                found.events_path.display()
                            ),
                        });
                    }
                    Some(existing) => {
                        diagnostics.push(Diagnostic {
                            path: existing.events_path.clone(),
                            offset: None,
                            description: format!(
                                "A newer transcript with the same session id replaces it; {} is skipped",
                                existing.events_path.display()
                            ),
                        });
                        kept.insert(native, found);
                    }
                    None => {
                        kept.insert(native, found);
                    }
                }
            }
        }
        let mut candidates = Vec::new();
        let mut reclassified = Vec::new();
        for (sdk, found) in kept {
            if let Some(current) = self.ownership.hosted.get(&sdk) {
                // The host lists this transcript: a cached native row moves to the host's key.
                reclassified.push(ReclassifiedSession {
                    previous: found.key.clone(),
                    current: current.clone(),
                });
            } else if !self.ownership.owned.contains(&sdk) {
                candidates.push(found);
            }
        }
        candidates
            .sort_unstable_by(|a, b| b.modified_ns.cmp(&a.modified_ns).then(a.key.cmp(&b.key)));
        Ok(Discovery {
            candidates,
            diagnostics,
            reclassified,
        })
    }

    fn summarize(&self, candidate: &Candidate, cancel: &Cancellation) -> Result<Session> {
        jsonl::summarize::<ClaudeTranscript>(candidate, &[], None, cancel)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn visible(line: &str) -> Option<(Role, String)> {
        let record: Value = serde_json::from_str(line).unwrap();
        ClaudeTranscript::message(&record, 0, 0, &mut ()).map(|message| (message.role, message.content))
    }

    fn message_of(line: &str) -> Message {
        let record: Value = serde_json::from_str(line).unwrap();
        ClaudeTranscript::message(&record, 0, 0, &mut ()).unwrap()
    }

    #[test]
    fn keeps_prompts_and_replies_but_not_tool_traffic() {
        assert_eq!(
            visible(
                r#"{"type":"user","uuid":"a","message":{"content":[{"type":"text","text":"hi"}]}}"#
            ),
            Some((Role::User, "hi".into()))
        );
        assert_eq!(
            visible(
                r#"{"type":"assistant","uuid":"b","message":{"content":[{"type":"text","text":"yo"}]}}"#
            ),
            Some((Role::Assistant, "yo".into()))
        );
        for skipped in [
            r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"x"}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":""}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash"}]}}"#,
            r#"{"type":"user","promptSource":"system","message":{"content":"<task-notification>"}}"#,
            r#"{"type":"user","isSidechain":true,"message":{"content":"sub"}}"#,
            r#"{"type":"user","isCompactSummary":true,"message":{"content":"This session is being continued"}}"#,
            r#"{"type":"attachment","rendered":"<system-reminder>x</system-reminder>"}"#,
        ] {
            assert_eq!(visible(skipped), None, "{skipped}");
        }
    }

    #[test]
    fn images_are_metadata_only() {
        let message = message_of(
            r#"{"type":"user","uuid":"a","message":{"content":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":"AAAA"}}]}}"#,
        );
        assert!(message.content.is_empty());
        assert_eq!(message.attachments[0]["media_type"], "image/png");
        assert!(!message.attachments[0].to_string().contains("AAAA"));
    }

    #[test]
    fn assistant_rows_carry_their_model_and_prompts_carry_none() {
        let assistant = message_of(
            r#"{"type":"assistant","uuid":"a","message":{"model":"claude-opus-5","content":[{"type":"text","text":"yo"}]}}"#,
        );
        assert_eq!(
            assistant.model,
            Some(MessageModel {
                name: "claude-opus-5".into(),
                effort: None,
            })
        );
        // A blank model field is not a model.
        let blank = message_of(
            r#"{"type":"assistant","uuid":"b","message":{"model":"","content":[{"type":"text","text":"yo"}]}}"#,
        );
        assert_eq!(blank.model, None);
        // Synthetic rows show their recorded value.
        let synthetic = message_of(
            r#"{"type":"assistant","uuid":"c","message":{"model":"<synthetic>","content":[{"type":"text","text":"oops"}]}}"#,
        );
        assert_eq!(synthetic.model.unwrap().name, "<synthetic>");
        let prompt = message_of(
            r#"{"type":"user","uuid":"d","message":{"content":"hi"}}"#,
        );
        assert_eq!(prompt.model, None);
    }

    #[test]
    fn assistant_rows_report_their_api_usage_and_prompts_report_none() {
        let assistant = message_of(
            r#"{"type":"assistant","uuid":"a","message":{"model":"m","usage":{"input_tokens":100,"cache_read_input_tokens":9000,"cache_creation_input_tokens":50,"output_tokens":577,"output_tokens_details":{"thinking_tokens":449}},"content":[{"type":"text","text":"yo"}]}}"#,
        );
        // Claude reports the cached shares beside `input_tokens`, so `input` counts them in.
        assert_eq!(
            assistant.usage,
            Some(MessageUsage {
                input: Some(9150),
                input_cached: Some(9000),
                input_cache_write: Some(50),
                output: Some(577),
                output_reasoning: Some(449),
            })
        );
        let prompt = message_of(
            r#"{"type":"user","uuid":"b","message":{"content":"hi"}}"#,
        );
        assert_eq!(prompt.usage, None);
    }

    #[test]
    fn repeated_assistant_message_ids_keep_their_row_uuids() {
        let row = |uuid: &str| {
            format!(
                r#"{{"type":"assistant","parentUuid":"x","uuid":"{uuid}","message":{{"id":"msg_01","content":[{{"type":"text","text":"{uuid}"}}]}}}}"#
            )
        };
        let first: Value = serde_json::from_str(&row("row-a")).unwrap();
        let second: Value = serde_json::from_str(&row("row-b")).unwrap();
        assert_eq!(
            ClaudeTranscript::message(&first, 0, 0, &mut ())
                .unwrap()
                .id,
            "row-a"
        );
        assert_eq!(
            ClaudeTranscript::message(&second, 0, 0, &mut ())
                .unwrap()
                .id,
            "row-b"
        );
    }

    #[test]
    fn extended_length_workspace_paths_are_shown_in_the_ordinary_form() {
        let record: Value = serde_json::from_str(
            r#"{"type":"user","uuid":"a","timestamp":"2026-11-20T03:48:02.389Z","cwd":"\\\\?\\D:\\Work","message":{"content":"hi"}}"#,
        )
        .unwrap();
        let mut header = Header::default();
        ClaudeTranscript::header(&record, &mut header);
        assert_eq!(header.workspace.as_deref(), Some("D:\\Work"));
        assert_eq!(header.created.as_deref(), Some("2026-11-20T03:48:02.389Z"));
    }

    #[test]
    fn ai_title_records_carry_the_latest_title() {
        let mut title = None;
        for line in [
            r#"{"type":"ai-title","aiTitle":"First thought"}"#,
            r#"{"type":"user","message":{"content":"hi"}}"#,
            r#"{"type":"ai-title","title":"Legacy field"}"#,
            r#"{"type":"ai-title","aiTitle":""}"#,
            r#"{"type":"ai-title","aiTitle":"Better name"}"#,
            r#"{"type":"summary","title":"Not an ai-title"}"#,
        ] {
            let record: Value = serde_json::from_str(line).unwrap();
            ClaudeTranscript::title(&record, &mut title);
        }
        assert_eq!(title.as_deref(), Some("Better name"));
    }
}
