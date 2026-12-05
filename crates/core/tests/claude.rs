use lexmechanic_core::{
    agents::{
        self, AgentAdapter,
        claude::{Claude, Ownership},
        vscode_agents::{Driver, Homes, VsCodeAgents, claude_ownership},
    },
    model::*,
    scan::{self, ScanEvent},
    store::Store,
};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};
use tempfile::TempDir;

const HOST: &str = "20000000-0000-4000-8000-000000000001";
const SDK: &str = "20000000-0000-4000-8000-0000000000a1";
const NATIVE: &str = "20000000-0000-4000-8000-0000000000b2";
const TOMBSTONED: &str = "20000000-0000-4000-8000-0000000000c3";
const EXTERNAL: &str = "20000000-0000-4000-8000-0000000000d4";
const DUPLICATE: &str = "20000000-0000-4000-8000-0000000000e5";

fn write_lines(path: &Path, lines: &[Value]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut file = fs::File::create(path).unwrap();
    for line in lines {
        writeln!(file, "{line}").unwrap();
    }
}

fn append_lines(path: &Path, lines: &[Value]) {
    let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
    for line in lines {
        writeln!(file, "{line}").unwrap();
    }
}

fn append_raw(path: &Path, text: &str) {
    let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
    write!(file, "{text}").unwrap();
}

fn set_modified(path: &Path, offset: Duration) {
    let file = fs::OpenOptions::new().append(true).open(path).unwrap();
    file.set_times(
        fs::FileTimes::new()
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000) + offset),
    )
    .unwrap();
}

fn prompt(uuid: &str, text: &str) -> Value {
    json!({"type": "user", "uuid": uuid, "timestamp": "2026-11-19T07:41:14.763Z",
        "cwd": "D:\\synthetic-claude-workspace",
        "message": {"role": "user", "content": [{"type": "text", "text": text}]}})
}

fn reply(uuid: &str, text: &str, id: Option<&str>) -> Value {
    let mut message = json!({"content": [{"type": "text", "text": text}]});
    if let Some(id) = id {
        message["id"] = json!(id);
    }
    json!({"type": "assistant", "uuid": uuid, "timestamp": "2026-11-19T07:41:43.027Z",
        "message": message})
}

fn transcript(home: &Path, project: &str, session: &str) -> PathBuf {
    home.join("projects")
        .join(project)
        .join(format!("{session}.jsonl"))
}

/// A two-turn transcript in the standard project folder.
fn conversation(home: &Path, session: &str) -> PathBuf {
    let path = transcript(home, "d--synthetic-workspace", session);
    write_lines(
        &path,
        &[
            json!({"type": "queue-operation", "timestamp": "2026-11-19T07:40:59.034Z"}),
            prompt("u1", "Claude prompt"),
            reply("a1", "claude reply", Some("msg_01")),
        ],
    );
    path
}

/// A minimal agent host catalog: `(uri, provider, external, sdkSessionId, tombstoned, title)`.
#[allow(clippy::type_complexity)]
fn host_catalog(database: &Path, rows: &[(&str, &str, i64, Option<&str>, bool, Option<&str>)]) {
    fs::create_dir_all(database.parent().unwrap()).unwrap();
    let connection = Connection::open(database).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE sessions_v2 (session_uri TEXT PRIMARY KEY, provider TEXT NOT NULL,
                 external INTEGER, modified_time INTEGER NOT NULL DEFAULT 0, payload TEXT);
             CREATE TABLE chats_v2 (chat_uri TEXT PRIMARY KEY, owner_session_uri TEXT NOT NULL,
                 chat_order INTEGER, provider_data TEXT, metadata TEXT NOT NULL,
                 tombstoned INTEGER NOT NULL DEFAULT 0);",
        )
        .unwrap();
    for (uri, provider, external, sdk, tombstoned, title) in rows {
        connection
            .execute(
                "INSERT INTO sessions_v2 VALUES (?1, ?2, ?3, 1795000000000, ?4)",
                params![
                    uri,
                    provider,
                    external,
                    json!({"data": {"summary": title}}).to_string()
                ],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO chats_v2 VALUES (?1, ?2, 0, ?3, '{}', ?4)",
                params![
                    format!("ahp-chat://default/{uri}"),
                    uri,
                    sdk.map(|sdk| json!({"sdkSessionId": sdk}).to_string()),
                    tombstoned
                ],
            )
            .unwrap();
    }
}

