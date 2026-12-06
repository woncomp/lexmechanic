use crate::{
    document::{CachedChunk, Document, DocumentRow, SESSION_CARD_HEIGHT, TRAILING_SPACER_HEIGHT},
    persistence::{Bookmark, ReadingPosition, RecentSession, Settings},
    runtime::SEARCH_HIT_LIMIT,
    runtime::{Event, Runtime},
    session_table::{DATE_COLUMN, SORT_SELECTOR_HEADER_WIDTH, SessionTable, migrate_widths},
    tabs::Tabs,
};
use gpui_kit::{
    assets::IconName as AssetIconName,
    base::SelectableText,
    component::{
        ElementExt,
        button::{Button, ButtonVariants},
        input::{Input, InputEvent, InputState, NumberInput},
        kbd::Kbd,
        menu::{ContextMenuExt, DropdownMenu, PopupMenuItem},
        resizable::{ResizableState, h_resizable, resizable_panel},
        scroll::ScrollableElement,
        switch::Switch,
        table::{DataTable, TableEvent, TableState},
        text::{RangeHighlight, TextView, TextViewState},
        *,
    },
    prelude::FluentBuilder,
    *,
};
use lexmechanic_core::{
    model::{Cancellation, MessageUsage, Role, Session, TimeMode},
    scan::{ScanEvent, ScanProgress},
    search::{HitKind, SearchCursor, SearchHit, SearchQuery},
};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    ops::RangeInclusive,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

const SETTINGS_TAB: &str = "__settings__";
const LOGS_TAB: &str = "__logs__";

#[path = "bookmarks.rs"]
pub(crate) mod bookmarks;
#[path = "index_status.rs"]
pub(crate) mod index_status;
#[path = "message_rail.rs"]
pub(crate) mod message_rail;
#[path = "search_results.rs"]
pub(crate) mod search_results;

use bookmarks::BookmarkRow;
use search_results::{SearchResults, SearchRow, SearchScroll};

actions!(
    reader,
    [
        FindAll,
        ShowSessions,
        ShowBookmarks,
        FindDocument,
        CloseTab,
        ReopenTab,
        NextTab,
        PreviousTab,
        OpenSelected,
        PreviewSelected,
        NextMessage,
        PreviousMessage,
        Escape,
        Refresh,
        NextHit,
        PreviousHit
    ]
);

const TAB_HEIGHT: Pixels = px(32.);

// Shared with the region tab tooltips so the hints cannot drift from the bindings.
const SESSIONS_HOTKEY: &str = "ctrl-shift-s";
const BOOKMARKS_HOTKEY: &str = "ctrl-shift-b";
const SEARCH_HOTKEY: &str = "ctrl-shift-f";
/// How long the launch hotkey reminders stay on screen.
const HINT_DURATION: Duration = Duration::from_secs(6);
/// How long a history write waits after the last actual change to the recently viewed list.
const RECENT_SAVE_DEBOUNCE: Duration = Duration::from_secs(10);
/// Clamping range for the configurable history size on the Settings tab.
const RECENT_LIMIT_RANGE: RangeInclusive<usize> = 1..=500;
/// Height of one session-title row in the recently viewed list, matching search session
/// headers.
const RECENT_ROW_HEIGHT: Pixels = px(32.);
/// Height of the last-activated-message row under a recent session, matching search hits.
const RECENT_MESSAGE_HEIGHT: Pixels = px(76.);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SidebarRegion {
    Sessions,
    Bookmarks,
    Search,
}

impl SidebarRegion {
    const ALL: [SidebarRegion; 3] = [Self::Sessions, Self::Bookmarks, Self::Search];

    const fn label(self) -> &'static str {
        match self {
            Self::Sessions => "Sessions",
            Self::Bookmarks => "Bookmarks",
            Self::Search => "Search",
        }
    }

    /// The hotkey that opens this region, shared with the key bindings.
    const fn hotkey(self) -> &'static str {
        match self {
            Self::Sessions => SESSIONS_HOTKEY,
            Self::Bookmarks => BOOKMARKS_HOTKEY,
            Self::Search => SEARCH_HOTKEY,
        }
    }

    const fn tab_index(self) -> usize {
        match self {
            Self::Sessions => 0,
            Self::Bookmarks => 1,
            Self::Search => 2,
        }
    }
}

#[cfg(test)]
mod sidebar_region_tests {
    use super::SidebarRegion;

    #[test]
    fn sidebar_region_tab_indices() {
        assert_eq!(SidebarRegion::ALL.map(|region| region.tab_index()), [0, 1, 2]);
    }
}

#[cfg(test)]
mod recent_tests {
    use super::{RecentSession, Role, promote_recent};

    fn entry(key: &str, message_id: &str, preview: &str) -> RecentSession {
        RecentSession {
            key: key.into(),
            viewed_at: 0,
            message_id: message_id.into(),
            role: Role::User,
            preview: preview.into(),
        }
    }

    #[test]
    fn a_new_session_is_recorded_at_the_front_with_its_message() {
        let mut recents = vec![entry("b", "m2", "older")];
        assert!(promote_recent(&mut recents, "a", Some(("m1", Role::Assistant, "newest")), 30, 5));
        assert_eq!(recents.len(), 2);
        assert_eq!(recents[0].key, "a");
        assert_eq!(recents[0].message_id, "m1");
        assert_eq!(recents[0].role, Role::Assistant);
        assert_eq!(recents[0].preview, "newest");
        assert_eq!(recents[0].viewed_at, 5);
        assert_eq!(recents[1].key, "b");
    }

    #[test]
    fn re_activating_the_newest_session_with_the_same_message_changes_nothing() {
        let mut recents = vec![entry("a", "m1", "kept")];
        assert!(!promote_recent(&mut recents, "a", Some(("m1", Role::User, "kept")), 30, 9));
        assert_eq!(recents[0].viewed_at, 0, "the no-op must not bump the timestamp");
        assert!(!promote_recent(&mut recents, "a", None, 30, 9));
        assert_eq!(recents.len(), 1);
    }

    #[test]
    fn a_changed_message_updates_the_entry_in_place_and_bumps_the_timestamp() {
        let mut recents = vec![entry("a", "m1", "old")];
        assert!(promote_recent(&mut recents, "a", Some(("m2", Role::Assistant, "new")), 30, 7));
        assert_eq!(recents.len(), 1);
        assert_eq!(recents[0].message_id, "m2");
        assert_eq!(recents[0].role, Role::Assistant);
        assert_eq!(recents[0].preview, "new");
        assert_eq!(recents[0].viewed_at, 7);
    }

    #[test]
    fn an_older_session_is_promoted_and_keeps_its_last_message() {
        let mut recents = vec![entry("b", "m2", "newer"), entry("a", "m1", "older")];
        // Re-opening "a" without a message keeps its recorded one but moves it to the front.
        assert!(promote_recent(&mut recents, "a", None, 30, 3));
        assert_eq!(recents.len(), 2);
        assert_eq!(recents[0].key, "a");
        assert_eq!(recents[0].message_id, "m1");
        assert_eq!(recents[0].viewed_at, 3);
        assert_eq!(recents[1].key, "b");
    }

    #[test]
    fn the_list_is_trimmed_to_the_limit() {
        let mut recents = (0..5)
            .map(|index| entry(&format!("s{index}"), "m", "p"))
            .collect::<Vec<_>>();
        assert!(promote_recent(&mut recents, "s5", Some(("m", Role::User, "p")), 4, 1));
        assert_eq!(recents.len(), 4);
        assert_eq!(recents[0].key, "s5");
        assert_eq!(recents.last().unwrap().key, "s2");
    }
}

/// The data directories the user can add, one per kind of source.
#[derive(Clone, Copy)]
enum SourceKind {
    Copilot,
    VsCode,
    Codex,
    Claude,
    ClaudeDesktop,
}

/// Icon shown on a tab. Agent artwork carries fixed brand colors and renders
/// through `img()`; the Settings gear is a themed component icon.
#[derive(Clone, Copy)]
enum TabIcon {
    Agent(&'static str),
    Settings,
}

impl TabIcon {
    fn element(self) -> AnyElement {
        match self {
            TabIcon::Agent(path) => img(crate::assets::icon_source(path, 14.))
                .size(px(14.))
                .flex_shrink_0()
                .object_fit(ObjectFit::Contain)
                .into_any_element(),
            TabIcon::Settings => Icon::new(IconName::Settings)
                .size(px(14.))
                .into_any_element(),
        }
    }
}

#[derive(Clone)]
struct DraggedTab {
    key: String,
    title: String,
    icon: Option<TabIcon>,
}

impl Render for DraggedTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .h(TAB_HEIGHT)
            .px_3()
            .gap_1()
            .bg(cx.theme().tab_active)
            .border_1()
            .border_color(cx.theme().border)
            .shadow_md()
            .text_sm()
            .text_color(cx.theme().tab_active_foreground)
            .children(self.icon.map(TabIcon::element))
            .child(
                div()
                    .max_w(px(190.))
                    .overflow_hidden()
                    .text_ellipsis()
                    .child(self.title.clone()),
            )
    }
}

pub struct Workbench {
    runtime: Runtime,
    pub table: Entity<TableState<SessionTable>>,
    sessions: HashMap<String, Arc<Session>>,
    tabs: Tabs,
    tab_scroll: ScrollHandle,
    scrolled_tab: Option<String>,
    document: Option<Document>,
    settings: Settings,
    search_input: Entity<InputState>,
    filter_input: Entity<InputState>,
    find_input: Entity<InputState>,
    focus: FocusHandle,
    doc_focus: FocusHandle,
    rail_focus: FocusHandle,
    focus_document: bool,
    generation: u64,
    doc_cancel: Cancellation,
    query_generation: u64,
    query_cancel: Cancellation,
    query_due: Option<Instant>,
    query_local: bool,
    query_text: String,
    hits: Vec<SearchHit>,
    hits_complete: bool,
    /// Further pages of a local find.
    more_hits: Option<SearchCursor>,
    hit_index: usize,
    /// Global search results, grouped by session over `hits`.
    results: SearchResults,
    search_capped: bool,
    search_rows: Vec<SearchRow>,
    search_scroll: SearchScroll,
    collapsed_groups: HashSet<String>,
    /// Whether the current hits belong to global search rather than local document find.
    search_mode: bool,
    sidebar_region: SidebarRegion,
    /// Which region tab the pointer is over, for its hotkey tooltip.
    hovered_region: Option<SidebarRegion>,
    /// Live bounds of the region switcher's row and tabs, recorded on prepaint,
    /// for anchoring the hotkey tooltips directly below each tab.
    tab_bar_row_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
    region_tab_bounds: Rc<RefCell<[Option<Bounds<Pixels>>; 3]>>,
    bookmark_rows: Vec<BookmarkRow>,
    collapsed_bookmark_groups: HashSet<String>,
    bookmark_jump_pending: Option<(String, String)>,
    bookmark_scroll: ScrollHandle,
    recents_scroll: ScrollHandle,
    /// Recently viewed sessions being built up. Kept apart from `settings.recents`, which
    /// holds the last written snapshot, so unrelated saves never leak history changes to
    /// disk ahead of the debounced history write.
    recents: Vec<RecentSession>,
    /// The snapshot of the history the search region shows. Refreshed each time the list is
    /// about to appear, so it stays stable while visible — browsing keeps recording into
    /// `recents` without reshuffling what is on screen right now.
    display_recents: Vec<RecentSession>,
    /// When the next history write is due; armed only when the history actually changed.
    recents_save_due: Option<Instant>,
    /// Numeric control for the history size on the Settings tab.
    recent_limit_input: Entity<InputState>,
    /// Loaded history size waiting to be shown in `recent_limit_input`; consumed in render,
    /// the only place that has the window handle `set_value` needs.
    recent_limit_seed: Option<usize>,
    find_visible: bool,
    diagnostics: Vec<String>,
    status: String,
    progress: HashMap<String, ScanProgress>,
    catalog_run: u64,
    /// Whether the latest catalog run has finished scanning and indexing.
    catalog_done: bool,
    search_state: String,
    active_query: Option<SearchQuery>,
    finished: HashSet<String>,
    reclassified: HashSet<String>,
    save_due: Option<Instant>,
    /// While set, the launch hotkey reminders are shown; cleared on timeout or use.
    hint_due: Option<Instant>,
    restore_pending: Option<String>,
    jump_pending: Option<(i64, usize, usize)>,
    settings_path: PathBuf,
    role_filter: Option<Role>,
    workspace_scope: bool,
    date_filter: Option<i64>,
    find_collapsed: Option<(String, HashSet<String>)>,
    _subscriptions: Vec<Subscription>,
}

