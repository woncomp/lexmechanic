# Add native Claude Code session support

## Context

Lexmechanic already reads Claude transcripts only when they belong to a VS Code Agents catalog. Add a standalone, read-only `claude` source for Claude Code’s own local history, with custom-home support, incremental indexing, search/open/export/Raw integration, and no duplicate ownership with VS Code Agents. No Anthropic SDK, network API, or index-schema change is needed.

## Verified Claude Code storage

Observed read-only across 3 local projects, 8 root transcripts, 12 subagent transcripts, and Claude Code 2.1.329/2.1.330. This is an internal, version-dependent format, so parsing must remain permissive.

```text
<claude-home>/
  history.jsonl                         # global prompt history; not a durable session index
  sessions/<pid>.json                   # live/process metadata; incomplete across stored sessions
  file-history/<sessionId>/...          # opaque backups; not needed by this adapter
  projects/<encoded-cwd>/
    <sessionUuid>.jsonl                 # top-level session to discover
    <sessionUuid>/subagents/
      agent-<agentId>.jsonl             # associated sidechain; do not list or merge
```

- Resolve `<claude-home>` from nonempty `CLAUDE_CONFIG_DIR`, otherwise `USERPROFILE`/`HOME` plus `.claude`. The project directory name is lossy (`D:\Workspace\x` becomes `D--Workspace-x`); obtain the workspace from record `cwd`, never by reversing the slug.
- Conversation rows have `type`, row-level `uuid`, `parentUuid`, `sessionId`, RFC3339 `timestamp`, `cwd`, and `isSidechain`, plus optional/version-dependent fields. Preserve file order; do not timestamp-sort the conversation.
- User `message.content` is a string or block array. Assistant rows observed each contain one content block; multiple rows can share API `message.id`, so retain the unique row `uuid` as the message ID and do not aggregate usage by row.
- Render only real user/assistant text and image metadata. Ignore tool calls/results, thinking, sidechains, system injections, attachments, API request blobs, file-history records, and unknown record types. Also exclude user rows with `isCompactSummary: true` rather than displaying compaction summaries as prompts.
- Repeated `ai-title` records can occur; use the latest applicable title in file order, then the first visible user prompt, then the UUID prefix. No `sessions-index.json` was found. Do not depend on `history.jsonl` or `sessions/<pid>.json` for titles or discovery.
- Live files append JSONL. Read complete lines from byte offsets, leave an unterminated tail for a later refresh, and tolerate unknown/new fields.

## Existing code to reuse

- `crates/core/src/agents/vscode_agents/claude.rs`: the exact Claude `jsonl::Format` implementation, including text/image mapping and current filtering.
- `crates/core/src/agents/jsonl.rs`: `summarize`, `read_batch`, and `original_message`, including bounded head/tail summaries, append checkpoints, invalid-line diagnostics, incomplete-tail handling, and Raw offsets.
- `crates/core/src/agents/mod.rs`: `AgentAdapter`, `source`, `candidate`, `adapter_for`, and `agent_name`.
- `crates/core/src/agents/vscode_agents/catalog.rs`: read-only host DB access and `sdkSessionId` ownership information.
- `crates/core/src/model.rs` and `scan.rs`: `ReadMode::Append`, `Discovery::reclassified`, unchanged-file fast paths, and cached-session reload behavior.

## Implementation

### 1. Share the Claude format and add missing metadata/filtering

Create `crates/core/src/agents/claude.rs` containing the standalone adapter and the relocated format (for example, `Claude` plus `ClaudeTranscript`). Remove `vscode_agents/claude.rs` and update `vscode_agents/mod.rs` to reuse the relocated format, mirroring its existing reuse of native Codex types.