struct Fixture {
    _directory: TempDir,
    home: PathBuf,
    code: PathBuf,
    index: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let home = directory.path().join("claude");
        let code = directory.path().join("Code").join("User");
        let index = directory.path().join("index.db");
        fs::create_dir_all(&code).unwrap();
        Self {
            _directory: directory,
            home,
            code,
            index,
        }
    }

    fn homes(&self) -> Homes {
        Homes {
            copilot: PathBuf::new(),
            claude: self.home.clone(),
            codex: PathBuf::new(),
        }
    }

    fn adapter(&self) -> Claude {
        Claude::new(&self.home, Ownership::default()).unwrap()
    }

    fn host_adapter(&self) -> VsCodeAgents {
        VsCodeAgents::new(&self.code, Driver::Claude, self.homes()).unwrap()
    }

    fn candidates(&self) -> Vec<Candidate> {
        let mut found = self.adapter().discover(&Cancellation::default()).unwrap();
        found
            .candidates
            .sort_by(|a, b| a.key.native.cmp(&b.key.native));
        found.candidates
    }

    fn messages(&self, candidate: &Candidate) -> Vec<Message> {
        let batch = self
            .adapter()
            .read_batch(candidate, 0, 1024 * 1024, &Cancellation::default())
            .unwrap();
        assert!(batch.eof);
        batch.messages
    }
}

fn scan_once(adapters: Vec<Arc<dyn AgentAdapter>>, index: &Path) {
    let adapter_count = adapters.len();
    let handle = scan::start(adapters, index.to_owned()).unwrap();
    let mut finished = 0;
    while finished < adapter_count {
        if let ScanEvent::Finished { error, .. } =
            handle.events.recv_timeout(Duration::from_secs(10)).unwrap()
        {
            assert!(error.is_none(), "{error:?}");
            finished += 1;
        }
    }
}

#[test]
fn discovery_lists_only_root_transcripts_with_uuid_names() {
    let fixtures = Fixture::new();
    conversation(&fixtures.home, NATIVE);
    // Sidechains, session folders, memory folders and anything without a UUID name stay out.
    let project = fixtures
        .home
        .join("projects")
        .join("d--synthetic-workspace");
    write_lines(
        &project
            .join(NATIVE)
            .join("subagents")
            .join("agent-xyz.jsonl"),
        &[prompt("u1", "sidechain")],
    );
    write_lines(
        &project.join("notes.jsonl"),
        &[prompt("u1", "not a session")],
    );
    write_lines(
        &project.join("memory").join("extra.jsonl"),
        &[prompt("u1", "memory")],
    );
    fs::write(project.join("unrelated.txt"), "not a transcript").unwrap();
    fs::create_dir(project.join("not-a-uuid.jsonl")).unwrap();

    let found = fixtures.candidates();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].key.agent, "claude");
    assert_eq!(found[0].key.native, NATIVE);
    assert_eq!(found[0].read_mode, ReadMode::Append);
    // Candidate paths grow out of the adapter's canonical source root.
    assert_eq!(
        found[0].events_path,
        fixtures
            .adapter()
            .source()
            .root
            .join("projects")
            .join("d--synthetic-workspace")
            .join(format!("{NATIVE}.jsonl"))
    );
    let report = fixtures
        .adapter()
        .discover(&Cancellation::default())
        .unwrap();
    assert!(report.diagnostics.is_empty());
}

#[test]
fn duplicate_session_ids_keep_the_newest_transcript_and_report_the_other() {
    let fixtures = Fixture::new();
    let older = transcript(&fixtures.home, "d--older", DUPLICATE);
    let newer = transcript(&fixtures.home, "d--newer", DUPLICATE);
    write_lines(
        &older,
        &[prompt("u1", "older copy"), reply("a1", "old", None)],
    );
    write_lines(
        &newer,
        &[prompt("u1", "newer copy"), reply("a1", "new", None)],
    );
    set_modified(&older, Duration::from_secs(0));
    set_modified(&newer, Duration::from_secs(60));

    let report = fixtures
        .adapter()
        .discover(&Cancellation::default())
        .unwrap();
    assert_eq!(report.candidates.len(), 1);
    assert!(
        report.candidates[0]
            .events_path
            .to_string_lossy()
            .contains("d--newer")
    );
    assert_eq!(report.diagnostics.len(), 1);
    assert!(report.diagnostics[0].description.contains("skipped"));
    assert!(
        report.diagnostics[0]
            .path
            .to_string_lossy()
            .contains("d--older")
    );
    assert_eq!(
        fixtures.messages(&report.candidates[0])[0].content,
        "newer copy"
    );
}