impl Workbench {
    pub fn new(directory: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Search titles and messages")
        });
        let filter_input = cx
            .new(|cx| InputState::new(window, cx).placeholder("Filter workspace or session name"));
        let find_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Find in conversation  ·  Enter / F3")
        });
        let recent_limit_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("30")
                .step(1.)
                .min(1.)
                .max(500.)
        });
        let rail_focus = cx.focus_handle().tab_stop(true);
        let owner = cx.weak_entity();
        let table = cx.new(|cx| {
            TableState::new(
                SessionTable {
                    rows: Vec::new(),
                    visible: Vec::new(),
                    mode: TimeMode::Latest,
                    filter: String::new(),
                    agent_filter: None,
                    days: Some(30),
                    selected: None,
                    widths: Vec::new(),
                    sort_column: DATE_COLUMN,
                    descending: true,
                    show_excluded: false,
                    owner,
                },
                window,
                cx,
            )
            .row_header(false)
            .col_movable(false)
        });
        let mut subscriptions = Vec::new();
        subscriptions.push(cx.on_focus(&rail_focus, window, |this, _, cx| {
            if let Some(document) = &mut this.document {
                document.rail.focus(
                    document
                        .messages
                        .get(document.current)
                        .map(|message| message.info.rowid),
                );
                cx.notify();
            }
        }));
        subscriptions.push(cx.on_blur(&rail_focus, window, |this, _, cx| {
            if let Some(document) = &mut this.document {
                document.rail.blur();
                document.follow_current();
                cx.notify();
            }
        }));
        subscriptions.push(cx.observe_window_appearance(window, |this, window, cx| {
            if this.settings.dark.is_none() {
                Theme::sync_system_appearance(Some(window), cx);
            }
        }));
        subscriptions.push(cx.on_release(|this, _| {
            this.save_position();
            this.settings.recents = this.recents.clone();
            this.doc_cancel.cancel();
            this.query_cancel.cancel();
            if let Err(error) = this.runtime.shutdown(this.settings.clone()) {
                tracing::error!(%error, "Cannot save final reading state");
                if let Err(error) = crate::persistence::save(&this.settings_path, &this.settings) {
                    tracing::error!(%error, "Cannot preserve recovery reading state");
                }
            }
        }));
        subscriptions.push(
            cx.subscribe_in(&search_input, window, |this, input, event, _, cx| {
                if matches!(event, InputEvent::Change | InputEvent::PressEnter { .. }) {
                    this.query_local = false;
                    this.queue_search(cx);
                    // Clearing the box, by hand or with its clear button, ends the search at
                    // once and brings the recents list back: snapshot the history so the
                    // list reappears settled, with everything viewed since it was last seen.
                    if input.read(cx).value().is_empty() {
                        this.search_mode = false;
                        this.display_recents = this.recents.clone();
                    }
                }
            }),
        );
        subscriptions.push(
            cx.subscribe_in(&recent_limit_input, window, |this, input, event, window, cx| {
                if matches!(event, InputEvent::Change | InputEvent::PressEnter { .. }) {
                    this.apply_recent_limit(input, window, cx);
                }
            }),
        );
        subscriptions.push(
            cx.subscribe_in(
                &find_input,
                window,
                |this, _, event, window, cx| match event {
                    InputEvent::Change => {
                        this.query_local = true;
                        this.queue_search(cx);
                    }
                    InputEvent::PressEnter { .. } => this.step_hit(false, window, cx),
                    _ => {}
                },
            ),
        );
        subscriptions.push(
            cx.subscribe_in(&filter_input, window, |this, _, event, _, cx| {
                if matches!(event, InputEvent::Change) {
                    let value = this.filter_input.read(cx).value().to_string();
                    this.table.update(cx, |table, cx| {
                        SessionTable::update_rows(
                            table,
                            |data| {
                                data.filter = value;
                                data.refilter();
                            },
                            cx,
                        );
                    });
                }
            }),
        );
        subscriptions.push(cx.subscribe_in(
            &table,
            window,
            |this, table, event, _, cx| match event {
                TableEvent::SelectRow(index) => {
                    let key = table
                        .read(cx)
                        .delegate()
                        .at(*index)
                        .map(|session| session.candidate.key.storage_key());
                    this.table
                        .update(cx, |table, _| table.delegate_mut().selected = key);
                }
                TableEvent::ColumnWidthsChanged(widths) => {
                    this.settings.column_widths =
                        widths.iter().map(|width| f32::from(*width)).collect();
                    this.table.update(cx, |table, _| {
                        table.delegate_mut().widths = this.settings.column_widths.clone();
                    });
                    this.save_due = Some(Instant::now() + Duration::from_secs(1));
                }
                _ => {}
            },
        ));
        cx.bind_keys([
            KeyBinding::new(SEARCH_HOTKEY, FindAll, Some("Lexmechanic")),
            KeyBinding::new(SESSIONS_HOTKEY, ShowSessions, Some("Lexmechanic")),
            KeyBinding::new(BOOKMARKS_HOTKEY, ShowBookmarks, Some("Lexmechanic")),
            KeyBinding::new("ctrl-f", FindDocument, Some("Lexmechanic")),
            KeyBinding::new("ctrl-w", CloseTab, Some("Lexmechanic")),
            KeyBinding::new("ctrl-shift-t", ReopenTab, Some("Lexmechanic")),
            KeyBinding::new("ctrl-tab", NextTab, Some("Lexmechanic")),
            KeyBinding::new("ctrl-shift-tab", PreviousTab, Some("Lexmechanic")),
            KeyBinding::new("enter", OpenSelected, Some("DataTable")),
            KeyBinding::new("space", PreviewSelected, Some("DataTable")),
            KeyBinding::new("alt-down", NextMessage, Some("ReaderDocument")),
            KeyBinding::new("alt-up", PreviousMessage, Some("ReaderDocument")),
            KeyBinding::new("escape", Escape, Some("Lexmechanic")),
            KeyBinding::new("f5", Refresh, Some("Lexmechanic")),
            KeyBinding::new("f3", NextHit, Some("Lexmechanic")),
            KeyBinding::new("shift-f3", PreviousHit, Some("Lexmechanic")),
        ]);
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            loop {
                executor.timer(Duration::from_millis(50)).await;
                if this.update(cx, |this, cx| this.poll(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        let settings_path = directory.join("settings.json");
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        Self {
            runtime: Runtime::new(directory),
            table,
            sessions: HashMap::new(),
            tabs: Tabs::default(),
            tab_scroll: ScrollHandle::new(),
            scrolled_tab: None,
            document: None,
            settings: Settings::default(),
            search_input,
            filter_input,
            find_input,
            recent_limit_input,
            focus,
            doc_focus: cx.focus_handle(),
            rail_focus,
            focus_document: false,
            generation: 0,
            doc_cancel: Cancellation::default(),
            query_generation: 0,
            query_cancel: Cancellation::default(),
            query_due: None,
            query_local: false,
            query_text: String::new(),
            hits: Vec::new(),
            hits_complete: true,
            more_hits: None,
            hit_index: 0,
            results: SearchResults::default(),
            search_capped: false,
            search_rows: Vec::new(),
            search_scroll: SearchScroll::new(),
            collapsed_groups: HashSet::new(),
            search_mode: false,
            sidebar_region: SidebarRegion::Sessions,
            hovered_region: None,
            tab_bar_row_bounds: Rc::new(RefCell::new(None)),
            region_tab_bounds: Rc::new(RefCell::new([None; 3])),
            bookmark_rows: Vec::new(),
            collapsed_bookmark_groups: HashSet::new(),
            bookmark_jump_pending: None,
            bookmark_scroll: ScrollHandle::new(),
            recents_scroll: ScrollHandle::new(),
            recents: Vec::new(),
            display_recents: Vec::new(),
            recents_save_due: None,
            recent_limit_seed: None,
            find_visible: false,
            diagnostics: Vec::new(),
            status:
                "Discovering Copilot CLI, Copilot App, Codex, VS Code and VS Code Agents sessions…"
                    .into(),
            progress: HashMap::new(),
            catalog_run: 0,
            catalog_done: false,
            search_state: String::new(),
            active_query: None,
            finished: HashSet::new(),
            reclassified: HashSet::new(),
            save_due: None,
            hint_due: Some(Instant::now() + HINT_DURATION),
            restore_pending: None,
            jump_pending: None,
            settings_path,
            role_filter: None,
            workspace_scope: false,
            date_filter: None,
            find_collapsed: None,
            _subscriptions: subscriptions,
        }
    }

    fn report(&mut self, result: anyhow::Result<()>) {
        if let Err(error) = result {
            self.error(format!("{error:#}"));
        }
    }

    fn error(&mut self, message: String) {
        tracing::error!(message = %message, "Reader operation failed");
        self.status = message.clone();
        self.diagnostics.push(message);
        if self.diagnostics.len() > 200 {
            self.diagnostics.remove(0);
        }
    }

    fn open_logs(&mut self, cx: &mut Context<Self>) {
        self.save_position();
        self.tabs.open(LOGS_TAB.to_owned(), "Logs".to_owned(), true);
        self.save_due = Some(Instant::now() + Duration::from_secs(1));
        cx.notify();
    }

    fn poll(&mut self, cx: &mut Context<Self>) {
        let started = Instant::now();
        let mut changed = Vec::new();
        let mut notify = false;
        for _ in 0..64 {
            let Ok(event) = self
                .runtime
                .events
                .try_recv()
                .or_else(|_| self.runtime.catalog_events.try_recv())
            else {
                break;
            };
            notify = true;
            match event {
                Event::Ready {
                    sessions,
                    mut settings,
                } => {
                    settings.column_widths = migrate_widths(&settings.column_widths);
                    if let Some(dark) = settings.dark {
                        Theme::change(
                            if dark {
                                ThemeMode::Dark
                            } else {
                                ThemeMode::Light
                            },
                            None,
                            cx,
                        );
                    } else {
                        Theme::sync_system_appearance(None, cx);
                    }
                    self.table.update(cx, |table, cx| {
                        table.delegate_mut().mode = settings.mode;
                        table.delegate_mut().widths = settings.column_widths.clone();
                        table.delegate_mut().show_excluded = settings.show_excluded_sessions;
                        table.refresh(cx);
                    });
                    self.settings = settings;
                    self.recents = self.settings.recents.clone();
                    // Seed the display snapshot with the launch read; it is refreshed again
                    // whenever the list is about to be shown.
                    self.display_recents = self.settings.recents.clone();
                    // Show the loaded history size in the Settings control once a window
                    // handle is available for `set_value`.
                    let shown = self
                        .recent_limit_input
                        .read(cx)
                        .value()
                        .parse::<usize>()
                        .ok();
                    if shown != Some(self.settings.recent_limit) {
                        self.recent_limit_seed = Some(self.settings.recent_limit);
                    }
                    self.rebuild_bookmark_rows();
                    changed.extend(sessions.into_iter().map(Arc::new));
                }
                Event::Cached(sessions) => changed.extend(sessions.into_iter().map(Arc::new)),
                Event::CatalogStarted { run_id } => {
                    if run_id >= self.catalog_run {
                        self.catalog_run = run_id;
                        self.catalog_done = false;
                        self.progress.clear();
                        self.finished.clear();
                    }
                }
                Event::Scan {
                    run_id,
                    event: ScanEvent::Reclassified(replacement),
                } if run_id == self.catalog_run => {
                    let old = replacement.previous.storage_key();
                    let new = replacement.current.storage_key();
                    self.save_position();
                    self.reclassified.insert(old.clone());
                    self.reclassified.remove(&new);
                    self.sessions.remove(&old);
                    changed.retain(|session: &Arc<Session>| {
                        session.candidate.key.storage_key() != old
                    });
                    if let Some(position) = self.settings.positions.remove(&old) {
                        self.settings
                            .positions
                            .entry(new.clone())
                            .or_insert(position);
                    }
                    let mut migrated = false;
                    for bookmark in &mut self.settings.bookmarks {
                        if bookmark.session == old {
                            bookmark.session = new.clone();
                            migrated = true;
                        }
                    }
                    if migrated {
                        self.rebuild_bookmark_rows();
                    }
                    let mut recent_migrated = false;
                    for recent in &mut self.recents {
                        if recent.key == old {
                            recent.key = new.clone();
                            recent_migrated = true;
                        }
                    }
                    // A migrated entry can collide with one already pointing at the new key;
                    // keep the first (most recent) of each.
                    let recent_count = self.recents.len();
                    let mut seen = HashSet::new();
                    self.recents
                        .retain(|recent| seen.insert(recent.key.clone()));
                    if recent_migrated || self.recents.len() != recent_count {
                        self.recents_save_due = Some(Instant::now() + RECENT_SAVE_DEBOUNCE);
                    }
                    // Keep the display snapshot pointing at the renamed session too, so its
                    // visible row does not vanish while the list is on screen.
                    for recent in &mut self.display_recents {
                        if recent.key == old {
                            recent.key = new.clone();
                        }
                    }
                    let mut seen = HashSet::new();
                    self.display_recents
                        .retain(|recent| seen.insert(recent.key.clone()));
                    if self.tabs.active.as_deref() == Some(&old) {
                        self.doc_cancel.cancel();
                        self.generation += 1;
                        self.document = None;
                        self.restore_pending = Some(new.clone());
                    }
                    self.tabs.replace_key(&old, &new);
                    self.table.update(cx, |table, cx| {
                        SessionTable::update_rows(
                            table,
                            |data| {
                                data.rows
                                    .retain(|session| session.candidate.key.storage_key() != old);
                                if data.selected.as_deref() == Some(&old) {
                                    data.selected = Some(new);
                                }
                                data.refilter();
                            },
                            cx,
                        )
                    });
                    self.save_due = Some(Instant::now() + Duration::from_secs(1));
                }
                Event::Scan {
                    run_id,
                    event: ScanEvent::Session(session),
                } if run_id == self.catalog_run => {
                    if self
                        .reclassified
                        .contains(&session.candidate.key.storage_key())
                    {
                        continue;
                    }
                    changed.push(Arc::new(*session));
                }
                Event::Scan {
                    run_id,
                    event: ScanEvent::Diagnostic(diagnostic),
                } if run_id == self.catalog_run => self.error(format!(
                    "{}{}: {}",
                    diagnostic.path.display(),
                    diagnostic
                        .offset
                        .map(|offset| format!(" at byte {offset}"))
                        .unwrap_or_default(),
                    diagnostic.description
                )),
                Event::Scan {
                    run_id,
                    event: ScanEvent::Progress { source, progress },
                } if run_id == self.catalog_run => {
                    self.progress.insert(source, progress);
                }
                Event::Scan {
                    run_id,
                    event: ScanEvent::Finished { source, .. },
                } if run_id == self.catalog_run => {
                    self.finished.insert(source);
                }
                Event::CatalogFinished { run_id } if run_id == self.catalog_run => {
                    self.catalog_done = true;
                    // Session times were unknown when saved bookmarks were first regrouped.
                    self.rebuild_bookmark_rows();
                    self.status = if self.diagnostics.is_empty() {
                        "Ready · local main conversations · newest modified sessions scanned first"
                            .into()
                    } else {
                        format!("Scan finished with {} log entries", self.diagnostics.len())
                    };
                }
                Event::SearchFailed {
                    generation,
                    message,
                } if generation == self.query_generation => {
                    self.hits_complete = true;
                    self.search_state = format!("Search failed: {message}");
                    self.error(message);
                }
                Event::SearchHits { generation, hits } if generation == self.query_generation => {
                    let start = self.hits.len();
                    self.hits.extend(hits);
                    let (sessions, mode) = (&self.sessions, self.settings.mode);
                    self.results.add(&self.hits, start, |key| {
                        sessions.get(key).and_then(|session| session.time(mode))
                    });
                    self.update_search_rows();
                    self.search_state.clear();
                }
                Event::SearchDone { generation, capped } if generation == self.query_generation => {
                    self.hits_complete = true;
                    self.search_capped = capped;
                    self.search_state.clear();
                }
                Event::OpenHit {
                    generation,
                    hit,
                    permanent,
                } if generation == self.query_generation => {
                    self.focus_document = permanent;
                    self.open_verified_hit(hit, permanent, cx);
                }
                Event::Document {
                    generation,
                    key,
                    messages,
                    complete,
                } if generation == self.generation => {
                    let mut document = self
                        .document
                        .take()
                        .filter(|document| document.key == key && !document.loading)
                        .unwrap_or_else(|| Document::new(key.clone()));
                    let was_loading = document.loading;
                    let old_messages = document.messages.len();
                    let old_rows = document.rows.len();
                    let append_only = old_messages <= messages.len()
                        && document.messages.iter().zip(&messages).all(|(a, b)| {
                            a.info.rowid == b.info.rowid && a.native_id == b.native_id
                        });
                    document.messages = messages;
                    document.complete = complete;
                    document.loading = false;
                    if was_loading && let Some(position) = self.settings.positions.get(&key) {
                        document.collapsed = position.collapsed.iter().cloned().collect();
                    }
                    if append_only && !was_loading {
                        // New rows slot in before the trailing spacer row.
                        let mut insert_at = old_rows.saturating_sub(1);
                        for (index, message) in
                            document.messages.iter().enumerate().skip(old_messages)
                        {
                            let count = if document.collapsed.contains(&message.native_id) {
                                1
                            } else {
                                message.parts.len()
                            };
                            for part in 0..count {
                                document.rows.insert(
                                    insert_at,
                                    DocumentRow::Message {
                                        message: index,
                                        part,
                                    },
                                );
                                insert_at += 1;
                            }
                        }
                        document.list.splice(
                            old_rows.saturating_sub(1)..old_rows.saturating_sub(1),
                            document.rows.len() - old_rows,
                        );
                    } else {
                        document.rebuild();
                    }
                    if was_loading
                        && let Some(position) = self.settings.positions.get(&key)
                        && let Some(index) = document
                            .messages
                            .iter()
                            .position(|message| message.native_id == position.message_id)
                    {
                        document.jump(index);
                        if let Some(row_index) = document.rows.iter().position(|row| {
                            matches!(row, DocumentRow::Message { message, part }
                                    if *message == index && *part == position.block)
                        }) {
                            document.list.scroll_to(ListOffset {
                                item_ix: row_index,
                                offset_in_item: px(position.offset),
                            });
                        }
                    }
                    if let Some((rowid, ordinal, offset)) = self.jump_pending.take()
                        && !Self::jump_to_match(&mut document, rowid, ordinal, offset)
                    {
                        self.status = "Search result changed; run the search again".into();
                    }
                    if let Some((pending_key, message_id)) = self.bookmark_jump_pending.clone()
                        && pending_key == key
                        && !document.loading
                        && Self::jump_to_bookmark(&mut document, &message_id)
                    {
                        self.bookmark_jump_pending = None;
                    }
                    let owner = cx.weak_entity();
                    document.list.set_scroll_handler(move |_, _, cx| {
                        let _ = owner.update(cx, |this, cx| {
                            // ListState is borrowed during this callback; resolve on next render.
                            if let Some(document) = &mut this.document {
                                document.sync_current = true;
                            }
                            this.save_due = Some(Instant::now() + Duration::from_secs(1));
                            cx.notify();
                        });
                    });
                    self.document = Some(document);
                    self.save_due = Some(Instant::now() + Duration::from_secs(1));
                }
                Event::DocumentFailed {
                    generation,
                    message,
                } if generation == self.generation => {
                    if let Some(document) = &mut self.document {
                        document.loading = false;
                        document.error = Some(message.clone());
                    }
                    self.error(message);
                }
                Event::Chunk {
                    generation,
                    rowid,
                    part,
                    text,
                } if generation == self.generation => {
                    if let Some(document) = &mut self.document {
                        document.pending.remove(&(rowid, part));
                        let bytes = text.len();
                        let segmented = document
                            .messages
                            .iter()
                            .any(|message| message.info.rowid == rowid && message.parts.len() > 1);
                        let (text, source_prefix) = if segmented {
                            let fence = "`".repeat(
                                text.split(|ch| ch != '`')
                                    .map(str::len)
                                    .max()
                                    .unwrap_or(0)
                                    .max(3)
                                    + 1,
                            );
                            let prefix = format!("{fence}text\n");
                            (format!("{prefix}{text}\n{fence}"), prefix.len())
                        } else {
                            (text, 0)
                        };
                        let state = cx.new(|cx| TextViewState::markdown(&text, cx));
                        document.chunks.insert(
                            (rowid, part),
                            CachedChunk {
                                state,
                                bytes,
                                used: document.tick,
                                highlighted: String::new(),
                                snapshot: None,
                                source_prefix,
                            },
                        );
                        if let Some(index) = document.rows.iter().position(|row| match row {
                            DocumentRow::Message {
                                message,
                                part: row_part,
                            } => {
                                document.messages[*message].info.rowid == rowid && *row_part == part
                            }
                            _ => false,
                        }) {
                            document.list.splice(index..index + 1, 1);
                        }
                        document.evict();
                    }
                }
                Event::Hits {
                    generation,
                    hits,
                    complete,
                    more,
                    ..
                } if generation == self.query_generation => {
                    self.hits.extend(hits);
                    self.hits_complete = complete;
                    self.more_hits = more;
                    self.search_state.clear();
                }
                Event::Copied(text) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    self.status = "Copied to clipboard".into();
                }
                Event::Notice(message) => {
                    self.status = message;
                }
                Event::Error(message) => self.error(message),
                _ => {}
            }
            if changed.len() >= 256 || started.elapsed() >= Duration::from_millis(4) {
                break;
            }
        }
        if !changed.is_empty() {
            for session in &changed {
                let key = session.candidate.key.storage_key();
                for tab in &mut self.tabs.items {
                    if tab.key == key {
                        tab.title = session.name.clone();
                    }
                }
                self.sessions.insert(key, session.clone());
            }
            self.table.update(cx, |table, cx| {
                SessionTable::update_rows(table, |data| data.apply(changed), cx);
            });
        }
        if let Some(key) = self.restore_pending.clone() {
            if key == SETTINGS_TAB || key == LOGS_TAB {
                self.restore_pending = None;
                self.tabs.activate(&key);
            } else if let Some(session) = self.sessions.get(&key).cloned() {
                self.restore_pending = None;
                let permanent = self
                    .tabs
                    .items
                    .iter()
                    .find(|tab| tab.key == key)
                    .is_none_or(|tab| tab.permanent);
                self.start_open(session, permanent, cx);
            }
        }
        if self.query_due.is_some_and(|due| Instant::now() >= due) {
            self.query_due = None;
            self.begin_search(cx);
            notify = true;
        }
        if self.hint_due.is_some_and(|due| Instant::now() >= due) {
            self.hint_due = None;
            notify = true;
        }
        // The message at the reading line is the session's last activated message; keep the
        // history entry in step with it. Re-recording the same message while the session is
        // already newest changes nothing and arms no write.
        let activation = self.document.as_ref().and_then(|document| {
            document.messages.get(document.current).map(|message| {
                (
                    document.key.clone(),
                    message.native_id.clone(),
                    message.info.role,
                    message.info.preview.clone(),
                )
            })
        });
        if let Some((key, message_id, role, preview)) = activation
            && self.record_recent(&key, Some((&message_id, role, &preview)))
        {
            self.recents_save_due = Some(Instant::now() + RECENT_SAVE_DEBOUNCE);
        }
        if self.save_due.is_some_and(|due| Instant::now() >= due) {
            self.save_due = None;
            self.save_position();
            self.report(self.runtime.save(self.settings.clone()));
        }
        // The history write runs on its own, longer debounce; until it fires, unrelated
        // saves see the last written snapshot in `settings.recents`.
        if self.recents_save_due.is_some_and(|due| Instant::now() >= due) {
            self.recents_save_due = None;
            self.settings.recents = self.recents.clone();
            self.report(self.runtime.save(self.settings.clone()));
        }
        if notify {
            cx.notify();
        }
    }

    fn save_position(&mut self) {
        if let Some(document) = &self.document {
            let offset = document.list.logical_scroll_top();
            // The card and spacer rows are not reading positions; keep the last real one.
            if let Some(DocumentRow::Message { message, part }) =
                document.rows.get(offset.item_ix).copied()
            {
                self.settings.positions.insert(
                    document.key.clone(),
                    ReadingPosition {
                        message_id: document.messages[message].native_id.clone(),
                        block: part,
                        offset: offset.offset_in_item.into(),
                        collapsed: document.collapsed.iter().cloned().collect(),
                    },
                );
            }
        }
    }

    pub fn open_session(
        &mut self,
        session: Arc<Session>,
        permanent: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.start_open(session, permanent, cx);
        if permanent {
            self.doc_focus.focus(window, cx);
        }
    }

    fn start_open(&mut self, session: Arc<Session>, permanent: bool, cx: &mut Context<Self>) {
        let key = session.candidate.key.storage_key();
        self.tabs.open(key.clone(), session.name.clone(), permanent);
        if self.record_recent(&key, None) {
            self.recents_save_due = Some(Instant::now() + RECENT_SAVE_DEBOUNCE);
        }
        self.report(
            self.runtime.retain_documents(
                self.tabs
                    .items
                    .iter()
                    .filter(|tab| tab.key != SETTINGS_TAB && tab.key != LOGS_TAB)
                    .map(|tab| tab.key.clone())
                    .collect(),
            ),
        );
        self.save_due = Some(Instant::now() + Duration::from_secs(1));
        self.load_document(session, cx);
    }

    /// Records the session as recently viewed, promoting it to the front of the history.
    /// `message` is the last activated message when one is known. Returns whether the
    /// history actually changed, so a no-op activation arms no disk write.
    fn record_recent(&mut self, key: &str, message: Option<(&str, Role, &str)>) -> bool {
        promote_recent(
            &mut self.recents,
            key,
            message,
            self.settings.recent_limit,
            chrono::Utc::now().timestamp(),
        )
    }

    /// Applies the Settings-tab history size: clamps it to `RECENT_LIMIT_RANGE`, trims the
    /// kept history and persists through the regular settings save. Invalid or unchanged
    /// input leaves everything alone; an invalid value restores the current size.
    fn apply_recent_limit(
        &mut self,
        input: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let value = input.read(cx).value().to_string();
        let limit = value
            .trim()
            .parse::<usize>()
            .map(|parsed| parsed.clamp(*RECENT_LIMIT_RANGE.start(), *RECENT_LIMIT_RANGE.end()));
        let Ok(limit) = limit else {
            let current = self.settings.recent_limit;
            input.update(cx, |state, cx| {
                state.set_value(current.to_string(), window, cx);
            });
            return;
        };
        if limit == self.settings.recent_limit {
            return;
        }
        self.settings.recent_limit = limit;
        self.recents.truncate(limit);
        // The trim must survive even though the history write is still debounced, and the
        // visible list follows the size the user just picked.
        self.display_recents.truncate(limit);
        self.settings.recents = self.recents.clone();
        self.recents_save_due = None;
        self.save_due = Some(Instant::now());
        cx.notify();
    }

    fn load_document(&mut self, session: Arc<Session>, cx: &mut Context<Self>) {
        let key = session.candidate.key.storage_key();
        if self
            .document
            .as_ref()
            .is_some_and(|document| document.key == key)
        {
            cx.notify();
            return;
        }
        self.save_position();
        self.jump_pending = None;
        self.bookmark_jump_pending = None;
        self.doc_cancel.cancel();
        self.doc_cancel = Cancellation::default();
        self.generation += 1;
        self.document = Some(Document::new(key));
        self.report(self.runtime.open(
            self.generation,
            (*session).clone(),
            self.doc_cancel.clone(),
        ));
        self.save_due = Some(Instant::now() + Duration::from_secs(1));
        cx.notify();
    }

    fn reload_document(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self
            .tabs
            .active
            .as_ref()
            .and_then(|key| self.sessions.get(key))
            .cloned()
        else {
            return;
        };
        self.save_position();
        self.doc_cancel.cancel();
        self.doc_cancel = Cancellation::default();
        self.generation += 1;
        self.document = Some(Document::new(session.candidate.key.storage_key()));
        self.report(self.runtime.reload(
            self.generation,
            (*session).clone(),
            self.doc_cancel.clone(),
        ));
        cx.notify();
    }

    fn activate(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        if key == SETTINGS_TAB || key == LOGS_TAB {
            self.save_position();
            self.tabs.activate(key);
            self.doc_focus.focus(window, cx);
            self.save_due = Some(Instant::now() + Duration::from_secs(1));
            cx.notify();
        } else if let Some(session) = self.sessions.get(key).cloned() {
            let permanent = self
                .tabs
                .items
                .iter()
                .any(|tab| tab.key == key && tab.permanent);
            self.open_session(session, permanent, window, cx);
        } else {
            self.error("The source for this saved tab is currently unavailable".into());
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.report(self.runtime.refresh(
            self.settings.sources.clone(),
            self.settings.vscode_sources.clone(),
            self.settings.codex_sources.clone(),
            self.settings.claude_sources.clone(),
            self.settings.claude_desktop_sources.clone(),
        ));
        self.status = "Refreshing all sources, newest modified sessions first…".into();
        cx.notify();
    }

    fn clear_index(&mut self, cx: &mut Context<Self>) {
        if let Err(error) = self.runtime.clear() {
            self.error(format!("{error:#}"));
            cx.notify();
            return;
        }
        self.save_position();
        self.doc_cancel.cancel();
        self.query_cancel.cancel();
        self.generation += 1;
        self.query_generation += 1;
        self.document = None;
        self.sessions.clear();
        self.progress.clear();
        self.finished.clear();
        self.catalog_done = false;
        self.hits.clear();
        self.results.clear();
        self.reset_search_rows();
        self.restore_pending = self.tabs.active.clone();
        self.table.update(cx, |table, cx| {
            table.delegate_mut().rows.clear();
            table.delegate_mut().visible.clear();
            table.delegate_mut().selected = None;
            table.clear_selection(cx);
            table.refresh(cx);
            cx.notify();
        });
        self.status = "Rebuilding local index; original source files are unchanged".into();
        cx.notify();
    }

    fn queue_search(&mut self, cx: &mut Context<Self>) {
        self.query_cancel.cancel();
        self.query_generation += 1;
        self.query_due = Some(Instant::now() + Duration::from_millis(180));
        self.hits.clear();
        self.results.clear();
        self.hits_complete = false;
        self.search_capped = false;
        self.more_hits = None;
        self.hit_index = usize::MAX;
        self.reset_search_rows();
        self.search_state = "Starting search…".into();
        cx.notify();
    }

    fn begin_search(&mut self, cx: &mut Context<Self>) {
        self.query_cancel = Cancellation::default();
        self.query_text = if self.query_local {
            self.find_input.read(cx).value().to_string()
        } else {
            self.search_input.read(cx).value().to_string()
        };
        self.search_mode = !self.query_local && !self.query_text.is_empty();
        self.hits.clear();
        self.results.clear();
        self.search_capped = false;
        self.collapsed_groups.clear();
        self.reset_search_rows();
        self.hits_complete = self.query_text.is_empty();
        if self.query_text.is_empty() {
            // Landing on the empty-query state shows the recents list, however the box got
            // cleared: re-snapshot the history so the list reappears settled, with
            // everything viewed while the results were up.
            self.display_recents = self.recents.clone();
            self.search_state.clear();
            return;
        }
        self.send_search(SearchCursor::default());
    }

    fn send_search(&mut self, cursor: SearchCursor) {
        if cursor.offset > 0 {
            if let Some(query) = self.active_query.clone() {
                self.report(self.runtime.search(
                    self.query_generation,
                    query,
                    cursor,
                    self.query_cancel.clone(),
                ));
            }
            return;
        }
        let workspace = if self.workspace_scope && !self.query_local {
            self.tabs
                .active
                .as_ref()
                .and_then(|key| self.sessions.get(key))
                .and_then(|session| session.workspace.clone())
        } else {
            None
        };
        let since = if self.query_local {
            None
        } else {
            self.date_filter
                .map(|days| chrono::Utc::now() - chrono::Duration::days(days))
        };
        let query = SearchQuery {
            text: self.query_text.clone(),
            mode: self.settings.mode,
            workspace,
            since,
            role: if self.query_local {
                None
            } else {
                self.role_filter
            },
            session: if self.query_local {
                self.tabs.active.clone()
            } else {
                None
            },
            members: None,
        };
        self.active_query = Some(query.clone());
        self.report(self.runtime.search(
            self.query_generation,
            query,
            cursor,
            self.query_cancel.clone(),
        ));
    }

    fn input_focused(&self, window: &Window, cx: &App) -> bool {
        [&self.search_input, &self.filter_input, &self.find_input]
            .into_iter()
            .any(|input| Focusable::focus_handle(input.read(cx), cx).contains_focused(window, cx))
    }

    fn show_region(&mut self, region: SidebarRegion, window: &mut Window, cx: &mut Context<Self>) {
        // Using the region controls (tabs or hotkeys) retires the launch reminders at once.
        self.hint_due = None;
        self.sidebar_region = region;
        if region == SidebarRegion::Search {
            // The recents list is about to be shown: snapshot the history now so the list
            // stays put while it is visible, yet reflects the latest browsing each time it
            // reappears.
            self.display_recents = self.recents.clone();
        }
        // Focus after the destination has been mounted, including on its first appearance.
        cx.on_next_frame(window, move |this, window, cx| match region {
            SidebarRegion::Sessions => {
                this.table.read(cx).focus_handle(cx).focus(window, cx);
            }
            SidebarRegion::Search => {
                this.search_input
                    .update(cx, |input, cx| input.focus(window, cx));
            }
            SidebarRegion::Bookmarks => {
                // The bookmarks list has no focusable root of its own. Without a
                // target the previously focused table or search input dangles
                // once it unmounts, and every key binding loses its key context.
                this.doc_focus.focus(window, cx);
            }
        });
        cx.notify();
    }

    /// Hotkey tooltips for the region tabs, each hanging directly below its
    /// own tab. A tab shows its tooltip while hovered; Bookmarks and Search
    /// also show theirs briefly after launch.
    fn render_region_hints(&self, cx: &Context<Self>) -> Vec<AnyElement> {
        let launch = self.hint_due.is_some();
        let row = self.tab_bar_row_bounds.borrow().as_ref().copied();
        let Some(row) = row else {
            return Vec::new();
        };
        let tabs = *self.region_tab_bounds.borrow();
        SidebarRegion::ALL
            .into_iter()
            .filter(|region| {
                self.hovered_region == Some(*region)
                    || (launch
                        && matches!(*region, SidebarRegion::Bookmarks | SidebarRegion::Search))
            })
            .filter_map(|region| {
                let tab = tabs[region.tab_index()]?;
                // An invisible container over the tab centers the tooltip under it.
                Some(
                    div()
                        .absolute()
                        .top(TAB_HEIGHT + px(4.))
                        .left(tab.origin.x - row.origin.x)
                        .w(tab.size.width)
                        .flex()
                        .justify_center()
                        .child(hotkey_hint(region.hotkey(), cx))
                        .into_any_element(),
                )
            })
            .collect()
    }

    /// One segmented region tab, mirroring the library's segmented `TabBar`
    /// look, with its bounds recorded on prepaint to anchor the hotkey tooltip.
    fn render_region_tab(
        &self,
        region: SidebarRegion,
        view: EntityId,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let index = region.tab_index();
        let selected = self.sidebar_region == region;
        let tab_bounds = self.region_tab_bounds.clone();
        let inner_radius = (cx.theme().radius_lg - px(2.)).max(px(0.));
        div()
            .id(("region-tab", index))
            .h_full()
            .relative()
            .flex()
            .items_center()
            .text_color(if selected {
                cx.theme().tab_active_foreground
            } else {
                cx.theme().tab_foreground
            })
            .when(!selected, |this| {
                this.hover(|this| this.text_color(cx.theme().tab_active_foreground))
            })
            .on_prepaint(move |bounds, window, _| {
                let changed = {
                    let mut slots = tab_bounds.borrow_mut();
                    let changed = slots[index].is_none_or(|previous| previous != bounds);
                    slots[index] = Some(bounds);
                    changed
                };
                if changed {
                    // The hotkey tooltip places itself from these bounds; lay
                    // out again once they are known or change.
                    window.on_next_frame(move |_, cx| cx.notify(view));
                }
            })
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                let next = if *hovered {
                    Some(region)
                } else if this.hovered_region == Some(region) {
                    None
                } else {
                    this.hovered_region
                };
                if next != this.hovered_region {
                    this.hovered_region = next;
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.show_region(region, window, cx);
            }))
            .child(
                div()
                    .h(px(24.))
                    .px(px(12.))
                    .flex()
                    .items_center()
                    .whitespace_nowrap()
                    .rounded(inner_radius)
                    .when(selected, |this| {
                        this.bg(cx.theme().tokens.background).shadow_xs()
                    })
                    .child(region.label()),
            )
    }

    fn change_font(&mut self, delta: f32, cx: &mut Context<Self>) {
        self.settings.font_size =
            Some((self.settings.font_size.unwrap_or(15.) + delta).clamp(11., 26.));
        if let Some(document) = &mut self.document {
            let anchor = document.list.logical_scroll_top();
            document.list.reset(document.rows.len());
            document.list.scroll_to(anchor);
        }
        self.save_due = Some(Instant::now());
        cx.notify();
    }

    fn close_find(&mut self) {
        self.find_visible = false;
        if let Some((key, collapsed)) = self.find_collapsed.take()
            && let Some(document) = &mut self.document
            && document.key == key
        {
            let anchor = document.list.logical_scroll_top();
            document.collapsed = collapsed;
            document.rebuild();
            document.list.scroll_to(anchor);
        }
    }

    fn next_search_page(&mut self, cx: &mut Context<Self>) {
        if let Some(cursor) = self.more_hits.take() {
            self.hits.clear();
            self.hit_index = usize::MAX;
            self.send_search(cursor);
            cx.notify();
        }
    }

    fn step_hit(&mut self, backwards: bool, window: &mut Window, cx: &mut Context<Self>) {
        // Global results are stepped in display order; a local find is already in order.
        let order: Vec<usize> = if self.search_mode {
            self.results.order()
        } else {
            (0..self.hits.len()).collect()
        };
        if order.is_empty() {
            return;
        }
        let position = order.iter().position(|&index| index == self.hit_index);
        let next = match position {
            None if backwards => order.len() - 1,
            None => 0,
            Some(position) if backwards => (position + order.len() - 1) % order.len(),
            Some(position) => (position + 1) % order.len(),
        };
        self.hit_index = order[next];
        if self.search_mode {
            self.reveal_search_hit(self.hit_index);
        }
        let hit = self.hits[self.hit_index].clone();
        self.open_hit(hit, false, window, cx);
    }

    fn jump_to_match(document: &mut Document, rowid: i64, ordinal: usize, offset: usize) -> bool {
        if let Some(message) = document.messages.get(ordinal) {
            if message.info.rowid != rowid {
                return false;
            }
            document.collapsed.remove(&message.native_id);
            let part = message
                .parts
                .iter()
                .position(|range| range.contains(&offset) || range.start == offset)
                .unwrap_or_default();
            document.rebuild();
            if let Some(index) = document.rows.iter().position(|row| {
                matches!(row, DocumentRow::Message { message, part: row_part }
                    if *message == ordinal && *row_part == part)
            }) {
                document.current = ordinal;
                document.align_row(index);
                document.follow_current();
                document.reveal = Some((
                    document.messages[ordinal].info.rowid,
                    part,
                    offset.saturating_sub(document.messages[ordinal].parts[part].start),
                ));
                return true;
            }
        }
        false
    }

    fn open_hit(
        &mut self,
        hit: SearchHit,
        permanent: bool,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.report(
            self.runtime
                .validate_hit(self.query_generation, hit, permanent),
        );
        cx.notify();
    }

    fn open_verified_hit(&mut self, hit: SearchHit, permanent: bool, cx: &mut Context<Self>) {
        if let Some(session) = self.sessions.get(&hit.session).cloned() {
            self.start_open(session, permanent, cx);
            if hit.kind == HitKind::Title {
                return;
            }
            if let Some(document) = &mut self.document {
                if !document.loading {
                    if !Self::jump_to_match(document, hit.message_id, hit.ordinal, hit.offset) {
                        self.status = "This match is from a different version of the conversation; reload it or search again.".into();
                    }
                } else {
                    self.jump_pending = Some((hit.message_id, hit.ordinal, hit.offset));
                }
            }
        }
    }

    fn close(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.save_position();
        self.tabs.close(key);
        self.report(
            self.runtime.retain_documents(
                self.tabs
                    .items
                    .iter()
                    .filter(|tab| tab.key != SETTINGS_TAB && tab.key != LOGS_TAB)
                    .map(|tab| tab.key.clone())
                    .collect(),
            ),
        );
        if let Some(key) = self.tabs.active.clone() {
            self.activate(&key, window, cx);
        } else {
            self.doc_cancel.cancel();
            self.document = None;
        }
        self.save_due = Some(Instant::now() + Duration::from_millis(200));
        cx.notify();
    }

    pub(crate) fn set_time_sort(
        &mut self,
        mode: TimeMode,
        descending: bool,
        cx: &mut Context<Self>,
    ) {
        let mode_changed = self.settings.mode != mode;
        self.settings.mode = mode;
        self.table.update(cx, |table, cx| {
            SessionTable::update_rows(
                table,
                |data| {
                    data.mode = mode;
                    data.sort_column = DATE_COLUMN;
                    data.descending = descending;
                    data.sort();
                },
                cx,
            );
        });
        self.save_due = Some(Instant::now() + Duration::from_secs(1));
        if mode_changed && self.search_mode {
            self.queue_search(cx);
        }
        cx.notify();
    }

    fn render_time_sort_selector(&self, cx: &mut Context<Self>) -> AnyElement {
        let (label, selected) = {
            let table = self.table.read(cx);
            (
                table.delegate().sort_label(),
                (table.delegate().mode, table.delegate().descending),
            )
        };
        let owner = cx.weak_entity();
        Button::new("date-sort-mode")
            .ghost()
            .xsmall()
            .label(label)
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, _| {
                menu = menu
                    .item(PopupMenuItem::label("Sort by"))
                    .item(PopupMenuItem::separator());
                for (mode, descending, option) in [
                    (TimeMode::Latest, true, "Last modified time ↓"),
                    (TimeMode::Latest, false, "Last modified time ↑"),
                    (TimeMode::FirstAssistant, true, "Created time ↓"),
                    (TimeMode::FirstAssistant, false, "Created time ↑"),
                ] {
                    let owner = owner.clone();
                    menu = menu.item(
                        PopupMenuItem::new(option)
                            .checked(selected == (mode, descending))
                            .on_click(move |_, _, cx| {
                                let _ = owner.update(cx, |this, cx| {
                                    this.set_time_sort(mode, descending, cx)
                                });
                            }),
                    );
                }
                menu
            })
            .into_any_element()
    }

    fn pick_source(&mut self, kind: SourceKind, cx: &mut Context<Self>) {
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(
                match kind {
                    SourceKind::VsCode => "Select VS Code User directory",
                    SourceKind::Codex => "Select Codex home directory",
                    SourceKind::Claude => "Select Claude home directory",
                    SourceKind::ClaudeDesktop => "Select Claude Desktop local-agent data directory",
                    SourceKind::Copilot => "Select Copilot home directory (CLI / App)",
                }
                .into(),
            ),
        });
        cx.spawn(async move |this, cx| match prompt.await {
            Ok(Ok(Some(paths))) => {
                let _ = this.update(cx, |this, cx| {
                    for path in paths {
                        let sources = match kind {
                            SourceKind::VsCode => {
                                this.settings.vscode_sources.get_or_insert_with(Vec::new)
                            }
                            SourceKind::Codex => {
                                this.settings.codex_sources.get_or_insert_with(Vec::new)
                            }
                            SourceKind::Claude => {
                                this.settings.claude_sources.get_or_insert_with(Vec::new)
                            }
                            SourceKind::ClaudeDesktop => this
                                .settings
                                .claude_desktop_sources
                                .get_or_insert_with(Vec::new),
                            SourceKind::Copilot => &mut this.settings.sources,
                        };
                        if !sources.contains(&path) {
                            sources.push(path);
                        }
                    }
                    this.save_due = Some(Instant::now());
                    this.refresh(cx);
                });
            }
            Ok(Ok(None)) => {}
            result => {
                let _ = this.update(cx, |this, cx| {
                    this.error(format!("Cannot select data source: {result:?}"));
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn export(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.tabs.active.clone() else {
            return;
        };
        let directory = std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let prompt = cx.prompt_for_new_path(&directory, Some("conversation.md"));
        cx.spawn(async move |this, cx| match prompt.await {
            Ok(Ok(Some(path))) => {
                let _ = this.update(cx, |this, _| this.report(this.runtime.export(key, path)));
            }
            Ok(Ok(None)) => {}
            result => {
                let _ = this.update(cx, |this, _| {
                    this.error(format!("Cannot choose export path: {result:?}"))
                });
            }
        })
        .detach();
    }

    fn render_row(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(row) = self
            .document
            .as_ref()
            .and_then(|document| document.rows.get(index))
            .copied()
        else {
            return div().into_any_element();
        };
        match row {
            DocumentRow::Card => self.render_session_card(cx),
            DocumentRow::Spacer => div().h(px(TRAILING_SPACER_HEIGHT)).into_any_element(),
            DocumentRow::Message { .. } => self.render_message(index, window, cx),
        }
    }

    /// Cover card shown as the first row of the message list. It scrolls away with the
    /// content and gathers everything known about the session in one place.
    fn render_session_card(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(key) = self.tabs.active.clone() else {
            return div().into_any_element();
        };
        let Some(session) = self.sessions.get(&key).cloned() else {
            return div().into_any_element();
        };
        let (message_count, user_count, assistant_count, total_bytes) =
            self.document.as_ref().map_or((0, 0, 0, 0), |document| {
                (
                    document.messages.len(),
                    document.user_count,
                    document.assistant_count,
                    document.total_bytes,
                )
            });
        let bookmark_count = self
            .settings
            .bookmarks
            .iter()
            .filter(|bookmark| bookmark.session == key)
            .count();

        let agent = session.candidate.key.agent.clone();
        let agent_name = lexmechanic_core::agents::agent_name(&agent).to_owned();
        let agent_icon = crate::assets::agent_icon(&agent, cx.theme().is_dark());
        let native_id = session.candidate.key.native.clone();
        let title = session.name.clone();
        let workspace = session
            .workspace
            .clone()
            .unwrap_or_else(|| "Unknown workspace".into());
        let workspace = if session.available {
            workspace
        } else {
            format!("{workspace} · source unavailable (cached)")
        };
        let content_error = session.content_error.clone();
        let excluded_note = session.excluded_by_default().then(|| {
            format!(
                "Session excluded by default due to {}",
                session.exclusion_reason()
            )
        });
        let events_path = session.candidate.events_path.display().to_string();
        let events_path = events_path
            .strip_prefix(r"\\?\")
            .unwrap_or(&events_path)
            .to_owned();
        let created = session.created.value().map(|time| {
            time.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        });
        let latest = session.latest.value().map(|time| {
            time.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        });
        let duration = session
            .created
            .value()
            .zip(session.latest.value())
            .map(|(start, end)| {
                let minutes = (end - start).num_minutes().max(0);
                let days = minutes / (24 * 60);
                let hours = (minutes / 60) % 24;
                let minutes = minutes % 60;
                match (days, hours, minutes) {
                    (0, 0, m) => format!("{m} min"),
                    (0, h, m) => format!("{h} h {m} min"),
                    (d, h, m) => format!("{d} d {h} h {m} min"),
                }
            });
        let total_size = {
            let bytes = total_bytes as f64;
            if bytes >= 1024. * 1024. {
                format!("{:.1} MB", bytes / (1024. * 1024.))
            } else if bytes >= 1024. {
                format!("{:.1} KB", bytes / 1024.)
            } else {
                format!("{bytes} B")
            }
        };

        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let warning = cx.theme().warning;
        let stat_chip = |label: &'static str, value: String| {
            h_flex()
                .flex_shrink_0()
                .items_baseline()
                .gap_1()
                .child(div().text_xs().text_color(muted).child(SelectableText::new(
                    format!("session-card-{label}-label"),
                    label,
                )))
                .child(div().text_sm().child(SelectableText::new(
                    format!("session-card-{label}-value"),
                    value,
                )))
        };

        v_flex()
            .w_full()
            .h(px(SESSION_CARD_HEIGHT))
            .p_5()
            .gap_2()
            .overflow_hidden()
            .border_b_1()
            .border_color(border)
            // The body fills the card and clips its own overflow, so the transcript
            // path below stays pinned and visible at the foot of the card region.
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .gap_2()
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .justify_between()
                            .gap_2()
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .children(agent_icon.map(|path| {
                                        img(crate::assets::icon_source(path, 18.))
                                            .size(px(18.))
                                            .object_fit(ObjectFit::Contain)
                                    }))
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(SelectableText::new(
                                                "session-card-agent",
                                                agent_name,
                                            )),
                                    )
                                    .child(
                                        div().text_xs().text_color(muted).child(
                                            SelectableText::new(
                                                "session-card-native-id",
                                                native_id,
                                            ),
                                        ),
                                    ),
                            )
                            .child(
                                h_flex().gap_2().child(
                                    Button::new("export")
                                        .ghost()
                                        .small()
                                        .label("Export Markdown")
                                        .on_click(cx.listener(|this, _, _, cx| this.export(cx))),
                                ),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xl()
                            .font_weight(FontWeight::SEMIBOLD)
                            .line_clamp(2)
                            .child(SelectableText::new("session-card-title", title)),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .w_full()
                            .overflow_hidden()
                            .text_ellipsis()
                            .text_sm()
                            .text_color(muted)
                            .child(SelectableText::new("session-card-workspace", workspace)),
                    )
                    .when_some(content_error, |body, error| {
                        body.child(
                            div().flex_shrink_0().text_sm().text_color(warning).child(
                                SelectableText::new(
                                    "session-card-content-error",
                                    format!("Content error · {error}"),
                                ),
                            ),
                        )
                    })
                    .when_some(excluded_note, |body, note| {
                        body.child(
                            div()
                                .flex_shrink_0()
                                .text_sm()
                                .text_color(warning)
                                .child(SelectableText::new("session-card-excluded", note)),
                        )
                    })
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap_x_6()
                            .gap_y_2()
                            .content_start()
                            .child(stat_chip(
                                "Messages",
                                format!(
                                    "{message_count} · {user_count} user / {assistant_count} assistant"
                                ),
                            ))
                            .child(stat_chip(
                                "Duration",
                                duration.unwrap_or_else(|| "Unknown".into()),
                            ))
                            .child(stat_chip("Bookmarks", bookmark_count.to_string())),
                    )
                    // Session consumption, from the driver's own totals or the indexed spans.
                    // Chips only appear for figures the driver records, so other agents add none.
                    .when_some(session.usage.as_ref(), |body, usage| {
                        let mut row =
                            h_flex().flex_wrap().gap_x_6().gap_y_2().content_start();
                        if let Some(input) = usage.tokens.input {
                            row = row.child(stat_chip("Input", compact_tokens(input)));
                        }
                        if let Some(cached) = usage.tokens.input_cached {
                            row = row.child(stat_chip("Cached", compact_tokens(cached)));
                        }
                        if let Some(output) = usage.tokens.output {
                            row = row.child(stat_chip("Output", compact_tokens(output)));
                        }
                        if let Some(reasoning) = usage.tokens.output_reasoning {
                            row = row.child(stat_chip("Reasoning", compact_tokens(reasoning)));
                        }
                        if let Some(aiu) = usage.aiu {
                            row = row.child(stat_chip("nAIU", compact_tokens(aiu)));
                        }
                        if let Some(premium) = usage.premium_requests {
                            row = row.child(stat_chip("Premium requests", premium.to_string()));
                        }
                        body.child(row)
                    })
                    // Created / last-activity timestamps and the on-disk size close the
                    // body, just above the transcript path pinned to the foot of the card.
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap_x_6()
                            .gap_y_2()
                            .content_start()
                            .child(stat_chip(
                                "Created",
                                created.unwrap_or_else(|| "Unknown".into()),
                            ))
                            .child(stat_chip(
                                "Last activity",
                                latest.unwrap_or_else(|| "Unknown".into()),
                            ))
                            .child(stat_chip("Conversation size", total_size)),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .w_full()
                    .line_clamp(2)
                    .text_xs()
                    .text_color(muted)
                    .child(SelectableText::new(
                        "session-card-transcript",
                        format!("Transcript · {events_path}"),
                    )),
            )
            .into_any_element()
    }

    fn render_message(
        &mut self,
        index: usize,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(document) = &mut self.document else {
            return div().into_any_element();
        };
        let Some(DocumentRow::Message {
            message: message_index,
            part,
        }) = document.rows.get(index).copied()
        else {
            return div().into_any_element();
        };
        let message = &document.messages[message_index];
        let rowid = message.info.rowid;
        let native_id = message.native_id.clone();
        let session_key = document.key.clone();
        let bookmarked =
            self.settings.bookmarks.iter().any(|bookmark| {
                bookmark.session == session_key && bookmark.message_id == native_id
            });
        let bookmark_native_id = native_id.clone();
        let bookmark_preview = message.info.preview.clone();
        let bookmark_label = if bookmarked {
            "Remove bookmark"
        } else {
            "Bookmark message"
        };
        let collapsed = document.collapsed.contains(&native_id);
        let role = message.info.role;
        // Assistant headers carry the model that produced the message; prompts stay prompts.
        let speaker = match &message.info.model {
            Some(model) if role == Role::Assistant => model.label(),
            _ if role == Role::Assistant => "Unknown Model".to_owned(),
            _ => role.label().to_owned(),
        };
        let label = format!(
            "#{}  {}     {}",
            message_index + 1,
            speaker,
            message
                .info
                .time
                .value()
                .map(|time| time
                    .with_timezone(&chrono::Local)
                    .format("%m-%d %H:%M:%S")
                    .to_string())
                .unwrap_or_else(|| "Unknown time".into())
        );
        let range = message.parts[part].clone();
        let segmented = message.parts.len() > 1;
        let last_part = collapsed || part + 1 == message.parts.len();
        let reading = message_index == document.current;
        let attachments = message.attachment_names.clone();
        let preview = message.info.preview.clone();
        document.tick += 1;
        let content = if collapsed {
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(preview)
                .into_any_element()
        } else if let Some(chunk) = document.chunks.get_mut(&(rowid, part)) {
            chunk.used = document.tick;
            let snapshot = chunk.state.read(cx).rendered_text();
            let query = if self.search_mode || self.find_visible {
                self.query_text.as_str()
            } else {
                ""
            };
            if chunk.highlighted != query || chunk.snapshot.as_ref() != Some(&snapshot) {
                let ranges = lexmechanic_core::search::find_ranges(snapshot.source(), query);
                let highlights = ranges
                    .into_iter()
                    .filter_map(|range| snapshot.range_for_source(range))
                    .map(|range| RangeHighlight::new(range, cx.theme().warning.opacity(0.35)))
                    .collect::<Vec<_>>();
                chunk.state.update(cx, |state, cx| {
                    if let Err(error) = state.set_range_highlights(highlights, cx) {
                        tracing::warn!(?error, "Cannot highlight the current text revision");
                    }
                });
                chunk.highlighted = query.to_owned();
                chunk.snapshot = Some(snapshot.clone());
            }
            if let Some((target, target_part, offset)) = document.reveal
                && target == rowid
                && target_part == part
                && !snapshot.is_empty()
            {
                let offset = offset + chunk.source_prefix;
                let end = snapshot
                    .source()
                    .get(offset..)
                    .and_then(|text| text.chars().next())
                    .map_or(offset, |character| offset + character.len_utf8());
                if let Some(range) = snapshot.range_for_source(offset..end) {
                    chunk.state.update(cx, |state, cx| {
                        if let Err(error) = state.reveal_range(range, cx) {
                            tracing::warn!(?error, "Cannot reveal the current text revision");
                        }
                    });
                    document.reveal = None;
                }
            }
            TextView::new(&chunk.state)
                .selectable(true)
                .scrollable(false)
                .image_source(|_| ImageSource::Custom(Arc::new(|_, _| None)))
                .on_link_click(|url, _, _, cx| {
                    if url.starts_with("https://") || url.starts_with("http://") {
                        cx.open_url(url);
                    }
                })
                .code_block_actions(|block, _, _| {
                    let text = block.code().to_string();
                    Button::new("copy-code")
                        .ghost()
                        .small()
                        .label("Copy")
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))
                        })
                })
                .into_any_element()
        } else {
            if !document.pending.contains(&(rowid, part)) {
                match self.runtime.chunk(self.generation, rowid, part, range) {
                    Ok(()) => {
                        document.pending.insert((rowid, part));
                    }
                    Err(error) => {
                        tracing::warn!(%error, "Chunk request delayed");
                    }
                }
            }
            div()
                .h(px(64.))
                .text_color(cx.theme().muted_foreground)
                .child("Loading message…")
                .into_any_element()
        };
        let mut card = v_flex()
            .id(("message-part", index))
            .relative()
            .w_full()
            .p_5()
            .gap_3()
            .text_size(px(self.settings.font_size.unwrap_or(15.)))
            .border_b_1()
            .border_color(cx.theme().border)
            .when(role == Role::User, |card| {
                card.bg(cx.theme().muted.opacity(0.35))
            })
            .child(
                div()
                    .absolute()
                    // Clear the panel divider hairline, which paints over the panel's first pixel.
                    .left_1()
                    // Segments of one message keep a continuous bar; 3px + 3px gap between messages.
                    .top(px(if part == 0 { 3. } else { 0. }))
                    .bottom(px(if last_part { 3. } else { 0. }))
                    .w(px(if reading { 2. } else { 1. }))
                    .bg(message_rail::role_accent(role)),
            );
        if part == 0 {
            card = card.child(
                h_flex()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(label),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new(("bookmark-message", index))
                                    .ghost()
                                    .xsmall()
                                    .icon(AssetIconName::Bookmark)
                                    .tooltip(bookmark_label)
                                    .accessibility_label(bookmark_label)
                                    .when(bookmarked, |button| {
                                        button
                                            .icon(Icon::default().path("app/bookmark-filled.svg"))
                                            .text_color(cx.theme().warning)
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.toggle_bookmark(
                                            Bookmark {
                                                session: session_key.clone(),
                                                message_id: bookmark_native_id.clone(),
                                                ordinal: message_index,
                                                role,
                                                preview: bookmark_preview.clone(),
                                            },
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new(("copy-message", index))
                                    .ghost()
                                    .xsmall()
                                    .icon(AssetIconName::Copy)
                                    .tooltip("Copy message")
                                    .accessibility_label("Copy message")
                                    .on_click(cx.listener(move |this, _, _, _| {
                                        this.report(this.runtime.copy(rowid));
                                    })),
                            ),
                    ),
            );
        }
        if segmented {
            card = card.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!(
                        "Long message · segment {} · complete text available via Copy / Export",
                        part + 1
                    )),
            );
        }
        card = card.child(content);
        if part == 0 {
            for name in attachments {
                card = card.child(
                    div()
                        .rounded_md()
                        .border_1()
                        .border_color(cx.theme().border)
                        .p_2()
                        .text_sm()
                        .child(format!("Attachment · {name} (not loaded)")),
                );
            }
        }
        // The consumption line ends the card: the span's usage sits bottom-right in gray.
        if last_part
            && role == Role::Assistant
            && let Some(usage) = message.info.usage.as_ref()
            && !usage_line(usage).is_empty()
        {
            card = card.child(
                div()
                    .w_full()
                    .flex()
                    .justify_end()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(usage_line(usage)),
            );
        }
        card.into_any_element()
    }

    fn render_document(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if self.tabs.active.as_deref() == Some(SETTINGS_TAB) {
            return self.render_settings(cx);
        }
        if self.tabs.active.as_deref() == Some(LOGS_TAB) {
            return self.render_logs(cx);
        }
        if let Some(document) = &mut self.document {
            document.apply_pending_align();
            document.sync_current_from_scroll();
        }
        let Some(document) = &self.document else {
            return v_flex()
                .size_full()
                .font_family("Segoe UI")
                .justify_center()
                .items_center()
                .text_center()
                .gap_8()
                .child(
                    img(crate::assets::icon_source("app/mech-copilot-icon.svg", 160.))
                        .size(px(160.)),
                )
                .child(
                    div()
                        .w_full()
                        .max_w(px(620.))
                        .px_4()
                        .italic()
                        .text_xl()
                        .child(
                            "\"Let nothing dissuade your Quest for Knowledge. Let none slow your pursuit and acquisition of holy technology. Let no one stand between you and the procurement of that which is rightfully the Machine God's due.\"",
                        ),
                )
                .child(
                    div()
                        .text_base()
                        .child("–Thusdorius Knoch, Invictus Acquisitor"),
                )
                .into_any_element();
        };
        if document.loading {
            return div()
                .p_8()
                .child("Opening conversation…")
                .into_any_element();
        }
        if let Some(reason) = &document.error {
            return v_flex()
                .id("unreadable-session")
                .role(gpui_kit::Role::Group)
                .aria_label("Unable to read session content")
                .aria_description(reason.clone())
                .size_full()
                .p_8()
                .gap_4()
                .child(div().text_xl().child("Unable to read session content"))
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(reason.clone()),
                )
                .child(div().text_sm().child(
                    "Session metadata is still available in the list. Select Reload to retry, or Refresh to update the session list.",
                ))
                .child(
                    Button::new("retry-unreadable")
                        .ghost()
                        .small()
                        .label("Reload")
                        .on_click(cx.listener(|this, _, _, cx| this.reload_document(cx))),
                )
                .into_any_element();
        }
        let list_state = document.list.clone();
        let message_count = document.messages.len();
        let owner = cx.entity();
        let body = list(list_state, move |index, window, cx| {
            owner.update(cx, |this, cx| this.render_row(index, window, cx))
        })
        .size_full();
        let nav = (message_count > 0).then(|| self.render_message_rail(cx));
        v_flex()
            .size_full()
            .min_h_0()
            .key_context("ReaderDocument")
            .track_focus(&self.doc_focus)
            .when(self.find_visible, |view| {
                view.child(
                    h_flex()
                        .p_2()
                        .gap_2()
                        .child(div().flex_1().child(Input::new(&self.find_input)))
                        .child(
                            Button::new("find-prev")
                                .ghost()
                                .small()
                                .label("Previous")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.step_hit(true, window, cx)
                                })),
                        )
                        .child(
                            Button::new("find-next")
                                .ghost()
                                .small()
                                .label("Next")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.step_hit(false, window, cx)
                                })),
                        )
                        .when(self.more_hits.is_some(), |row| {
                            row.child(
                                Button::new("find-more")
                                    .ghost()
                                    .small()
                                    .label("More matches")
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.next_search_page(cx)),
                                    ),
                            )
                        })
                        .child(format!(
                            "{}{}",
                            self.hits.len(),
                            if self.hits_complete { "" } else { "+" }
                        )),
                )
            })
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .child(div().flex_1().min_w_0().h_full().child(body))
                    .children(nav),
            )
            .into_any_element()
    }

    fn render_search(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let owner = cx.entity();
        v_flex()
            .size_full()
            .min_h_0()
            .gap_2()
            .pt_2()
            .child(
                div()
                    .w_full()
                    .px_2()
                    .child(Input::new(&self.search_input).cleanable(true)),
            )
            .child(
                h_flex()
                    .px_2()
                    .gap_1()
                    .child(
                        Button::new("search-role")
                            .ghost()
                            .small()
                            .label(match self.role_filter {
                                None => "All roles",
                                Some(Role::User) => "User",
                                Some(Role::Assistant) => "Assistant",
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.role_filter = match this.role_filter {
                                    None => Some(Role::User),
                                    Some(Role::User) => Some(Role::Assistant),
                                    _ => None,
                                };
                                this.query_local = false;
                                this.queue_search(cx);
                            })),
                    )
                    .child(
                        Button::new("search-workspace")
                            .ghost()
                            .small()
                            .label(if self.workspace_scope {
                                "Active workspace"
                            } else {
                                "All workspaces"
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this
                                    .tabs
                                    .active
                                    .as_ref()
                                    .and_then(|key| this.sessions.get(key))
                                    .and_then(|session| session.workspace.as_ref())
                                    .is_some()
                                {
                                    this.workspace_scope = !this.workspace_scope;
                                    this.query_local = false;
                                    this.queue_search(cx);
                                } else {
                                    this.status =
                                        "Open a conversation with a known workspace first".into();
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        Button::new("search-dates")
                            .ghost()
                            .small()
                            .label(match self.date_filter {
                                None => "All dates",
                                Some(7) => "7 days",
                                _ => "30 days",
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.date_filter = match this.date_filter {
                                    None => Some(7),
                                    Some(7) => Some(30),
                                    _ => None,
                                };
                                this.query_local = false;
                                this.queue_search(cx);
                            })),
                    ),
            )
            .child(
                div()
                    .id("search-results")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .when(self.search_mode, |results| {
                        results
                            .child(
                                list(self.search_scroll.list.clone(), move |index, _, cx| {
                                    owner.update(cx, |this, cx| this.render_search_row(index, cx))
                                })
                                .size_full(),
                            )
                            .vertical_scrollbar(&self.search_scroll)
                    })
                    .when(!self.search_mode, |results| {
                        results.child(self.render_recents(cx))
                    }),
            )
            .into_any_element()
    }

    /// The empty-query view of the search region: the most recently viewed sessions as of
    /// when the list was last shown, newest first, each shaped like a search result — a
    /// session-title row over the last message the reading stopped at. One entry per
    /// session, never more; the list stays put while visible and is re-snapshotted from the
    /// history whenever it is about to be displayed again. Falls back to the plain hint
    /// when nothing has been viewed yet.
    fn render_recents(&mut self, cx: &mut Context<Self>) -> AnyElement {
        // Entries whose session no longer exists are skipped rather than removed, so a slow
        // scan cannot silently shrink the stored history.
        let recents: Vec<(Arc<Session>, RecentSession)> = self
            .display_recents
            .iter()
            .filter_map(|recent| {
                self.sessions
                    .get(&recent.key)
                    .cloned()
                    .map(|session| (session, recent.clone()))
            })
            .collect();
        if recents.is_empty() {
            return div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child("Search titles and messages")
                .into_any_element();
        }
        let mut column = v_flex().w_full().child(
            div()
                .px_2()
                .pt_1()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child("Recently viewed"),
        );
        for (index, (session, recent)) in recents.into_iter().enumerate() {
            column = column.child(self.render_recent_header(index, &session, &recent, cx));
            if !recent.preview.is_empty() {
                column = column.child(self.render_recent_message(index, &recent, cx));
            }
        }
        v_flex()
            .size_full()
            .min_h_0()
            .child(
                div()
                    .id("recent-results")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .track_scroll(&self.recents_scroll)
                    .overflow_y_scroll()
                    .child(column)
                    .vertical_scrollbar(&self.recents_scroll),
            )
            .into_any_element()
    }

    /// The session-title row of a recent entry: the agent's icon, the title and when the
    /// session was last activated. A single click previews the session, a double click
    /// keeps it open, like search session headers.
    fn render_recent_header(
        &self,
        row: usize,
        session: &Arc<Session>,
        recent: &RecentSession,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let name = if session.name.is_empty() {
            "Session".to_owned()
        } else {
            session.name.clone()
        };
        let agent = session.candidate.key.agent.clone();
        let session = Arc::clone(session);
        h_flex()
            .id(("recent-session", row))
            .w_full()
            .h(RECENT_ROW_HEIGHT)
            .flex_shrink_0()
            .overflow_hidden()
            .pl_1()
            .pr_3()
            .py_1()
            .gap_1()
            .when(row > 0, |header| {
                header.border_t_1().border_color(cx.theme().border)
            })
            .cursor_pointer()
            .hover(|style| style.bg(cx.theme().list_hover))
            .child(
                // The agent icon leads the row; an empty slot keeps the titles aligned when
                // the agent has no bundled icon.
                div().w(px(22.)).flex_shrink_0().when_some(
                    crate::assets::agent_icon(&agent, cx.theme().is_dark()),
                    |slot, path| {
                        slot.child(
                            img(crate::assets::icon_source(path, 16.))
                                .size(px(16.))
                                .object_fit(ObjectFit::Contain),
                        )
                    },
                ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(name),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(viewed_label(recent.viewed_at)),
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                let permanent = event.click_count() >= 2;
                this.focus_document = permanent;
                this.open_session(session.clone(), permanent, window, cx);
            }))
            .into_any_element()
    }

    /// The message row under a recent session: the last message activated in it, shaped
    /// like a search hit. Clicking it reopens the session and lands on that message.
    fn render_recent_message(
        &self,
        row: usize,
        recent: &RecentSession,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = recent.key.clone();
        let message_id = recent.message_id.clone();
        h_flex()
            .id(("recent-message", row))
            .w_full()
            .h(RECENT_MESSAGE_HEIGHT)
            .flex_shrink_0()
            .overflow_hidden()
            .pl_6()
            .pr_3()
            .py_1()
            .gap_2()
            .cursor_pointer()
            .hover(|style| style.bg(cx.theme().list_hover))
            .child(
                div()
                    .w(px(2.))
                    .flex_shrink_0()
                    .self_stretch()
                    .rounded_sm()
                    .bg(message_rail::role_accent(recent.role)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(recent.role.label().to_owned()),
                    )
                    .child(div().text_sm().line_clamp(2).child(recent.preview.clone())),
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                let permanent = event.click_count() >= 2;
                let Some(session) = this.sessions.get(&key).cloned() else {
                    return;
                };
                this.focus_document = permanent;
                this.open_session(session, permanent, window, cx);
                // Land on the recorded message once the document is open.
                this.bookmark_jump_pending = Some((key.clone(), message_id.clone()));
            }))
            .into_any_element()
    }

    fn render_settings(&mut self, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .id("settings")
            .size_full()
            .min_h_0()
            .overflow_y_scroll()
            .p_4()
            .gap_4()
            .child(
                v_flex()
                    .gap_2()
                    .child(div().flex_1().child("Sources & reading preferences"))
                    .child(
                        Button::new("choose-source")
                            .ghost()
                            .small()
                            .label("Add Copilot home…")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.pick_source(SourceKind::Copilot, cx)
                            })),
                    )
                    .child(
                        Button::new("choose-vscode-source")
                            .ghost()
                            .small()
                            .label("Add VS Code User…")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.pick_source(SourceKind::VsCode, cx)
                            })),
                    )
                    .child(
                        Button::new("choose-codex-source")
                            .ghost()
                            .small()
                            .label("Add Codex home…")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.pick_source(SourceKind::Codex, cx)
                            })),
                    )
                    .child(
                        Button::new("choose-claude-source")
                            .ghost()
                            .small()
                            .label("Add Claude home…")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.pick_source(SourceKind::Claude, cx)
                            })),
                    )
                    .child(
                        Button::new("choose-claude-desktop-source")
                            .ghost()
                            .small()
                            .label("Add Claude Desktop data…")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.pick_source(SourceKind::ClaudeDesktop, cx)
                            })),
                    )
                    .child(
                        Button::new("default-source")
                            .ghost()
                            .small()
                            .label("Use default source")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.settings.sources.clear();
                                this.settings.vscode_sources = None;
                                this.settings.codex_sources = None;
                                this.settings.claude_sources = None;
                                this.settings.claude_desktop_sources = None;
                                this.save_due = Some(Instant::now());
                                this.refresh(cx);
                            })),
                    )
                    .child(
                        Button::new("theme")
                            .ghost()
                            .small()
                            .label("Toggle theme")
                            .on_click(cx.listener(|this, _, window, cx| {
                                let dark = !cx.theme().is_dark();
                                Theme::change(
                                    if dark {
                                        ThemeMode::Dark
                                    } else {
                                        ThemeMode::Light
                                    },
                                    Some(window),
                                    cx,
                                );
                                this.settings.dark = Some(dark);
                                this.save_due = Some(Instant::now());
                            })),
                    )
                    .child(
                        Button::new("font-minus")
                            .ghost()
                            .small()
                            .label("A−")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.change_font(-1., cx);
                            })),
                    )
                    .child(
                        Button::new("font-plus")
                            .ghost()
                            .small()
                            .label("A+")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.change_font(1., cx);
                            })),
                    )
                    .child(
                        Button::new("system-theme")
                            .ghost()
                            .small()
                            .label("System theme")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.settings.dark = None;
                                Theme::sync_system_appearance(Some(window), cx);
                                this.save_due = Some(Instant::now());
                            })),
                    )
                    .child(
                        Button::new("clear")
                            .ghost()
                            .small()
                            .label("Clear local index")
                            .on_click(cx.listener(|this, _, _, cx| this.clear_index(cx))),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_sm()
                                    .child("Recently viewed sessions to keep"),
                            )
                            .child(
                                div()
                                    .w(px(96.))
                                    .child(NumberInput::new(&self.recent_limit_input)),
                            ),
                    )
                    .child(
                        Switch::new("show-excluded-sessions")
                            .label("Debug: Show Excluded Sessions")
                            .checked(self.settings.show_excluded_sessions)
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.settings.show_excluded_sessions = *checked;
                                this.save_due = Some(Instant::now());
                                this.table.update(cx, |table, cx| {
                                    SessionTable::update_rows(
                                        table,
                                        |data| {
                                            data.show_excluded = *checked;
                                            data.refilter();
                                        },
                                        cx,
                                    );
                                });
                            })),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(if self.settings.sources.is_empty() {
                        "Source: COPILOT_HOME or ~/.copilot".into()
                    } else {
                        format!(
                            "Sources: {}",
                            self.settings
                                .sources
                                .iter()
                                .map(|path| path.display().to_string())
                                .collect::<Vec<_>>()
                                .join(" · ")
                        )
                    }),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(match &self.settings.vscode_sources {
                        None => {
                            "VS Code: %APPDATA%\\Code\\User and Code - Insiders\\User".to_owned()
                        }
                        Some(roots) => format!(
                            "VS Code: {}",
                            roots
                                .iter()
                                .map(|root| root.display().to_string())
                                .collect::<Vec<_>>()
                                .join(" · ")
                        ),
                    }),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(match &self.settings.codex_sources {
                        None => "Codex: CODEX_HOME or ~/.codex".to_owned(),
                        Some(roots) => format!(
                            "Codex: {}",
                            roots
                                .iter()
                                .map(|root| root.display().to_string())
                                .collect::<Vec<_>>()
                                .join(" · ")
                        ),
                    }),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(match &self.settings.claude_sources {
                        None => "Claude: CLAUDE_CONFIG_DIR or ~/.claude".to_owned(),
                        Some(roots) => format!(
                            "Claude: {}",
                            roots
                                .iter()
                                .map(|root| root.display().to_string())
                                .collect::<Vec<_>>()
                                .join(" · ")
                        ),
                    }),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(match &self.settings.claude_desktop_sources {
                        None => {
                            "Claude Desktop: %LOCALAPPDATA%\\Claude-3p\\local-agent-mode-sessions"
                                .to_owned()
                        }
                        Some(roots) => format!(
                            "Claude Desktop: {}",
                            roots
                                .iter()
                                .map(|root| root.display().to_string())
                                .collect::<Vec<_>>()
                                .join(" · ")
                        ),
                    }),
            )
            .child(div().text_xs().child(
                "Read-only sources · Remote images blocked · Full history · Index stored locally",
            ))
            .into_any_element()
    }

    fn render_logs(&self, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .id("logs")
            .size_full()
            .min_h_0()
            .overflow_y_scroll()
            .p_4()
            .gap_2()
            .children(if self.diagnostics.is_empty() {
                vec![
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child("No log entries yet."),
                ]
            } else {
                self.diagnostics
                    .iter()
                    .rev()
                    .map(|message| div().text_sm().child(message.clone()))
                    .collect()
            })
            .into_any_element()
    }
}

