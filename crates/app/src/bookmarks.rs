use super::{Workbench, message_rail::role_accent};
use crate::{document::Document, persistence::Bookmark, session_table::SessionTable};
use chrono::{DateTime, Utc};
use gpui_kit::{
    component::{
        button::{Button, ButtonVariants},
        input::Input,
        scroll::ScrollableElement,
        *,
    },
    prelude::FluentBuilder,
    *,
};
use std::{
    cmp::Ordering,
    collections::HashSet,
    time::{Duration, Instant},
};

/// Matches the search result header height, so both lists share a visual rhythm.
const HEADER_HEIGHT: Pixels = px(32.);
/// Fits the role line and two preview lines, like a search hit row.
const ENTRY_HEIGHT: Pixels = px(76.);

/// One row of the grouped bookmark list: a session header, then the bookmarked messages.
#[derive(Debug, PartialEq)]
pub(super) enum BookmarkRow {
    Session {
        key: String,
        count: usize,
        collapsed: bool,
    },
    Entry(usize),
}

/// Groups bookmark indexes by session, ordered by session time newest first; sessions without a
/// known time sort last. Entries keep their insertion order within a group.
fn group_bookmarks(
    bookmarks: &[Bookmark],
    time: impl Fn(&str) -> Option<DateTime<Utc>>,
) -> Vec<(String, Vec<usize>)> {
    let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
    for (index, bookmark) in bookmarks.iter().enumerate() {
        if let Some((_, entries)) = groups.iter_mut().find(|(key, _)| *key == bookmark.session) {
            entries.push(index);
        } else {
            groups.push((bookmark.session.clone(), vec![index]));
        }
    }
    groups.sort_by(|(a, _), (b, _)| match (time(a), time(b)) {
        (Some(a), Some(b)) => b.cmp(&a),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    });
    groups
}

/// Flattens groups into rows, skipping the entries of collapsed groups.
fn bookmark_rows(
    groups: Vec<(String, Vec<usize>)>,
    collapsed: &HashSet<String>,
) -> Vec<BookmarkRow> {
    let mut rows = Vec::new();
    for (key, entries) in groups {
        let is_collapsed = collapsed.contains(&key);
        rows.push(BookmarkRow::Session {
            key,
            count: entries.len(),
            collapsed: is_collapsed,
        });
        if !is_collapsed {
            rows.extend(entries.into_iter().map(BookmarkRow::Entry));
        }
    }
    rows
}

impl Workbench {
    pub(super) fn rebuild_bookmark_rows(&mut self) {
        let mode = self.settings.mode;
        let query = self.bookmark_filter.to_lowercase();
        let cutoff = self
            .bookmark_days
            .map(|days| chrono::Utc::now() - chrono::Duration::days(days));
        let agent_filter = self.bookmark_agent_filter.as_deref();
        // The filters mirror the Sessions toolbar: they narrow whole sessions, so a
        // session that passes keeps all of its bookmarks.
        let bookmarks = self
            .settings
            .bookmarks
            .iter()
            .filter(|bookmark| match self.sessions.get(&bookmark.session) {
                // Sessions absent from the index cannot be checked against any filter,
                // so they stay visible only while the list is unfiltered.
                None => query.is_empty() && cutoff.is_none() && agent_filter.is_none(),
                Some(session) => {
                    agent_filter.is_none_or(|agent| session.candidate.key.agent == agent)
                        && cutoff.is_none_or(|cutoff| {
                            session.time(mode).is_some_and(|time| time >= cutoff)
                        })
                        && (query.is_empty()
                            || session
                                .workspace
                                .as_deref()
                                .unwrap_or_default()
                                .to_lowercase()
                                .contains(&query)
                            || session.name.to_lowercase().contains(&query))
                }
            })
            .cloned()
            .collect::<Vec<_>>();
        let groups = group_bookmarks(&bookmarks, |key| {
            self.sessions
                .get(key)
                .and_then(|session| session.time(mode))
        });
        self.bookmark_rows = bookmark_rows(groups, &self.collapsed_bookmark_groups);
    }

    pub(super) fn toggle_bookmark(&mut self, bookmark: Bookmark, cx: &mut Context<Self>) {
        if let Some(index) = self.settings.bookmarks.iter().position(|existing| {
            existing.session == bookmark.session && existing.message_id == bookmark.message_id
        }) {
            self.settings.bookmarks.remove(index);
        } else {
            self.settings.bookmarks.push(bookmark);
        }
        self.rebuild_bookmark_rows();
        self.save_due = Some(Instant::now() + Duration::from_secs(1));
        cx.notify();
    }