#[test]
fn summaries_prefer_the_latest_ai_title_then_the_first_prompt_then_the_id() {
    let fixtures = Fixture::new();
    // The latest ai-title in file order wins, even after the first prompt was found.
    let path = transcript(&fixtures.home, "d--titled", NATIVE);
    write_lines(
        &path,
        &[
            prompt("u1", "first prompt"),
            reply("a1", "hi", None),
            json!({"type": "ai-title", "aiTitle": "Stale name"}),
            prompt("u2", "second prompt"),
            json!({"type": "ai-title", "aiTitle": ""}),
            json!({"type": "ai-title", "aiTitle": "Latest name"}),
        ],
    );
    set_modified(&path, Duration::from_secs(0));
    let session = fixtures
        .adapter()
        .summarize(&fixtures.candidates().remove(0), &Cancellation::default())
        .unwrap();
    assert_eq!(session.name, "Latest name");

    // Without an ai-title the first visible user prompt names the session.
    let path = transcript(&fixtures.home, "d--untitled", NATIVE);
    write_lines(
        &path,
        &[prompt("u1", "first prompt"), reply("a1", "hi", None)],
    );
    set_modified(&path, Duration::from_secs(60));
    let session = fixtures
        .adapter()
        .summarize(&fixtures.candidates().remove(0), &Cancellation::default())
        .unwrap();
    assert_eq!(session.name, "first prompt");

    // Nothing visible at all: the UUID prefix remains.
    let path = transcript(&fixtures.home, "d--empty", NATIVE);
    write_lines(
        &path,
        &[json!({"type": "system", "content": "bookkeeping"})],
    );
    set_modified(&path, Duration::from_secs(120));
    let session = fixtures
        .adapter()
        .summarize(&fixtures.candidates().remove(0), &Cancellation::default())
        .unwrap();
    assert_eq!(session.name, &NATIVE[..8]);
}

#[test]
fn summaries_find_ai_titles_written_between_turns() {
    let fixtures = Fixture::new();
    write_lines(
        &transcript(&fixtures.home, "d--titled", NATIVE),
        &[
            prompt("u1", "first prompt"),
            reply("a1", "first reply", None),
            json!({"type": "ai-title", "aiTitle": "Stale name"}),
            prompt("u2", "second prompt"),
            json!({"type": "ai-title", "aiTitle": "Latest name"}),
            // Claude can write a title asynchronously before the next reply arrives.
            reply("a2", "later reply", None),
        ],
    );

    let session = fixtures
        .adapter()
        .summarize(&fixtures.candidates().remove(0), &Cancellation::default())
        .unwrap();
    assert_eq!(session.name, "Latest name");
}

#[test]
fn summaries_read_cwd_and_times_and_normalize_windows_prefixes() {
    let fixtures = Fixture::new();
    write_lines(
        &transcript(&fixtures.home, "d--synthetic-workspace", NATIVE),
        &[
            json!({"type": "user", "uuid": "u0", "timestamp": "2026-11-19T07:41:10.000Z",
                "cwd": "\\\\?\\D:\\synthetic-claude-workspace",
                "message": {"content": "extended prompt"}}),
            prompt("u1", "Claude prompt"),
            reply("a1", "claude reply", None),
        ],
    );
    let session = fixtures
        .adapter()
        .summarize(&fixtures.candidates().remove(0), &Cancellation::default())
        .unwrap();
    assert_eq!(
        session.workspace.as_deref(),
        Some("D:\\synthetic-claude-workspace")
    );
    assert_eq!(
        session.created.value().unwrap().to_rfc3339(),
        "2026-11-19T07:41:10+00:00"
    );
    assert_eq!(
        session.latest.value().unwrap().to_rfc3339(),
        "2026-11-19T07:41:43.027+00:00"
    );
    assert_eq!(
        session.first_assistant.value().unwrap().to_rfc3339(),
        "2026-11-19T07:41:43.027+00:00"
    );
}