impl Workbench {
    fn render_tab_strip(&self, cx: &mut Context<Self>) -> AnyElement {
        let tab_count = self.tabs.items.len();
        let active_index = active_tab_index(&self.tabs);
        let tabs: Vec<_> = self
            .tabs
            .items
            .iter()
            .enumerate()
            .map(|(index, tab)| {
                let key = tab.key.clone();
                let close_key = key.clone();
                let middle_key = key.clone();
                let drop_key = key.clone();
                let menu_key = key.clone();
                let owner = cx.weak_entity();
                let active = active_index == Some(index);
                let permanent = tab.permanent;
                let group = SharedString::from(format!("tab-group-{key}"));
                // Tabs map to sessions by key; Settings shows a gear and Logs has no icon.
                let tab_icon = if key == SETTINGS_TAB {
                    Some(TabIcon::Settings)
                } else {
                    self.sessions
                        .get(&key)
                        .map(|session| session.candidate.key.agent.clone())
                        .and_then(|agent| crate::assets::agent_icon(&agent, cx.theme().is_dark()))
                        .map(TabIcon::Agent)
                };
                let (text_color, background) = if active {
                    (cx.theme().tab_active_foreground, cx.theme().tab_active)
                } else {
                    (cx.theme().muted_foreground, cx.theme().tab_bar)
                };
                h_flex()
                    .id(SharedString::from(format!("tab-{key}")))
                    .group(group.clone())
                    .h(TAB_HEIGHT)
                    .flex_shrink_0()
                    .bg(background)
                    .border_color(cx.theme().border)
                    .cursor_pointer()
                    // Same border scheme as Zed: the active tab has no bottom border so it
                    // merges with the content; the 1px padding keeps tab sizes stable.
                    .map(|this| {
                        let relative = active_index.map(|active| index.cmp(&active));
                        if index == 0 {
                            if active {
                                this.pl_px().border_r_1().pb_px()
                            } else {
                                this.pl_px().pr_px().border_b_1()
                            }
                        } else if index + 1 == tab_count {
                            if active {
                                this.border_l_1().border_r_1().pb_px()
                            } else {
                                this.pl_px().border_b_1().border_r_1()
                            }
                        } else {
                            match relative {
                                Some(std::cmp::Ordering::Equal) => {
                                    this.border_l_1().border_r_1().pb_px()
                                }
                                Some(std::cmp::Ordering::Less) => {
                                    this.border_l_1().pr_px().border_b_1()
                                }
                                _ => this.border_r_1().pl_px().border_b_1(),
                            }
                        }
                    })
                    .when(!active, |this| {
                        this.hover(|style| {
                            style
                                .bg(cx.theme().secondary_hover)
                                .text_color(cx.theme().foreground)
                        })
                    })
                    .child(
                        h_flex()
                            .h(TAB_HEIGHT - px(1.))
                            .pl_3()
                            .pr_1()
                            .gap_1()
                            .text_color(text_color)
                            .children(tab_icon.map(TabIcon::element))
                            .child(
                                div()
                                    .max_w(px(190.))
                                    .text_sm()
                                    .text_ellipsis()
                                    .overflow_hidden()
                                    .when(!permanent, |title| title.italic())
                                    .child(tab.title.clone()),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .when(!active, |slot| {
                                        slot.invisible()
                                            .group_hover(group.clone(), |style| style.visible())
                                    })
                                    .child(
                                        Button::new(SharedString::from(format!("close-{key}")))
                                            .icon(IconName::Close)
                                            .ghost()
                                            .xsmall()
                                            .tooltip("Close Tab")
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                cx.stop_propagation();
                                                this.close(&close_key, window, cx);
                                            })),
                                    ),
                            ),
                    )
                    .on_aux_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        if event.is_middle_click() {
                            this.close(&middle_key, window, cx);
                            cx.stop_propagation();
                        }
                    }))
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        if event.click_count() >= 2 {
                            this.tabs.keep(&key);
                        }
                        this.save_due = Some(Instant::now() + Duration::from_secs(1));
                        this.activate(&key, window, cx);
                    }))
                    .on_drag(
                        DraggedTab {
                            key: tab.key.clone(),
                            title: tab.title.clone(),
                            icon: tab_icon,
                        },
                        |drag, _, _, cx| cx.new(|_| drag.clone()),
                    )
                    .drag_over::<DraggedTab>(|style, _, _, cx| {
                        style
                            .bg(cx.theme().drag_border.opacity(0.15))
                            .border_l_2()
                            .border_color(cx.theme().drag_border)
                    })
                    .on_drop(cx.listener(move |this, drag: &DraggedTab, _, cx| {
                        this.tabs.move_before(&drag.key, &drop_key);
                        this.save_due = Some(Instant::now());
                        cx.notify();
                    }))
                    .context_menu(move |menu, _, _| {
                        let keep_key = menu_key.clone();
                        let keep_owner = owner.clone();
                        let others_key = menu_key.clone();
                        let others_owner = owner.clone();
                        let right_key = menu_key.clone();
                        let right_owner = owner.clone();
                        menu.item(PopupMenuItem::new("Keep tab").on_click(move |_, _, cx| {
                            let _ = keep_owner.update(cx, |this, cx| {
                                this.tabs.keep(&keep_key);
                                this.save_due = Some(Instant::now());
                                cx.notify();
                            });
                        }))
                        .item(PopupMenuItem::new("Close other tabs").on_click(
                            move |_, window, cx| {
                                let _ = others_owner.update(cx, |this, cx| {
                                    let keys: Vec<_> = this
                                        .tabs
                                        .items
                                        .iter()
                                        .filter(|tab| tab.key != others_key)
                                        .map(|tab| tab.key.clone())
                                        .collect();
                                    for key in keys {
                                        this.close(&key, window, cx);
                                    }
                                });
                            },
                        ))
                        .item(
                            PopupMenuItem::new("Close tabs to the right").on_click(
                                move |_, window, cx| {
                                    let _ = right_owner.update(cx, |this, cx| {
                                        if let Some(index) = this
                                            .tabs
                                            .items
                                            .iter()
                                            .position(|tab| tab.key == right_key)
                                        {
                                            let keys: Vec<_> = this
                                                .tabs
                                                .items
                                                .iter()
                                                .skip(index + 1)
                                                .map(|tab| tab.key.clone())
                                                .collect();
                                            for key in keys {
                                                this.close(&key, window, cx);
                                            }
                                        }
                                    });
                                },
                            ),
                        )
                    })
            })
            .collect();
        div()
            .relative()
            .h(TAB_HEIGHT)
            .flex_shrink_0()
            .bg(cx.theme().tab_bar)
            // Baseline under the tabs; the active tab covers it.
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .border_b_1()
                    .border_color(cx.theme().border),
            )
            .child(
                h_flex()
                    .id("tabs")
                    .size_full()
                    .overflow_x_scroll()
                    .track_scroll(&self.tab_scroll)
                    .children(tabs)
                    .child(
                        div()
                            .id("tabs-end")
                            .flex_1()
                            .h_full()
                            .min_w(px(24.))
                            .drag_over::<DraggedTab>(|style, _, _, cx| {
                                style.bg(cx.theme().drag_border.opacity(0.15))
                            })
                            .on_drop(cx.listener(|this, drag: &DraggedTab, _, cx| {
                                this.tabs.move_before(&drag.key, "");
                                this.save_due = Some(Instant::now());
                                cx.notify();
                            })),
                    ),
            )
            .into_any_element()
    }
}

