# Lexmechanic

A Windows x64 desktop session reader built with Rust and GPUI. It scans local Agent caches in read-only mode so you can browse, search, and export conversation history in one workspace. It supports **Copilot CLI, Copilot App, Claude Code, Claude Desktop, Codex, GitHub Copilot Chat in VS Code, and Copilot / Codex / Claude sessions in the VS Code Agents window**; no GitHub sign-in, Python, or model service is required.

## Usage

Run `Lexmechanic.exe` from the portable package. On first launch, it scans CLI / App sessions under `COPILOT_HOME` (defaults to `%USERPROFILE%\.copilot`) and discovers VS Code Copilot sessions under `%APPDATA%\Code\User` and `%APPDATA%\Code - Insiders\User`. If `globalStorage\agent-host.db` exists, it also reads VS Code Agents sessions (Codex defaults to `CODEX_HOME` or `%USERPROFILE%\.codex`; Claude defaults to `CLAUDE_CONFIG_DIR` or `%USERPROFILE%\.claude`). Claude Code sessions are read from the same Claude directory by default; Claude Desktop sessions default to `%LOCALAPPDATA%\Claude-3p\local-agent-mode-sessions`; Codex sessions are read from the same Codex directory by default. Use **Add Codex home…** to choose another directory containing `sessions` or `archived_sessions`, **Add Claude home…** to choose another Claude directory containing `projects`, and **Add Claude Desktop data…** to choose another local-agent catalog. In **Settings**, use **Add Copilot home…** to choose a directory containing `session-state` or the App `data.db`, and **Add VS Code User…** to choose a VS Code `User` directory containing `globalStorage` and `workspaceStorage`.

- Four-column table on the left: an untitled Agent icon column, date, workspace, and session name. Hover over an icon to see the Agent name. Date shows `MM-DD`; hover to see the full local date, time, and UTC offset. Sorting uses the full timestamp, not the displayed month and day. Older column widths are migrated automatically; the date column is narrower by default.
- **Scan order is independent of display order**: each Agent is scanned on its own worker thread, newest log-file modification time first, across all history. Results are inserted into one table by message time.
- **The list updates only on request**: sources are enumerated at launch or when you select **Refresh**. Changes to files, database WALs, or unrelated directories do not trigger a scan; filtering and sorting do not access the disk.
- Click **Latest message / First assistant** to switch the time mode. If the first Assistant timestamp is missing or invalid, the session sorts last; creation time is not used as a fallback. Times are normalized to UTC internally and displayed in local time.
- Click a row for a temporary preview. Double-click, press Enter, choose **Keep tab**, or double-click a tab to open it persistently. At most one preview tab is open; existing tabs are not duplicated. Drag tabs to reorder them, or right-click to close other tabs or tabs to the right.
- The right pane presents top-level User / Assistant messages as Notebook cells, with Markdown, syntax highlighting, text selection and copying, and Markdown export.
- The far-right pane navigates individual messages: hover over the bar to preview a message, or click a bar to jump to it. Long sessions use a separately scrolling navigation list. Focus the navigation with the keyboard, then use Up / Down to preview, Enter / Space to jump, and Esc to close the preview.
- Search all indexed top-level conversations from the **Search** tab in the left panel; use `Ctrl+F` to find text in the current session. Search uses case-insensitive literal substrings after Unicode normalization; input is not interpreted as regex, SQL, or search syntax.
- **A new global search prepares the index first**: if launch or **Refresh** is still running, search waits for it. It then checks only for new content in sessions already in the list; it does not enumerate directories again. Sessions newly created on disk appear in the list and search after **Refresh**.
- **Search results stay fixed**: the query and all pages come from the same read view, and **Next page / More matches** use that result snapshot. Disk additions, **Refresh**, and **Reload** do not restart a completed search or add new matches. Press Enter or submit the query again to check for new content. If an old match is no longer valid, the app reports that instead of jumping to another message.
- **Documents update only on request**: each open tab keeps its own content snapshot, so a new search updating the index does not change an open document. **Reload** rereads the session; Follow has been removed, so documents do not automatically follow appended content. Find, copy, and export use the current document version.
- **Unreadable entries**: names and other metadata are retained. When opened, the reading pane shows “Unable to read session content” and the reason; it does not fall back to old cached content. These entries are excluded from active content indexing, new searches, the indexed numerator, and the index-target denominator. The status bar reports unreadable / failed counts separately.
- **Sessions without assistant messages are hidden by default**: once a session is fully indexed and its main conversation contains no assistant messages, it is left out of the session list. Enable **Debug: Show Excluded Sessions** in Settings to list them again; their names then render in red and the session info card explains the exclusion. Search still covers their user messages.
- Persistent tabs, reading positions, folds, theme, font size, and column widths are saved in the app's own data directory. Temporary previews are not restored after restart.