#[test]
fn reading_keeps_text_and_image_metadata_and_skips_bookkeeping() {
    let fixtures = Fixture::new();
    write_lines(
        &transcript(&fixtures.home, "d--synthetic-workspace", NATIVE),
        &[
            json!({"type": "queue-operation", "timestamp": "2026-11-19T07:40:59.034Z"}),
            prompt("u1", "Claude prompt"),
            // The raw prompt carries an injected wrapper; the reader keeps the user text.
            json!({"type": "user", "uuid": "u2", "timestamp": "2026-11-19T07:41:20.000Z",
                "message": {"content": "<system-reminder>wrapped</system-reminder>image prompt"}}),
            json!({"type": "user", "uuid": "u3", "timestamp": "2026-11-19T07:41:21.000Z",
                "message": {"content": [{"type": "image", "source": {"type": "base64",
                    "media_type": "image/png", "data": "AAAA"}}]}}),
            json!({"type": "attachment", "rendered": "<system-reminder>x</system-reminder>"}),
            json!({"type": "assistant", "uuid": "a0", "timestamp": "2026-11-19T07:41:42.000Z",
                "message": {"content": [{"type": "thinking", "thinking": "quiet"}]}}),
            json!({"type": "assistant", "uuid": "a1", "timestamp": "2026-11-19T07:41:42.500Z",
                "message": {"content": [{"type": "tool_use", "name": "Bash"}]}}),
            json!({"type": "user", "uuid": "u4", "timestamp": "2026-11-19T07:41:42.900Z",
                "message": {"content": [{"type": "tool_result", "content": "noise"}]}}),
            // Compaction summaries, sidechains and system prompts are not real prompts.
            json!({"type": "user", "uuid": "u5", "timestamp": "2026-11-19T07:41:43.000Z",
                "isCompactSummary": true,
                "message": {"content": "This session is being continued from a previous"}}),
            json!({"type": "user", "uuid": "u6", "timestamp": "2026-11-19T07:41:43.100Z",
                "isSidechain": true, "message": {"content": "sidechain"}}),
            json!({"type": "user", "uuid": "u7", "timestamp": "2026-11-19T07:41:43.200Z",
                "promptSource": "system", "message": {"content": "<task-notification>"}}),
            reply("a2", "claude reply", Some("msg_01")),
            // Unknown record types and unknown fields are tolerated.
            json!({"type": "file-history-snapshot", "message": {"content": "opaque"}}),
            json!({"type": "banana", "uuid": "x", "future_field": {"deep": [1, 2]}}),
        ],
    );
    let candidate = fixtures.candidates().remove(0);
    let batch = fixtures
        .adapter()
        .read_batch(&candidate, 0, 1024 * 1024, &Cancellation::default())
        .unwrap();
    assert!(batch.diagnostics.is_empty());
    let content: Vec<_> = batch.messages.iter().map(|m| m.content.as_str()).collect();
    assert_eq!(
        content,
        ["Claude prompt", "image prompt", "", "claude reply"]
    );
    let roles: Vec<_> = batch.messages.iter().map(|m| m.role).collect();
    assert_eq!(roles, [Role::User, Role::User, Role::User, Role::Assistant]);
    // The image stays in the source file; only its media type is recorded.
    let image = &batch.messages[2];
    assert_eq!(image.attachments[0]["media_type"], "image/png");
    assert!(!image.attachments[0].to_string().contains("AAAA"));
    // The raw view keeps the unfiltered text behind a visible message.
    let adapter = agents::adapter_for(&candidate).unwrap();
    assert_eq!(
        adapter
            .original_message(&candidate, &batch.messages[1])
            .unwrap(),
        "<system-reminder>wrapped</system-reminder>image prompt"
    );
}