    fn toggle_bookmark_group(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.collapsed_bookmark_groups.remove(key) {
            self.collapsed_bookmark_groups.insert(key.to_owned());
        }
        self.rebuild_bookmark_rows();
        cx.notify();
    }

    /// Scrolls an open document to the bookmarked message, un-folding it if needed.
    pub(super) fn jump_to_bookmark(document: &mut Document, message_id: &str) -> bool {
        if let Some(ordinal) = document
            .messages
            .iter()
            .position(|message| message.native_id == message_id)
        {
            document.collapsed.remove(message_id);
            document.rebuild();
            document.jump(ordinal);
            return true;
        }
        false
    }

    pub(super) fn open_bookmark(
        &mut self,
        bookmark: Bookmark,
        permanent: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.sessions.get(&bookmark.session).cloned() else {
            self.status = "Session no longer available".into();
            cx.notify();
            return;
        };
        self.focus_document = permanent;
        self.open_session(session, permanent, window, cx);
        let jumped = self.document.as_mut().is_some_and(|document| {
            !document.loading
                && document.key == bookmark.session
                && Self::jump_to_bookmark(document, &bookmark.message_id)
        });
        if !jumped {
            self.bookmark_jump_pending = Some((bookmark.session, bookmark.message_id));
        }
    }

    pub(super) fn render_bookmarks(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let choices = Self::agent_choices(
            self.settings
                .bookmarks
                .iter()
                .filter_map(|bookmark| self.sessions.get(&bookmark.session))
                .map(|session| session.candidate.key.agent.clone()),
        );
        let menu_owner = cx.weak_entity();
        let mut column = v_flex().w_full();
        for index in 0..self.bookmark_rows.len() {
            column = column.child(self.render_bookmark_row(index, cx));
        }
        let content = if self.bookmark_rows.is_empty() {
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child("Bookmark messages to see them here")
                .into_any_element()
        } else {
            div()
                .id("bookmark-results")
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .border_t_1()
                .border_color(cx.theme().border)
                .track_scroll(&self.bookmark_scroll)
                .overflow_y_scroll()
                .child(column)
                .vertical_scrollbar(&self.bookmark_scroll)
                .into_any_element()
        };
        v_flex()
            .size_full()
            .min_h_0()
            .child(
                h_flex()
                    .p_2()
                    .gap_1()
                    .child(Self::render_date_filter_button(
                        "bookmark-dates",
                        self.bookmark_days,
                        cx,
                        |this, cx| {
                            this.bookmark_days = if this.bookmark_days == Some(30) {
                                None
                            } else {
                                Some(30)
                            };
                            this.rebuild_bookmark_rows();
                            cx.notify();
                        },
                    ))
                    .child(Self::render_agent_filter_button(
                        "bookmark-agent",
                        self.bookmark_agent_filter.as_deref(),
                        choices,
                        menu_owner,
                        |this, choice, cx| {
                            this.bookmark_agent_filter = choice;
                            this.rebuild_bookmark_rows();
                            cx.notify();
                        },
                    ))
                    .child(
                        div()
                            .flex_1()
                            .child(Input::new(&self.bookmark_filter_input)),
                    ),
            )
            .child(content)
            .into_any_element()
    }

    fn render_bookmark_row(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        match self.bookmark_rows.get(index) {
            Some(BookmarkRow::Session {
                key,
                count,
                collapsed,
            }) => self.render_bookmark_header(index, key, *count, *collapsed, cx),
            Some(BookmarkRow::Entry(entry)) => self.render_bookmark_entry(index, *entry, cx),
            None => div().into_any_element(),
        }
    }