Top-level conversations exclude tool calls, subagents, and system-only injections. Real user text inside known system wrappers is retained. Attachments are shown as metadata only: the app does not open attachments or remote images automatically, or execute session content. External HTTP(S) links are handed to the browser only when clicked.

### How Each Source Is Read

| Source | Session metadata | Conversation content |
| --- | --- | --- |
| Copilot CLI | `client_name` / `last_client_name` markers and names in `session-state\<id>\workspace.yaml` | Top-level user and assistant messages in `events.jsonl` |
| Copilot App | Read-only queries of `sessions` / `workspaces` in `data.db`; workspace paths are supplemented from `workspace.yaml` or `session-store.db` | `session-state\<id>\events.jsonl` in the same directory, using the CLI message filters |
| Claude Code | The latest `ai-title` record in the transcript, else the first visible user prompt, else the session id; workspace from the transcript `cwd` | Real user prompts and assistant text in `projects\<workspace>\<session>.jsonl` |
| Claude Desktop | `local_<id>.json` metadata in each account catalog: `title`, then `userSelectedFolders` for the workspace | Real user prompts and assistant text in the embedded `.claude\projects\session\<cliSessionId>.jsonl` transcript |
| VS Code | Copilot Chat sessions in `globalStorage\github.copilot-chat\session-store.db`; title indexes in each workspace's `state.vscdb` | Session snapshots and incremental replay from `workspaceStorage\<workspace>\chatSessions\<id>.jsonl` |
| Codex | Read-only access to `threads` (name, `source`, `originator`) in the highest-version `state_<n>.sqlite` in the Codex directory and `thread_name` in `session_index.jsonl`; the index name takes precedence, with the first user message used if it is missing | User and assistant `item_completed` messages in `rollout-*-<thread>[_<page>].jsonl[.zst]` under `sessions\Y\M\D` and `archived_sessions` |
| VS Code Agents - Copilot | Titles and working directories of `copilotcli` sessions in read-only queries of `globalStorage\agent-host.db` (`sessions_v2` / `chats_v2`) | Locate `session-state\<sdk>\events.jsonl` through `sdkSessionId`; uses the CLI message filters |
| VS Code Agents - Claude | As above, for `claude` sessions | Locate `<claude>\projects\*\<sdk>.jsonl` through `sdkSessionId`; retain only real user prompts and assistant text |
| VS Code Agents - Codex | As above, for `codex` sessions | Use `codex.threadId` in `agentSessionData\<id>\session.db` to locate `rollout-*-<thread>.jsonl[.zst]` under `sessions` or `archived_sessions`; read user and assistant `item_completed` messages |

In `workspace.yaml`, `last_client_name: github/cli` takes precedence when identifying Copilot CLI sessions, including sessions branched from Copilot App and continued in the CLI, regardless of the original `client_name` or App database registration. Without this marker, App-registered sessions belong to the App; other sessions with `client_name: github/cli` belong to the CLI. When ownership changes, tabs, reading positions, and still-readable content indexes are migrated to prevent duplicates. For a single workspace, the App name takes precedence over a generic title. App sessions with no local log but with a local directory or shared database record can show metadata, but are excluded from content indexing and index-target counts.

VS Code replays `kind=0/1/2` snapshots, assignments, and array appends. It shows only user text and assistant text fragments from visible requests, filtering hidden requests and tool fragments. If the title index is unavailable, it uses the snapshot title or first user message. If multiple transcript copies exist for a session, it uses the most recently modified one and shows a diagnostic. VS Code times are taken from request `timestamp` / `responseTimestamp` values (milliseconds); title-index activity time is not used as a substitute for the first assistant message time.

