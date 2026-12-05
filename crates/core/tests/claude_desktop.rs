use lexmechanic_core::{
    agents::{self, AgentAdapter, claude_desktop::ClaudeDesktop},
    model::*,
};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use tempfile::TempDir;

const DESKTOP: &str = "17d5ae8e-d161-45ec-b902-a200a4441309";
const CLI: &str = "7ac4cac0-1563-43a2-affe-29789282f79b";

struct Fixture {
    _directory: TempDir,
    home: PathBuf,
    bucket: PathBuf,
    metadata: PathBuf,
    transcript: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let home = directory.path().join("local-agent-mode-sessions");
        let bucket = home.join("96e58ca2").join("00000000");
        let metadata = bucket.join(format!("local_{DESKTOP}.json"));
        let transcript = bucket
            .join(&DESKTOP[..8])
            .join(".claude")
            .join("projects")
            .join("session")
            .join(format!("{CLI}.jsonl"));
        write_lines(
            &transcript,
            &[
                json!({"type":"queue-operation","timestamp":"2026-11-28T04:49:59Z"}),
                json!({"type":"user","uuid":"u1","timestamp":"2026-11-28T04:50:02Z",
                    "cwd":"C:\\internal\\host-cwd","message":{"content":"First prompt fallback"}}),
                json!({"type":"assistant","uuid":"a1","timestamp":"2026-11-28T04:50:10Z",
                    "message":{"content":[{"type":"text","text":"Desktop reply"}]}}),
            ],
        );
        let fixture = Self {
            _directory: directory,
            home,
            bucket,
            metadata,
            transcript,
        };
        fixture.write_metadata(
            "Claude driver session name bug",
            &["D:\\Workspace\\agent-chat-reader"],
        );
        fixture
    }

    fn write_metadata(&self, title: &str, folders: &[&str]) {
        fs::create_dir_all(self.bucket.as_path()).unwrap();
        fs::write(
            &self.metadata,
            serde_json::to_vec_pretty(&json!({
                "sessionId": format!("local_{DESKTOP}"),
                "cliSessionId": CLI,
                "cwd": "C:\\internal\\outputs",
                "userSelectedFolders": folders,
                "createdAt": 1795841402953i64,
                "lastActivityAt": 1795844014242i64,
                "title": title,
                "isArchived": false,
                "unrelatedFutureField": {"is": "ignored"}
            }))
            .unwrap(),
        )
        .unwrap();
    }

    fn adapter(&self) -> ClaudeDesktop {
        ClaudeDesktop::new(&self.home).unwrap()
    }

    fn candidate(&self, adapter: &ClaudeDesktop) -> Candidate {
        let report = adapter.discover(&Cancellation::default()).unwrap();
        assert!(report.diagnostics.is_empty(), "{:?}", report.diagnostics);
        assert_eq!(report.candidates.len(), 1);
        report.candidates.into_iter().next().unwrap()
    }
}

fn write_lines(path: &Path, lines: &[Value]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut file = fs::File::create(path).unwrap();
    for line in lines {
        writeln!(file, "{line}").unwrap();
    }
}

#[test]
fn desktop_metadata_supplies_identity_title_workspace_and_transcript_messages() {
    let fixtures = Fixture::new();
    let adapter = fixtures.adapter();
    let candidate = fixtures.candidate(&adapter);
    assert_eq!(candidate.key.agent, "claude-desktop");
    assert_eq!(candidate.key.native, format!("local_{DESKTOP}"));
    assert_eq!(
        candidate.events_path,
        adapter
            .source()
            .root
            .join(fixtures.transcript.strip_prefix(&fixtures.home).unwrap())
    );
    assert_eq!(candidate.read_mode, ReadMode::Append);
    assert_eq!(candidate.summary_version, Some(1));

    let session = adapter
        .summarize(&candidate, &Cancellation::default())
        .unwrap();
    assert_eq!(session.name, "Claude driver session name bug");
    assert_eq!(
        session.workspace.as_deref(),
        Some("D:\\Workspace\\agent-chat-reader")
    );
    assert_eq!(
        session.created.value().unwrap().to_rfc3339(),
        "2026-11-28T04:49:59+00:00"
    );
    assert_eq!(
        session.first_assistant.value().unwrap().to_rfc3339(),
        "2026-11-28T04:50:10+00:00"
    );

    let batch = adapter
        .read_batch(&candidate, 0, 1024 * 1024, &Cancellation::default())
        .unwrap();
    assert!(batch.eof);
    assert_eq!(batch.messages.len(), 2);
    assert_eq!(batch.messages[0].content, "First prompt fallback");
    assert_eq!(batch.messages[1].content, "Desktop reply");
    let raw = adapter
        .original_message(&candidate, &batch.messages[0])
        .unwrap();
    assert!(raw.contains("First prompt fallback"));
}

#[test]
fn changed_metadata_refreshes_an_unchanged_transcript() {
    let fixtures = Fixture::new();
    let adapter = fixtures.adapter();
    let candidate = fixtures.candidate(&adapter);
    let mut session = adapter
        .summarize(&candidate, &Cancellation::default())
        .unwrap();
    fixtures.write_metadata("Renamed in Desktop", &["D:\\one", r"\\?\D:\two"]);
    let refreshed = adapter.discover(&Cancellation::default()).unwrap();
    assert_eq!(refreshed.candidates[0].modified_ns, candidate.modified_ns);
    adapter.refresh(&mut session).unwrap();
    assert_eq!(session.name, "Renamed in Desktop");
    assert_eq!(session.workspace.as_deref(), Some("D:\\one · D:\\two"));
}

#[test]
fn cached_transcripts_reopen_without_desktop_metadata() {
    let fixtures = Fixture::new();
    let adapter = fixtures.adapter();
    let candidate = fixtures.candidate(&adapter);
    fs::remove_file(&fixtures.metadata).unwrap();

    let cached = agents::adapter_for(&candidate).unwrap();
    assert_eq!(cached.source().agent, "claude-desktop");
    let batch = cached
        .read_batch(&candidate, 0, 1024 * 1024, &Cancellation::default())
        .unwrap();
    assert!(batch.eof);
    assert_eq!(batch.messages.len(), 2);
}

#[test]
fn malformed_or_incomplete_metadata_does_not_hide_other_sessions() {
    let fixtures = Fixture::new();
    fs::write(fixtures.bucket.join("local_broken.json"), b"not json").unwrap();
    fs::write(
        fixtures
            .bucket
            .join("local_00000000-0000-4000-8000-000000000099.json"),
        serde_json::to_vec(&json!({
            "sessionId": "local_00000000-0000-4000-8000-000000000099",
            "cliSessionId": "00000000-0000-4000-8000-000000000098",
            "title": "Missing transcript"
        }))
        .unwrap(),
    )
    .unwrap();

    let report = fixtures
        .adapter()
        .discover(&Cancellation::default())
        .unwrap();
    assert_eq!(report.candidates.len(), 1);
    assert_eq!(report.diagnostics.len(), 2);
    assert!(
        report
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.description.contains("Cannot parse"))
    );
    assert!(
        report
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.description.contains("Cannot inspect"))
    );
}