- Move the current parser tests with it and add coverage for compact-summary rows, auxiliary/API/file-history records, and repeated assistant `message.id` values with distinct row UUIDs.
- Add an optional transcript-title hook to the shared JSONL summary path. Preserve host-supplied VS Code titles as highest priority; for standalone Claude choose the latest `ai-title`, then first visible user prompt, then UUID prefix. Use bounded head/tail metadata scans rather than a second full-body import, and retain the existing fast behavior for formats without titles.
- Normalize Windows extended-length `\\?\` prefixes in `cwd`, matching the Codex reader. Keep `refresh` as the default no-op because `ai-title` changes are appended to the transcript and therefore invalidate the candidate normally.

### 2. Implement native discovery and reading

In `agents/claude.rs`:

- Export `default_home()` and make `Homes::detect` call it so standalone and VS Code Agents home resolution cannot diverge.
- Implement `Claude::new(home, ownership)` and `Claude::for_candidate(candidate)`. Reconstruct the Claude home from `projects/<slug>/<uuid>.jsonl` for cached open/reload/Raw; this path must not require a VS Code catalog.
- Enumerate only immediate `projects/*/*.jsonl` files with UUID filenames. Do not recurse into session directories or `subagents/`. Use lowercase UUID stems as `SessionKey.native`, the Claude home as `Source.root`, and `ReadMode::Append` with the shared `candidate()` metadata.
- If duplicate UUID transcripts occur in multiple project directories, keep the newest modified candidate and emit a diagnostic instead of silently overwriting one.
- Delegate summaries, batches, and Raw view to `jsonl::{summarize, read_batch, original_message}` with no base segments. Unknown valid records remain ignored; malformed complete lines produce diagnostics; incomplete tails do not advance the cursor.
- Register `claude` in `agents/mod.rs` (`adapter_for`, `agent_name` = `Claude Code`, and module export).

### 3. Prevent duplicate VS Code Agents ownership

Add a focused read-only ownership query in `vscode_agents/catalog.rs` and expose it through `vscode_agents`:

- Read nonexternal Claude host rows and their `sdkSessionId`. Include tombstoned nonexternal IDs in the exclusion set so deleted Agents sessions do not reappear as standalone history; do not exclude `external = 1` rows merely discovered by the host.
- Return visible host session keys alongside owned SDK IDs so native discovery can emit existing `ReclassifiedSession` mappings from `<claude-source>:<sdkUuid>` to the visible `<vscode-agents-claude-source>:<hostUuid>` when needed.
- Resolve ownership from the same default/custom VS Code roots in `runtime::begin_scan`, then pass it to each native Claude adapter. Exclude owned SDK UUIDs from native candidates; visible host sessions remain owned by `VsCodeAgents`.
- Fail closed for ownership: if an existing host catalog cannot be read, report the error and skip native Claude registration for that scan. Do not discover without exclusions and do not invalidate cached native rows. Cached native open/reload/Raw remains available through `adapter_for`.

### 4. Register runtime, settings, and UI

Follow the native Codex integration pattern:

- Add `claude_sources: Option<Vec<PathBuf>>` to `app/src/persistence.rs`: `None` means the default home, `Some([])` disables native Claude, and explicit paths are custom homes.
- Extend `runtime.rs` refresh state/signatures and `begin_scan`. With no explicit roots, construct the source only when `<default-home>/projects` exists; always construct explicitly configured roots. Deduplicate adapters by source ID as today.
- Extend `workbench.rs` `SourceKind`, source picker, refresh/reset calls, and settings text with **Add Claude home…** and `Claude: CLAUDE_CONFIG_DIR or ~/.claude`.
- Register the already-existing `assets/agents/claude.svg` in `app/src/assets.rs` (`agent_icon`, `Assets::load`, `Assets::list`, and asset tests). Provider filters, search, opening, export, index-status grouping, and Sessions/Search tabs need no provider-specific changes.
- Update runtime test settings/refresh calls to use `Some([])` unless a test explicitly supplies a Claude fixture. Update `scripts/smoke-windows.ps1` to isolate `CLAUDE_CONFIG_DIR` and write an empty `claude_sources` setting so smoke runs cannot read real history.
- Update `README.md` supported-source tables, storage/title/filter behavior, custom-home settings, architecture, and current boundaries. Keep all fixtures synthetic; do not add real transcripts.

### 5. Add focused tests

Create `crates/core/tests/claude.rs` using `TempDir`, `serde_json::json!`, and the existing synchronous adapter/scan test conventions:

- Default/custom root discovery; root-only UUID matching; nested subagent, non-UUID, memory, file-history, and unrelated-file exclusion; duplicate UUID policy.
- Latest `ai-title`, first-prompt/UUID fallbacks, host-title precedence, `cwd`, created/latest/first-assistant times, and Windows path normalization.
- User/assistant text and image metadata; compact/system/tool/thinking/sidechain/API/file-history filtering; unknown fields and record types.
- Incremental append/probe behavior, malformed intermediate JSON diagnostics, incomplete-tail retry, truncation/replacement handling, and unchanged-file fast paths.
- Cached `adapter_for`, open/reload, and unfiltered `original_message` Raw view without a host catalog.
- Native plus VS Code Agents scans produce one owner; active/tombstoned/external ownership rules and reclassification work; an unreadable existing catalog fails closed without turning cached native sessions unavailable.
- Settings migration/persistence, explicit-empty source isolation, and standalone icon registration.

Retain and run the existing parser coverage in `core/tests/vscode_agents.rs` after the format move.

## Verification

```bash
cargo fmt --check
cargo test -p lexmechanic-core --test claude
cargo test -p lexmechanic-core --test vscode_agents
cargo test --workspace
```

Run `scripts/smoke-windows.ps1` with the existing synthetic Copilot fixture and a fresh application-data directory; verify its generated settings cannot discover real Claude history.

For native end-to-end verification, launch `cargo run -p lexmechanic` against an isolated temporary Claude home containing a synthetic root transcript and nested subagent transcript. Confirm:

1. The session appears under **Claude Code** with the latest AI title and transcript `cwd`; the subagent has no separate row.
2. Only real prompts/replies and image metadata render; compact summaries, tools, system/API records, and sidechains are absent.
3. Open, retain, search within/across sessions, export, and Raw view work.
4. Appending a new turn and using Refresh/Reload imports it; a partial final line is retried without losing earlier messages.
5. A second launch skips unchanged transcript bodies, and a custom Claude home survives settings reload.
6. A synthetic VS Code Agents fixture sharing an SDK transcript produces exactly one visible owner, with no native duplicate.