#[test]
fn appended_turns_resume_from_the_cursor_and_incomplete_tails_retry() {
    let fixtures = Fixture::new();
    let path = conversation(&fixtures.home, NATIVE);
    let adapter = fixtures.adapter();
    let candidate = fixtures.candidates().remove(0);
    let first = adapter
        .read_batch(&candidate, 0, 1024 * 1024, &Cancellation::default())
        .unwrap();
    assert!(first.eof && !first.incomplete_tail);
    assert_eq!(first.cursor, candidate.size);

    // An appended turn is found by probing and read from where the last read stopped.
    append_lines(&path, &[prompt("u2", "appended prompt")]);
    let probed = adapter.probe(&candidate, &Cancellation::default()).unwrap();
    assert!(probed.size > candidate.size);
    let batch = adapter
        .read_batch(&probed, first.cursor, 1024 * 1024, &Cancellation::default())
        .unwrap();
    assert_eq!(batch.messages[0].content, "appended prompt");
    assert!(batch.eof);

    // A partial final line stays out and does not advance the cursor; completing it retries.
    append_raw(
        &path,
        r#"{"type":"user","uuid":"u3","message":{"content":"par"#,
    );
    let probed = adapter.probe(&probed, &Cancellation::default()).unwrap();
    let partial = adapter
        .read_batch(&probed, batch.cursor, 1024 * 1024, &Cancellation::default())
        .unwrap();
    assert!(partial.eof && partial.incomplete_tail);
    assert!(partial.messages.is_empty());
    assert_eq!(partial.cursor, batch.cursor);
    append_raw(&path, "cis prompt\"}}\n");
    let probed = adapter.probe(&probed, &Cancellation::default()).unwrap();
    let retried = adapter
        .read_batch(
            &probed,
            partial.cursor,
            1024 * 1024,
            &Cancellation::default(),
        )
        .unwrap();
    assert_eq!(retried.messages[0].content, "parcis prompt");
    assert!(retried.eof && !retried.incomplete_tail);
}

#[test]
fn truncated_transcripts_report_an_error_instead_of_partial_content() {
    let fixtures = Fixture::new();
    let path = conversation(&fixtures.home, NATIVE);
    let adapter = fixtures.adapter();
    let candidate = fixtures.candidates().remove(0);
    let first = adapter
        .read_batch(&candidate, 0, 1024 * 1024, &Cancellation::default())
        .unwrap();
    // The file is replaced by a shorter one: the old cursor no longer means anything.
    fs::write(&path, "truncated\n").unwrap();
    let error = adapter
        .read_batch(
            &candidate,
            first.cursor,
            1024 * 1024,
            &Cancellation::default(),
        )
        .unwrap_err();
    assert!(error.to_string().contains("truncated"), "{error:#}");
    // A fresh candidate reads what the replacement now holds.
    let replaced = fixtures.candidates().remove(0);
    let batch = adapter
        .read_batch(&replaced, 0, 1024 * 1024, &Cancellation::default())
        .unwrap();
    assert!(batch.messages.is_empty() && batch.eof);
}

#[test]
fn malformed_records_are_reported_without_losing_their_neighbours() {
    let fixtures = Fixture::new();
    let path = transcript(&fixtures.home, "d--synthetic-workspace", NATIVE);
    write_lines(&path, &[prompt("u1", "before")]);
    append_raw(&path, "{broken\n");
    append_lines(&path, &[reply("a1", "after", None)]);
    let candidate = fixtures.candidates().remove(0);
    let batch = fixtures
        .adapter()
        .read_batch(&candidate, 0, 1024 * 1024, &Cancellation::default())
        .unwrap();
    assert_eq!(batch.messages.len(), 2);
    assert_eq!(batch.diagnostics.len(), 1);
    assert!(batch.diagnostics[0].description.contains("not imported"));
    assert_eq!(batch.diagnostics[0].offset, Some(batch.messages[0].end));
}

#[test]
fn cached_candidates_open_and_show_raw_without_a_host_catalog() {
    let fixtures = Fixture::new();
    conversation(&fixtures.home, NATIVE);
    let candidates = fixtures.candidates();
    // The catalog was never consulted; the candidate alone is enough to reopen the session,
    // including the reconstructed Claude home.
    let adapter = agents::adapter_for(&candidates[0]).unwrap();
    assert_eq!(adapter.source().agent, "claude");
    assert_eq!(
        Claude::for_candidate(&candidates[0]).unwrap().source().root,
        fixtures.adapter().source().root
    );
    let session = adapter
        .summarize(&candidates[0], &Cancellation::default())
        .unwrap();
    assert_eq!(session.name, "Claude prompt");
    let messages = fixtures.messages(&candidates[0]);
    assert_eq!(
        adapter
            .original_message(&candidates[0], &messages[0])
            .unwrap(),
        "Claude prompt"
    );
}