Codex lists only the user's own sessions: threads whose `source` contains `subagent` (subagents and guardian reviews) are hidden, and sessions with `originator` set to `vscode_agent_host` belong to VS Code Agents - Codex. Classification uses Codex state-store records first and reads the first rollout record only if the thread is absent from the store. Archived sessions are included. Page concatenation follows the same rules as VS Code Agents - Codex. When replaying compressed or paginated sessions, only lines containing `item_completed` or `session_meta` are parsed; other tool output and token records are not parsed as JSON.

Claude Code lists the root `projects\<workspace>\<session>.jsonl` transcripts of the Claude directory (`CLAUDE_CONFIG_DIR` or `%USERPROFILE%\.claude`) by their UUID file names. Session folders and their `subagents\` sidechain transcripts are never listed or merged. Only real prompts, assistant text and image metadata are messages; compaction summaries, injected meta text, system prompts, tool calls and results, thinking, attachments, API request records and unknown record types are ignored. Assistant rows can share one API message id, so each row's own `uuid` is the message id. Repeated `ai-title` records are common: the latest title in file order names the session, and appending a title invalidates the transcript normally so the next refresh picks it up. If the same session id appears in two workspace folders, the newest transcript is listed and a diagnostic reports the skipped copy. Transcripts that a VS Code Agents host already lists (`sdkSessionId`, including deleted host sessions) are not listed again; when the host adopts a transcript that was previously indexed as a standalone session, the cached row moves to the host's session so nothing is duplicated. If an existing host catalog cannot be read, native Claude discovery is skipped for that scan and an error is reported; cached sessions stay openable.

Claude Desktop reads `local_<desktopSessionId>.json` metadata files under each account catalog in `%LOCALAPPDATA%\Claude-3p\local-agent-mode-sessions`, then follows `cliSessionId` to the transcript under the corresponding `<desktopSessionIdPrefix>\.claude\projects\session\` directory. The Desktop title always wins over transcript titles or prompt text, and `userSelectedFolders` replaces the internal Desktop working directory as the displayed workspace. Multiple selected folders are joined with ` · `. Metadata changes refresh an unchanged transcript without re-importing messages; malformed metadata is reported as a diagnostic without hiding other Desktop sessions. Cached Desktop sessions remain openable even if their metadata file is temporarily unavailable.

VS Code Agents shows only sessions created in the Agents window (default conversations with `external=0` that have not been deleted); sessions discovered by the host from disk alone are not listed again. Sessions whose `workspace.yaml` identifies them as `github/cli` still belong to Copilot CLI. Titles come from the host directory summary, and the working directory is taken from the transcript path when available. A session with a title but no transcript is shown as unreadable; an empty session with neither a title nor transcript is hidden. Codex `.jsonl.zst` archives are decompressed and replayed as a whole snapshot (up to 1 GiB). Long Codex threads continue in page files (`rollout-*-<thread>_<page>.jsonl`): the page with the newest filename timestamp is the session file. The app follows each page's first record `history_base` `thread_id` and `end_byte_offset` back through earlier pages, truncates each earlier file at that offset, and concatenates them in order. Superseded tails within a page (such as an aborted turn) are omitted; a page chain can cross a fork to its parent thread. The concatenated session is replayed as a whole snapshot. If a preceding file cannot be found, the available portion is shown with a diagnostic. Claude subagent transcripts (`subagents\`) are not merged into the main conversation.

VS Code appended deltas can rewrite existing replies, so when new content is explicitly prepared, the session is replayed and its index rebuilt instead of being handled as a CLI-style append-only message. A damaged intermediate delta produces an explicit error so incomplete state is not mistaken for a complete conversation. An incomplete final line does not block the current read; the app uses the valid snapshot before the cutoff and prompts you to retry with a manual read later. Databases are opened read-only; the app does not register file watchers or replacement polling.

### Keyboard Shortcuts

| Shortcut | Action |
| --- | --- |
| Ctrl+Shift+F | Open the Search tab and search all sessions |
| Ctrl+Shift+S | Open the Sessions tab and focus the session list |
| Ctrl+F | Find in the current session |
| Up / Down | Select a row in the session list |
| Space / Enter | Preview / persistently open the selected row |
| Ctrl+Tab / Ctrl+Shift+Tab | Switch tabs |
| Ctrl+W / Ctrl+Shift+T | Close / restore the recently closed tab |
| Alt+Up / Alt+Down | Switch messages in the reading pane |
| F3 / Shift+F3 | Next / previous find match |
| F5 | Refresh sources |
| Esc | Exit a local state such as find, search, or settings |

### Data and Privacy

The index, configuration, and diagnostic logs are stored in `%LOCALAPPDATA%\Lexmechanic\data` (resolved through the standard Windows application directory API). On first launch, if that directory does not exist, data is automatically migrated from the old `%LOCALAPPDATA%\AgentChatReader\data` location. Set `LEXMECHANIC_DATA_DIR` to use a separate app data directory, for example, for synthetic-data testing.

The SQLite index contains conversation content and **is not encrypted**. Protect this directory according to the sensitivity of the original session data. The app does not upload sessions, and routine diagnostics do not log message content. Clearing the local index does not modify Agent caches; a notification is shown if an original source is missing, damaged, or unreadable.

Search results and open documents use private temporary SQLite snapshots in this directory. They do not copy the entire history index or keep all message content in memory. Snapshots are released when the corresponding document is closed, a search is replaced, or the app exits normally. Existing snapshots are not changed when **Refresh** / **Reload** rebuilds the active index.

Changing scan sources does not automatically erase existing history caches. To keep results only from the currently configured sources, choose **Clear local index**; the app will rebuild the index from the current sources.

Exports include the complete top-level conversation, not just current search matches; full local paths and attachment data are omitted by default. Export is explicitly refused until a session has been fully indexed. File identity in the index is verified with checkpoints and rebuilt when inconsistent. In the rare case that an external program modifies a source in place while preserving its size and modification time, clear the index and scan again.

## Build

Requires Windows x64, Visual Studio C++ Build Tools / MSVC, and the Windows SDK. The repository's `rust-toolchain.toml` pins the verified Rust toolchain; there is no need to change the global default toolchain.

```powershell
cargo run -p lexmechanic
cargo test --workspace
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
.\scripts\package-windows.ps1
```

Release outputs are `dist\Lexmechanic\Lexmechanic.exe` and `dist\Lexmechanic-windows-x64.zip`, including dependency license notices. The portable package has no installer, automatic updates, or code signing. A graphics card and driver that support the selected GPUI Windows GPU backend are required; if startup fails, check `Lexmechanic.log` in the app data directory.

GPUI Kit and its matching GPUI snapshot are pinned by version and `Cargo.lock`; do not replace either GPUI dependency independently. The Windows target statically links the C runtime through `.cargo\config.toml`, so the release package does not require a separate Visual C++ Redistributable installation.

## Architecture and Performance

- `crates\core`: Agent-independent identity and time models, synchronous adapter interfaces, separate adapters for CLI / App / Claude Code / Claude Desktop / Codex / VS Code / VS Code Agents (Copilot, Claude, Codex), shared Copilot event parsing and line-based Claude / Codex parsing, per-Agent scan workers, a single SQLite writer channel, incremental checkpoints, and literal search.
- `crates\app`: Native GPUI workspace, table and tab state, variable-height Notebook, message chunking and navigation, separate document and search threads, user-driven snapshots, preference persistence, and export.
- Summary scanning takes priority over historical content indexing. Opening a document has a separate read channel and does not wait behind the full history index.
- The UI renders only visible rows and message chunks. Very long messages are chunked so a giant cell cannot block layout; chunks of long messages use a plain-text code view to preserve all content. **Copy** and export still include the whole message.
- Content and render state have byte budgets and entity-count limits; switching tabs releases old render state. SQLite FTS5 trigram indexes narrow candidates for longer queries; short terms use a cancellable exact scan. Older requests cannot overwrite a newer selection.
- Incremental parsing consumes only new complete records within the captured file length. A partial JSON record does not advance the index cursor or leave search waiting indefinitely. Truncation, replacement, or checkpoint mismatch rebuilds the affected session on the next user action. Invalid intermediate lines retain explicit diagnostics while other sessions remain available.
- VS Code snapshots are replayed in the background, line by line, with cancellation support. At most one replayed session is retained, rather than keeping all historical state in memory. A single VS Code session still needs to be reconstructed in full, so memory use depends on its size.
- `assets\app\app-icon.ico` is the app icon (an unfurled old scroll at the top and a damaged, yellowed scroll end below). `crates\app\build.rs` embeds it as an exe resource; it is also used in the Windows title bar and taskbar. It includes multiple sizes from 16–256 px. The vector source is `assets\app\app-icon.svg` (sizes of 32 px and below use a simplified drawing without fine details).
- Icons in `assets\agents` are embedded in the executable; Copilot App and Claude Desktop keep PNG and VS Code uses SVG. Copilot CLI, Codex, VS Code Agents - Copilot, and VS Code Agents - Codex each have light and dark icons selected according to the current theme. VS Code Agents icons center on the corresponding driver mark with a vector Sessions mark overlaid in the lower-right. Claude Code and VS Code Agents - Claude use one icon each. The release package does not depend on the original icon paths.
- Rebuildable indexes use SQLite WAL / NORMAL: content, FTS, and cursor updates remain atomic within a transaction. After a power loss, unpersisted index progress can be regenerated from the original logs; this does not reduce persistence requirements for original data or settings files.

### Synthetic Data Validation

Do not add real private sessions to test fixtures. The commands below require a new output directory that does not already exist; the generator will not overwrite existing sources:

```powershell
cargo run -p lexmechanic-core --release --example fixtures -- generate target\synthetic 1000 100 4096
cargo run -p lexmechanic-core --release --example fixtures -- scan target\synthetic target\synthetic.sqlite
.\scripts\smoke-windows.ps1 `
    -Executable target\debug\Lexmechanic.exe `
    -CopilotHome target\synthetic `
    -DataDirectory target\synthetic-app
```