fn active_tab_index(tabs: &Tabs) -> Option<usize> {
    tabs.items
        .iter()
        .position(|tab| tabs.active.as_ref() == Some(&tab.key))
}

/// Promotes `key` to the front of the recently viewed history, attaching `message` as its
/// last activated message when known. The list is trimmed to `limit` entries. Returns
/// whether the history actually changed: re-activating the newest session with the same
/// message is a no-op, so the debounced history write is not even armed.
fn promote_recent(
    recents: &mut Vec<RecentSession>,
    key: &str,
    message: Option<(&str, Role, &str)>,
    limit: usize,
    viewed_at: i64,
) -> bool {
    let position = recents.iter().position(|recent| recent.key == key);
    if let Some(0) = position {
        let unchanged = match message {
            Some((message_id, _, _)) => recents[0].message_id == message_id,
            None => true,
        };
        if unchanged {
            return false;
        }
    }
    let mut entry = match position {
        Some(index) => recents.remove(index),
        None => RecentSession {
            key: key.to_owned(),
            ..Default::default()
        },
    };
    entry.viewed_at = viewed_at;
    if let Some((message_id, role, preview)) = message {
        entry.message_id = message_id.to_owned();
        entry.role = role;
        entry.preview = preview.to_owned();
    }
    recents.insert(0, entry);
    recents.truncate(limit.max(1));
    true
}