#[test]
fn ownership_follows_host_catalog_rows() {
    let fixtures = Fixture::new();
    let catalog = fixtures.code.join("globalStorage").join("agent-host.db");
    host_catalog(
        &catalog,
        &[
            (
                &format!("claude:/{HOST}"),
                "claude",
                0,
                Some(SDK),
                false,
                Some("Host title"),
            ),
            (
                &format!("claude:/{TOMBSTONED}"),
                "claude",
                0,
                Some(TOMBSTONED),
                true,
                None,
            ),
            (
                &format!("claude:/{EXTERNAL}"),
                "claude",
                1,
                Some(EXTERNAL),
                false,
                Some("Found it"),
            ),
        ],
    );
    let ownership = claude_ownership(&fixtures.code).unwrap();
    assert!(ownership.owned.contains(SDK));
    assert!(ownership.owned.contains(TOMBSTONED));
    assert!(!ownership.owned.contains(EXTERNAL));
    let hosted = &ownership.hosted[SDK];
    assert_eq!(hosted.agent, "vscode-agents-claude");
    assert_eq!(hosted.native, HOST);
    assert!(!ownership.hosted.contains_key(TOMBSTONED));

    // A catalog that exists but cannot be read is an error, not an empty exclusion set.
    fs::write(&catalog, b"not a database").unwrap();
    assert!(claude_ownership(&fixtures.code).is_err());
}

#[test]
fn native_and_host_scans_produce_one_owner_per_transcript() {
    let fixtures = Fixture::new();
    conversation(&fixtures.home, NATIVE);
    conversation(&fixtures.home, SDK);
    conversation(&fixtures.home, TOMBSTONED);
    conversation(&fixtures.home, EXTERNAL);
    host_catalog(
        &fixtures.code.join("globalStorage").join("agent-host.db"),
        &[
            (
                &format!("claude:/{HOST}"),
                "claude",
                0,
                Some(SDK),
                false,
                Some("Host title"),
            ),
            (
                &format!("claude:/{TOMBSTONED}"),
                "claude",
                0,
                Some(TOMBSTONED),
                true,
                None,
            ),
            (
                &format!("claude:/{EXTERNAL}"),
                "claude",
                1,
                Some(EXTERNAL),
                false,
                Some("Found it"),
            ),
        ],
    );
    let ownership = claude_ownership(&fixtures.code).unwrap();
    let adapters: Vec<Arc<dyn AgentAdapter>> = vec![
        Arc::new(Claude::new(&fixtures.home, ownership).unwrap()),
        Arc::new(fixtures.host_adapter()),
    ];
    scan_once(adapters, &fixtures.index);
    let store = Store::open(&fixtures.index).unwrap();
    let sessions = store.sessions(TimeMode::Latest).unwrap();
    let mut keys: Vec<_> = sessions.iter().map(|s| s.candidate.key.clone()).collect();
    keys.sort_by(|a, b| a.agent.cmp(&b.agent).then(a.native.cmp(&b.native)));
    // The SDK transcript belongs to the host; the deleted host session lists nowhere.
    assert_eq!(keys.len(), 3, "{keys:?}");
    assert_eq!(
        (keys[0].agent.as_str(), keys[0].native.as_str()),
        ("claude", NATIVE)
    );
    assert_eq!(
        (keys[1].agent.as_str(), keys[1].native.as_str()),
        ("claude", EXTERNAL)
    );
    assert_eq!(
        (keys[2].agent.as_str(), keys[2].native.as_str()),
        ("vscode-agents-claude", HOST)
    );
    let host = sessions
        .iter()
        .find(|s| s.candidate.key.agent == "vscode-agents-claude")
        .unwrap();
    assert_eq!(host.name, "Host title");
    assert!(host.available && host.indexed);
    let messages = store
        .message_infos(&host.candidate.key.storage_key())
        .unwrap();
    assert_eq!(messages.len(), 2);
}