The generator deliberately makes file modification times run opposite to message times to verify that display sorting does not replace scan priority. You can also change the counts to `10000 100 4096` to validate a million-message scenario.

The following are historical baseline measurements for early core scanning / paginated queries. They do not include the source checks, result snapshot generation, or GPUI frame time added later, and do not represent current end-to-end global search latency.

Million-message measurement (10,000 sessions, 1,000,000 top-level messages, about 8 GiB of raw events): without an app index, the latest 50 summaries were available in about 0.56 seconds; the system file cache may already have been warm. One cache-validation pass took about 4.55 seconds, with the first batch of summaries available in about 1.12 seconds. A sample of the indexing process during the build used about 21 MiB of private memory, excluding the GPUI window and GPU resources.

Thirty consecutive measurements against the same million-message index in a static-runtime build gave a first-batch p95 of about 1.7 ms for a rare long query and about 8.6 ms and 20 ms for two- and three-character CJK queries, respectively. These results come from synthetic data on this machine and **are not guarantees across hardware**. Reproduce the measurements with `fixtures recent SOURCE NEW_DATABASE` and `fixtures search DATABASE`.

An additional log of about 269 MiB contained 128 top-level messages of about 1 MiB each; one full indexing pass took about 13 seconds. Large-content search batches by both message count and a 2 MiB byte budget. In measurements, the first two matches returned in about 29–40 ms, with later matches returned afterward instead of waiting to collect all 128 messages first.

Performance work includes bounded indexing bursts for newer sessions while still yielding to other work during very large historical logs; trigram candidates for rare queries and date-index iteration for common queries; and cursors for short terms and later pages instead of rescanning from the start and skipping all earlier pages. Frame time, different DPI settings, and native interaction with very long content still need separate evaluation; search time is not a measure of UI responsiveness.

## Current Limitations

Currently supported sources are Copilot CLI, Copilot App, Claude Code, Claude Desktop, Codex, VS Code Copilot Chat, and Copilot / Claude / Codex sessions from VS Code Agents. The platform target remains Windows x64. Other Agent implementations, tool timelines, subagent trees, automatic summaries, semantic search, editing / continuing conversations, and cloud sync are not provided. Attachments remain metadata-only, and remote images remain blocked. Mouse selection across chunks is not combined into a whole-message selection; use the message-level **Copy** action. For arbitrarily long Markdown, chunking prioritizes preserving the complete source over formatting continuity across chunks.