    fn render_bookmark_header(
        &self,
        row: usize,
        key: &str,
        count: usize,
        collapsed: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let session = self.sessions.get(key).cloned();
        let agent = session
            .as_ref()
            .map(|session| session.candidate.key.agent.clone());
        let name = session
            .as_ref()
            .map(|session| session.name.clone())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "Session".into());
        let meta = [
            (count > 0).then(|| count.to_string()),
            session
                .as_ref()
                .map(|session| SessionTable::date_label(session, self.settings.mode)),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
        let toggle_key = key.to_owned();
        h_flex()
            .id(("bookmark-group", row))
            .w_full()
            .h(HEADER_HEIGHT)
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
                div().w(px(22.)).flex_shrink_0().child(
                    Button::new(("bookmark-toggle", row))
                        .icon(if collapsed {
                            IconName::ChevronRight
                        } else {
                            IconName::ChevronDown
                        })
                        .ghost()
                        .xsmall()
                        .tooltip(if collapsed {
                            "Show bookmarks"
                        } else {
                            "Hide bookmarks"
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle_bookmark_group(&toggle_key, cx);
                        })),
                ),
            )
            .child(
                // The agent icon follows the toggle; an empty slot keeps the titles aligned
                // when the agent has no bundled icon.
                div().w(px(22.)).flex_shrink_0().when_some(
                    agent
                        .as_deref()
                        .and_then(|agent| crate::assets::agent_icon(agent, cx.theme().is_dark())),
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
                    .child(meta),
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                let permanent = event.click_count() >= 2;
                if let Some(session) = session.clone() {
                    this.focus_document = permanent;
                    this.open_session(session, permanent, window, cx);
                }
            }))
            .into_any_element()
    }

    fn render_bookmark_entry(
        &self,
        row: usize,
        entry: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(bookmark) = self.settings.bookmarks.get(entry).cloned() else {
            return div().into_any_element();
        };
        let accent = role_accent(bookmark.role);
        let group = SharedString::from(format!("bookmark-{row}"));
        let remove = bookmark.clone();
        h_flex()
            .id(("bookmark-entry", row))
            .group(group.clone())
            .w_full()
            .h(ENTRY_HEIGHT)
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
                    .bg(accent),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!(
                                "#{} · {}",
                                bookmark.ordinal + 1,
                                bookmark.role.label()
                            )),
                    )
                    .child(
                        div()
                            .text_sm()
                            .line_clamp(2)
                            .child(bookmark.preview.clone()),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .invisible()
                    .group_hover(group, |style| style.visible())
                    .child(
                        Button::new(("bookmark-remove", row))
                            .icon(IconName::Close)
                            .ghost()
                            .xsmall()
                            .tooltip("Remove bookmark")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.toggle_bookmark(remove.clone(), cx);
                            })),
                    ),
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.open_bookmark(bookmark.clone(), event.click_count() >= 2, window, cx);
            }))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{BookmarkRow, bookmark_rows, group_bookmarks};
    use crate::persistence::Bookmark;
    use chrono::{DateTime, TimeZone, Utc};
    use std::collections::HashSet;

    fn bookmark(session: &str) -> Bookmark {
        Bookmark {
            session: session.into(),
            ..Default::default()
        }
    }

    /// Session "a" is the newest and "c" the oldest; "x" has no known time.
    fn time(key: &str) -> Option<DateTime<Utc>> {
        let day = match key {
            "a" => 3,
            "b" => 2,
            "c" => 1,
            _ => return None,
        };
        Some(Utc.with_ymd_and_hms(2026, 1, day, 0, 0, 0).unwrap())
    }

    #[test]
    fn bookmarks_group_by_session_newest_first_and_keep_insertion_order() {
        let bookmarks = vec![
            bookmark("b"),
            bookmark("a"),
            bookmark("b"),
            bookmark("c"),
            bookmark("x"),
        ];
        let groups = group_bookmarks(&bookmarks, time);
        assert_eq!(
            groups
                .iter()
                .map(|(key, _)| key.as_str())
                .collect::<Vec<_>>(),
            ["a", "b", "c", "x"]
        );
        assert_eq!(groups[1].1, [0, 2]);
    }

    #[test]
    fn rows_place_a_header_before_each_group_and_skip_collapsed_entries() {
        let groups = group_bookmarks(&[bookmark("b"), bookmark("a"), bookmark("b")], time);
        let rows = bookmark_rows(groups, &HashSet::new());
        assert_eq!(
            rows,
            [
                BookmarkRow::Session {
                    key: "a".into(),
                    count: 1,
                    collapsed: false,
                },
                BookmarkRow::Entry(1),
                BookmarkRow::Session {
                    key: "b".into(),
                    count: 2,
                    collapsed: false,
                },
                BookmarkRow::Entry(0),
                BookmarkRow::Entry(2),
            ]
        );
        let collapsed = HashSet::from(["b".to_owned()]);
        let rows = bookmark_rows(
            group_bookmarks(&[bookmark("b"), bookmark("a")], time),
            &collapsed,
        );
        assert_eq!(
            rows,
            [
                BookmarkRow::Session {
                    key: "a".into(),
                    count: 1,
                    collapsed: false,
                },
                BookmarkRow::Entry(1),
                BookmarkRow::Session {
                    key: "b".into(),
                    count: 1,
                    collapsed: true,
                },
            ]
        );
    }
}