/// When a recently viewed session was opened: the time of day for today, otherwise the date.
fn viewed_label(viewed_at: i64) -> String {
    let time = chrono::DateTime::from_timestamp(viewed_at, 0)
        .unwrap_or_else(chrono::Utc::now)
        .with_timezone(&chrono::Local);
    if time.date_naive() == chrono::Local::now().date_naive() {
        time.format("%H:%M").to_string()
    } else {
        time.format("%m-%d %H:%M").to_string()
    }
}

/// Token counts in the reader's compact form: 999, 12.0k, 1.2M.
fn compact_tokens(value: u64) -> String {
    if value >= 1_000_000 {
        format!("{:.1}M", value as f64 / 1_000_000.)
    } else if value >= 1_000 {
        format!("{:.1}k", value as f64 / 1_000.)
    } else {
        value.to_string()
    }
}

/// The consumption line of a message: every field its driver recorded. Shares are only
/// shown when they carry information, so a cache hit of zero stays off the line.
fn usage_line(usage: &MessageUsage) -> String {
    let compact = |value: Option<u64>| value.filter(|value| *value > 0).map(compact_tokens);
    let mut line = String::new();
    if let Some(input) = usage.input {
        line.push_str(&format!("in {}", compact_tokens(input)));
        match (compact(usage.input_cached), compact(usage.input_cache_write)) {
            (Some(cached), Some(written)) => {
                line.push_str(&format!(" ({cached} cached · {written} written)"))
            }
            (Some(cached), None) => line.push_str(&format!(" ({cached} cached)")),
            (None, Some(written)) => line.push_str(&format!(" ({written} written)")),
            (None, None) => {}
        }
    }
    if let Some(output) = usage.output {
        if !line.is_empty() {
            line.push_str(" · ");
        }
        line.push_str(&format!("out {}", compact_tokens(output)));
        if let Some(reasoning) = compact(usage.output_reasoning) {
            line.push_str(&format!(" ({reasoning} reasoning)"));
        }
    }
    line
}