#[test]
fn a_cached_native_row_moves_to_the_host_key_when_the_host_adopts_the_transcript() {
    let fixtures = Fixture::new();
    conversation(&fixtures.home, SDK);
    // The host does not know the session yet: a native scan indexes it under the claude source.
    let unowned = Arc::new(Claude::new(&fixtures.home, Ownership::default()).unwrap());
    scan_once(vec![unowned], &fixtures.index);
    let store = Store::open(&fixtures.index).unwrap();
    let sessions = store.sessions(TimeMode::Latest).unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].candidate.key.agent, "claude");
    let native_key = sessions[0].candidate.key.clone();
    drop(store);

    // The host adopts the transcript: the next native scan moves the cached row over.
    host_catalog(
        &fixtures.code.join("globalStorage").join("agent-host.db"),
        &[(
            &format!("claude:/{HOST}"),
            "claude",
            0,
            Some(SDK),
            false,
            Some("Host title"),
        )],
    );
    let ownership = claude_ownership(&fixtures.code).unwrap();
    assert_eq!(ownership.hosted[SDK].native, HOST);
    let owned = Arc::new(Claude::new(&fixtures.home, ownership).unwrap());
    scan_once(vec![owned], &fixtures.index);
    let store = Store::open(&fixtures.index).unwrap();
    let sessions = store.sessions(TimeMode::Latest).unwrap();
    assert_eq!(sessions.len(), 1, "{sessions:?}");
    let moved = &sessions[0].candidate.key;
    assert_eq!(moved.agent, "vscode-agents-claude");
    assert_eq!(moved.native, HOST);
    assert_ne!(moved.storage_key(), native_key.storage_key());
    // The indexed content travelled with the session.
    let messages = store.message_infos(&moved.storage_key()).unwrap();
    assert_eq!(messages.len(), 2);
}

#[test]
fn rescans_of_unchanged_transcripts_keep_the_index_stable() {
    let fixtures = Fixture::new();
    conversation(&fixtures.home, NATIVE);
    let adapter = Arc::new(fixtures.adapter());
    scan_once(vec![adapter.clone()], &fixtures.index);
    let store = Store::open(&fixtures.index).unwrap();
    let sessions = store.sessions(TimeMode::Latest).unwrap();
    assert_eq!(sessions.len(), 1);
    assert!(sessions[0].indexed && sessions[0].available);
    let count = store
        .message_infos(&sessions[0].candidate.key.storage_key())
        .unwrap()
        .len();
    drop(store);

    // A second scan of the unchanged transcript keeps the content as it is.
    scan_once(vec![adapter], &fixtures.index);
    let store = Store::open(&fixtures.index).unwrap();
    let sessions = store.sessions(TimeMode::Latest).unwrap();
    assert_eq!(sessions.len(), 1);
    assert!(sessions[0].indexed && sessions[0].available);
    assert_eq!(
        store
            .message_infos(&sessions[0].candidate.key.storage_key())
            .unwrap()
            .len(),
        count
    );
}

#[test]
fn legacy_cached_names_are_refreshed_without_reimporting_messages() {
    let fixtures = Fixture::new();
    write_lines(
        &transcript(&fixtures.home, "d--titled", NATIVE),
        &[
            prompt("u1", "first prompt"),
            reply("a1", "first reply", None),
            json!({"type": "ai-title", "aiTitle": "Latest name"}),
            prompt("u2", "second prompt"),
            reply("a2", "later reply", None),
        ],
    );
    let adapter = Arc::new(fixtures.adapter());
    scan_once(vec![adapter.clone()], &fixtures.index);

    // Simulate a row written before aiTitle support. The old fallback name must be repaired even
    // though the transcript itself has not changed.
    let mut store = Store::open(&fixtures.index).unwrap();
    let mut legacy = store.sessions(TimeMode::Latest).unwrap().remove(0);
    let key = legacy.candidate.key.storage_key();
    let count = store.message_infos(&key).unwrap().len();
    legacy.name = "first prompt".into();
    legacy.candidate.summary_version = Some(1);
    store.upsert_session(&legacy).unwrap();
    drop(store);

    scan_once(vec![adapter], &fixtures.index);
    let store = Store::open(&fixtures.index).unwrap();
    let repaired = store.sessions(TimeMode::Latest).unwrap().remove(0);
    assert_eq!(repaired.name, "Latest name");
    assert_eq!(repaired.candidate.summary_version, Some(2));
    assert_eq!(store.message_infos(&key).unwrap().len(), count);
}