/// One hotkey tooltip: the keybinding alone, styled like the app's tooltips.
fn hotkey_hint(keystroke: &'static str, cx: &App) -> Div {
    div()
        .py_0p5()
        .px_2()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().tokens.popover)
        .text_color(cx.theme().popover_foreground)
        .text_sm()
        .shadow_md()
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(
                    Kbd::new(Keystroke::parse(keystroke).expect("valid keystroke"))
                        .appearance(false),
                ),
        )
}

impl Render for Workbench {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.focus_document {
            self.focus_document = false;
            self.doc_focus.focus(window, cx);
        }
        // Consume a pending history-size seed now that a window handle is available for
        // `set_value`.
        if let Some(limit) = self.recent_limit_seed.take() {
            self.recent_limit_input.update(cx, |state, cx| {
                state.set_value(limit.to_string(), window, cx);
            });
        }
        // Reveal the active tab when it changes, as Zed does.
        if self.scrolled_tab != self.tabs.active {
            self.scrolled_tab = self.tabs.active.clone();
            if let Some(index) = active_tab_index(&self.tabs) {
                self.tab_scroll.scroll_to_item(index);
            }
        }
        let view = window.current_view();
        let tab_strip = self.render_tab_strip(cx);
        let doc = self.render_document(cx);
        let sidebar = match self.sidebar_region {
            SidebarRegion::Search => self.render_search(cx),
            SidebarRegion::Bookmarks => self.render_bookmarks(cx),
            SidebarRegion::Sessions => {
                let (agent_filter, mut agent_choices) = {
                    let table = self.table.read(cx);
                    let delegate = table.delegate();
                    (
                        delegate.agent_filter.clone(),
                        delegate
                            .rows
                            .iter()
                            .map(|session| session.candidate.key.agent.clone())
                            .collect::<HashSet<_>>()
                            .into_iter()
                            .collect::<Vec<_>>(),
                    )
                };
                agent_choices.sort_by(|left, right| {
                    lexmechanic_core::agents::agent_name(left)
                        .cmp(lexmechanic_core::agents::agent_name(right))
                        .then_with(|| left.cmp(right))
                });
                let agent_label = agent_filter
                    .as_deref()
                    .map(lexmechanic_core::agents::agent_name)
                    .unwrap_or("All agents")
                    .to_owned();
                let menu_owner = cx.weak_entity();
                v_flex()
                    .size_full()
                    .min_h_0()
                    .child(
                        h_flex()
                            .p_2()
                            .gap_1()
                            .child(
                                Button::new("date-filter")
                                    .ghost()
                                    .small()
                                    .label(match self.table.read(cx).delegate().days {
                                        None => "All dates",
                                        _ => "30 days",
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.table.update(cx, |table, cx| {
                                            SessionTable::update_rows(
                                                table,
                                                |data| {
                                                    data.days = if data.days == Some(30) {
                                                        None
                                                    } else {
                                                        Some(30)
                                                    };
                                                    data.refilter();
                                                },
                                                cx,
                                            );
                                        });
                                    })),
                            )
                            .child(
                                Button::new("agent-filter")
                                    .ghost()
                                    .small()
                                    .dropdown_caret(true)
                                    .label(agent_label)
                                    .dropdown_menu(move |mut menu, _, _| {
                                        let owner = menu_owner.clone();
                                        menu =
                                            menu.item(PopupMenuItem::new("All agents").on_click(
                                                move |_, _, cx| {
                                                    let _ = owner.update(cx, |this, cx| {
                                                        this.table.update(cx, |table, cx| {
                                                            SessionTable::update_rows(
                                                                table,
                                                                |data| {
                                                                    data.agent_filter = None;
                                                                    data.refilter();
                                                                },
                                                                cx,
                                                            );
                                                        });
                                                    });
                                                },
                                            ));
                                        for agent in &agent_choices {
                                            let owner = menu_owner.clone();
                                            let agent_id = agent.clone();
                                            let label = lexmechanic_core::agents::agent_name(agent)
                                                .to_owned();
                                            menu = menu.item(PopupMenuItem::new(label).on_click(
                                                move |_, _, cx| {
                                                    let _ = owner.update(cx, |this, cx| {
                                                        this.table.update(cx, |table, cx| {
                                                            SessionTable::update_rows(
                                                                table,
                                                                |data| {
                                                                    data.agent_filter =
                                                                        Some(agent_id.clone());
                                                                    data.refilter();
                                                                },
                                                                cx,
                                                            );
                                                        });
                                                    });
                                                },
                                            ));
                                        }
                                        menu
                                    }),
                            )
                            .child(div().flex_1().child(Input::new(&self.filter_input))),
                    )
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .child(
                                DataTable::new(&self.table)
                                    .bordered(false)
                                    .stripe(false)
                                    .header_row_height(px(32.))
                                    .accessibility_label("Agent sessions"),
                            )
                            .child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .left_0()
                                    .h(px(32.))
                                    .w(px(SORT_SELECTOR_HEADER_WIDTH))
                                    .pl_1()
                                    .pr_1()
                                    .flex()
                                    .items_center()
                                    .justify_end()
                                    .child(self.render_time_sort_selector(cx)),
                            ),
                    )
                    .into_any_element()
            }
        };
        let index_button = self.render_index_button(cx);
        let search_status = if !self.search_state.is_empty() {
            Some(self.search_state.clone())
        } else if self.search_mode {
            Some(format!(
                "{}{} matches in {} sessions{}",
                if self.hits_complete {
                    ""
                } else {
                    "Searching… "
                },
                self.hits.len(),
                self.results.sessions(),
                if self.search_capped {
                    format!(
                        " · showing the first {SEARCH_HIT_LIMIT}; refine the search to see others"
                    )
                } else {
                    String::new()
                }
            ))
        } else {
            None
        };
        v_flex()
            .id("lexmechanic")
            .key_context("Lexmechanic")
            .track_focus(&self.focus)
            .size_full()
            .font_family("Segoe UI")
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_action(cx.listener(|this, _: &FindAll, window, cx| {
                this.show_region(SidebarRegion::Search, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowSessions, window, cx| {
                this.show_region(SidebarRegion::Sessions, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowBookmarks, window, cx| {
                this.show_region(SidebarRegion::Bookmarks, window, cx);
            }))
            .on_action(cx.listener(|this, _: &FindDocument, window, cx| {
                if !this.find_visible {
                    this.find_collapsed = this
                        .document
                        .as_ref()
                        .map(|document| (document.key.clone(), document.collapsed.clone()));
                }
                this.find_visible = true;
                this.find_input
                    .update(cx, |input, cx| input.focus(window, cx));
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| {
                if let Some(key) = this.tabs.active.clone() {
                    this.close(&key, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ReopenTab, window, cx| {
                if let Some(key) = this.tabs.reopen() {
                    this.activate(&key, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &NextTab, window, cx| {
                this.save_position();
                this.tabs.cycle(false);
                if let Some(session) = this
                    .tabs
                    .active
                    .as_ref()
                    .and_then(|key| this.sessions.get(key))
                    .cloned()
                {
                    this.load_document(session, cx);
                    this.doc_focus.focus(window, cx);
                }
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &PreviousTab, window, cx| {
                this.save_position();
                this.tabs.cycle(true);
                if let Some(session) = this
                    .tabs
                    .active
                    .as_ref()
                    .and_then(|key| this.sessions.get(key))
                    .cloned()
                {
                    this.load_document(session, cx);
                    this.doc_focus.focus(window, cx);
                }
                cx.notify();
            }))
            .on_key_up(cx.listener(|this, event: &KeyUpEvent, _, _| {
                if !event.keystroke.modifiers.control && this.tabs.finish_cycle() {
                    this.save_due = Some(Instant::now() + Duration::from_secs(1));
                }
            }))
            .on_modifiers_changed(cx.listener(|this, event: &ModifiersChangedEvent, _, _| {
                if !event.modifiers.control && this.tabs.finish_cycle() {
                    this.save_due = Some(Instant::now() + Duration::from_secs(1));
                }
            }))
            .on_action(cx.listener(|this, _: &OpenSelected, window, cx| {
                let session = this
                    .table
                    .read(cx)
                    .selected_row()
                    .and_then(|index| this.table.read(cx).delegate().at(index));
                if let Some(session) = session {
                    this.open_session(session, true, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &PreviewSelected, window, cx| {
                let session = this
                    .table
                    .read(cx)
                    .selected_row()
                    .and_then(|index| this.table.read(cx).delegate().at(index));
                if let Some(session) = session {
                    this.open_session(session, false, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &NextMessage, window, cx| {
                if this.input_focused(window, cx) {
                    cx.propagate();
                    return;
                }
                if let Some(document) = &mut this.document {
                    document.jump(
                        (document.current + 1).min(document.messages.len().saturating_sub(1)),
                    );
                }
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &PreviousMessage, window, cx| {
                if this.input_focused(window, cx) {
                    cx.propagate();
                    return;
                }
                if let Some(document) = &mut this.document {
                    document.jump(document.current.saturating_sub(1));
                }
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &Escape, window, cx| {
                if this
                    .document
                    .as_mut()
                    .is_some_and(|document| document.rail.dismiss_preview())
                {
                    cx.notify();
                    return;
                } else if this.find_visible {
                    this.close_find();
                } else if matches!(
                    this.sidebar_region,
                    SidebarRegion::Search | SidebarRegion::Bookmarks
                ) {
                    this.sidebar_region = SidebarRegion::Sessions;
                }
                this.hint_due = None;
                this.doc_focus.focus(window, cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &Refresh, _, cx| this.refresh(cx)))
            .on_action(
                cx.listener(|this, _: &NextHit, window, cx| this.step_hit(false, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &PreviousHit, window, cx| this.step_hit(true, window, cx)),
            )
            .child(
                div().flex_1().min_h_0().child(
                    h_resizable("workbench-panels")
                        .on_resize(cx.listener(|this, state: &Entity<ResizableState>, _, cx| {
                            this.settings.sidebar_width = state
                                .read(cx)
                                .sizes()
                                .first()
                                .map(|width| f32::from(*width));
                            this.save_due = Some(Instant::now() + Duration::from_secs(1));
                        }))
                        .child(
                            resizable_panel()
                                .size(px(self
                                    .settings
                                    .sidebar_width
                                    .unwrap_or(440.)
                                    .clamp(300., 800.)))
                                .size_range(px(300.)..px(800.))
                                .child(
                                    v_flex()
                                        .size_full()
                                        .min_h_0()
                                        .relative()
                                        .child(
                                            h_flex()
                                                .px_3()
                                                .h(TAB_HEIGHT)
                                                .gap_1()
                                                .bg(cx.theme().background)
                                                .border_b_1()
                                                .border_color(cx.theme().border)
                                                .on_prepaint({
                                                    let row_bounds =
                                                        self.tab_bar_row_bounds.clone();
                                                    move |bounds, window, _| {
                                                        let changed = {
                                                            let mut slot =
                                                                row_bounds.borrow_mut();
                                                            let changed = slot
                                                                .is_none_or(|previous| {
                                                                    previous != bounds
                                                                });
                                                            *slot = Some(bounds);
                                                            changed
                                                        };
                                                        if changed {
                                                            // The hotkey tooltips hang off this
                                                            // row's bounds; lay out again once
                                                            // they are known or change.
                                                            window.on_next_frame(move |_, cx| {
                                                                cx.notify(view)
                                                            });
                                                        }
                                                    }
                                                })
                                                .child(
                                                    Button::new("refresh")
                                                        .icon(IconName::RefreshCw)
                                                        .ghost()
                                                        .small()
                                                        .tooltip("Refresh")
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.refresh(cx)
                                                        })),
                                                )
                                                .child(
                                                    Button::new("settings")
                                                        .icon(IconName::Settings)
                                                        .ghost()
                                                        .small()
                                                        .tooltip("Settings")
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.save_position();
                                                            this.tabs.open(
                                                                SETTINGS_TAB.to_owned(),
                                                                "Settings".to_owned(),
                                                                true,
                                                            );
                                                            this.save_due = Some(
                                                                Instant::now()
                                                                    + Duration::from_secs(1),
                                                            );
                                                            cx.notify();
                                                        })),
                                                )
                                                .child(div().flex_1().min_w_0())
                                                .children(SidebarRegion::ALL.map(|region| {
                                                    self.render_region_tab(region, view, cx)
                                                })),
                                        )
                                        .child(div().flex_1().min_h_0().child(sidebar))
                                        // Last child, so the hotkey tooltips paint over the
                                        // panel below.
                                        .when(
                                            self.hovered_region.is_some()
                                                || self.hint_due.is_some(),
                                            |this| this.children(self.render_region_hints(cx)),
                                        ),
                                ),
                        )
                        .child(
                            resizable_panel().child(
                                v_flex()
                                    .size_full()
                                    .min_h_0()
                                    .child(tab_strip)
                                    .child(div().flex_1().min_h_0().child(doc)),
                            ),
                        ),
                ),
            )
            .child(
                h_flex()
                    .h(px(28.))
                    .flex_shrink_0()
                    .px_3()
                    .gap_4()
                    .bg(cx.theme().title_bar)
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .when_some(search_status, |bar, search_status| {
                        bar.child(
                            div()
                                .id("search-progress")
                                .flex_shrink_0()
                                .role(gpui_kit::Role::Status)
                                .aria_label(search_status.clone())
                                .child(search_status),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(self.status.clone()),
                    )
                    .child(
                        Button::new("diagnostic-count")
                            .ghost()
                            .xsmall()
                            .label(format!("{} notices", self.diagnostics.len()))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_logs(cx);
                            })),
                    )
                    .child(index_button),
            )
    }
}
