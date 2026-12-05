use crate::{runtime::DocumentMessage, workbench::message_rail::RailState};
use gpui_kit::{
    component::text::{RenderedText, TextViewState},
    *,
};
use lexmechanic_core::model::Role;
use std::collections::{HashMap, HashSet};

/// Fixed height of the session info card. It is also the steady reading-line position, so
/// the first message — which rests directly below the card — sits on the line at the top
/// of the document. Adjusting this constant moves the reading line with the card.
pub const SESSION_CARD_HEIGHT: f32 = 330.;
/// Blank region appended after the last message. It pins the last message's resting
/// bottom edge to `viewport_height - TRAILING_SPACER_HEIGHT`, which bounds how far the
/// reading line has to slide at the end of the scroll.
pub const TRAILING_SPACER_HEIGHT: f32 = 400.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocumentRow {
    /// Session info card pinned as the first row; scrolls away with the content.
    Card,
    Message {
        message: usize,
        part: usize,
    },
    /// Trailing blank region; not a navigation target and never saved as a reading position.
    Spacer,
}

pub struct CachedChunk {
    pub state: Entity<TextViewState>,
    pub bytes: usize,
    pub used: u64,
    pub highlighted: String,
    pub snapshot: Option<RenderedText>,
    pub source_prefix: usize,
}

pub struct Document {
    pub key: String,
    pub messages: Vec<DocumentMessage>,
    pub rows: Vec<DocumentRow>,
    pub collapsed: HashSet<String>,
    pub chunks: HashMap<(i64, usize), CachedChunk>,
    pub pending: HashSet<(i64, usize)>,
    pub list: ListState,
    pub nav_scroll: UniformListScrollHandle,
    pub rail: RailState,
    pub current: usize,
    pub sync_current: bool,
    pub complete: bool,
    pub loading: bool,
    pub tick: u64,
    pub reveal: Option<(i64, usize, usize)>,
    pub error: Option<String>,
    pub user_count: usize,
    pub assistant_count: usize,
    pub total_bytes: usize,
    /// Row whose top should rest at the reading line once it has been laid out.
    pending_align: Option<PendingAlign>,
}

/// Reading-line alignment for a jumped-to row. `Jump` waits for the row to be measured,
/// anchors it and rolls the view back by the card's height; `Refine` then corrects the
/// residual offset, because rows above the scroll top are only measured as they get
/// painted, so the first anchor can be off by their unmeasured heights.
#[derive(Clone, Copy)]
enum PendingAlign {
    Jump(usize),
    Refine { target: usize, attempts: u8 },
}

impl Document {
    pub fn new(key: String) -> Self {
        Self {
            key,
            messages: Vec::new(),
            rows: Vec::new(),
            collapsed: HashSet::new(),
            chunks: HashMap::new(),
            pending: HashSet::new(),
            list: ListState::new(0, ListAlignment::Top, px(500.)),
            nav_scroll: UniformListScrollHandle::new(),
            rail: RailState::default(),
            current: 0,
            sync_current: false,
            complete: false,
            loading: true,
            tick: 0,
            reveal: None,
            error: None,
            user_count: 0,
            assistant_count: 0,
            total_bytes: 0,
            pending_align: None,
        }
    }

    pub fn rebuild(&mut self) {
        self.rows.clear();
        self.pending_align = None;
        self.rows.push(DocumentRow::Card);
        self.user_count = 0;
        self.assistant_count = 0;
        self.total_bytes = 0;
        for (index, message) in self.messages.iter().enumerate() {
            match message.info.role {
                Role::User => self.user_count += 1,
                Role::Assistant => self.assistant_count += 1,
            }
            self.total_bytes += message.info.bytes;
            let count = if self.collapsed.contains(&message.native_id) {
                1
            } else {
                message.parts.len()
            };
            for part in 0..count {
                self.rows.push(DocumentRow::Message {
                    message: index,
                    part,
                });
            }
        }
        self.rows.push(DocumentRow::Spacer);
        self.list.reset(self.rows.len());
    }

    pub fn jump(&mut self, message: usize) {
        if let Some(index) = self.rows.iter().position(
            |row| matches!(row, DocumentRow::Message { message: target, .. } if *target == message),
        ) {
            self.current = message;
            self.rail
                .follow(self.messages.get(message).map(|message| message.info.rowid));
            self.align_row(index);
            self.follow_current();
        }
    }

    /// Scrolls `item_ix` so that its top rests at the reading line — the session card's
    /// height — instead of the viewport top. The anchor is applied immediately when the
    /// row is already measured, and otherwise on the next frame; either way a refine pass
    /// corrects the residual offset on the following frames.
    pub fn align_row(&mut self, item_ix: usize) {
        self.list.scroll_to(ListOffset {
            item_ix,
            offset_in_item: px(0.),
        });
        self.pending_align = Some(PendingAlign::Jump(item_ix));
        self.apply_pending_align();
    }

    /// Anchors the pending jump target at the reading line: rolls the view back by the
    /// session card's height, then refines until the target's measured top sits on the
    /// line. Refinement is capped, and a target near the end of the document simply
    /// clamps to the maximum scroll offset.
    pub fn apply_pending_align(&mut self) {
        let Some(pending) = self.pending_align else {
            return;
        };
        match pending {
            PendingAlign::Jump(target) => {
                if target >= self.rows.len() {
                    self.pending_align = None;
                    return;
                }
                // `bounds_for_item` is `Some` only for measured rows, so this gates the
                // pixel roll-back on the target having been laid out.
                if self.list.bounds_for_item(target).is_none() {
                    return;
                }
                self.pending_align = None;
                self.list.scroll_by(-px(SESSION_CARD_HEIGHT));
                self.pending_align = Some(PendingAlign::Refine {
                    target,
                    attempts: 0,
                });
            }
            PendingAlign::Refine { target, attempts } => {
                // Each frame paints a few more of the rows above the target, so the
                // measured delta shrinks monotonically until it converges on the line.
                if target >= self.rows.len() || attempts >= 10 {
                    self.pending_align = None;
                    return;
                }
                let Some(bounds) = self.list.bounds_for_item(target) else {
                    return;
                };
                let viewport_top = self.list.viewport_bounds().top();
                let delta = (bounds.top() - viewport_top) - px(SESSION_CARD_HEIGHT);
                if delta.abs() <= px(1.) {
                    self.pending_align = None;
                    return;
                }
                self.pending_align = Some(PendingAlign::Refine {
                    target,
                    attempts: attempts + 1,
                });
                self.list.scroll_by(delta);
            }
        }
    }

    /// Picks the message whose body first crosses the reading line. The line rests at the
    /// session card's height — exactly where the first message starts — and slides toward
    /// the last message's resting bottom edge near the end of the scroll.
    pub fn sync_current_from_scroll(&mut self) {
        if !std::mem::take(&mut self.sync_current) || self.rows.is_empty() {
            return;
        }
        let viewport = self.list.viewport_bounds();
        let height = viewport.size.height;
        if height <= px(0.) {
            return;
        }
        let max = self.list.max_offset_for_scrollbar().y.max(px(0.));
        let offset = (-self.list.scroll_px_offset_for_scrollbar().y).clamp(px(0.), max);
        let line = reading_line(offset, max, height).min((height - px(1.)).max(px(0.)));
        let probe = viewport.top() + line;
        let mut index = self
            .list
            .logical_scroll_top()
            .item_ix
            .min(self.rows.len() - 1);
        while index + 1 < self.rows.len() {
            match self.list.bounds_for_item(index) {
                Some(bounds) if bounds.bottom() <= probe => index += 1,
                _ => break,
            }
        }
        if self.messages.is_empty() {
            return;
        }
        let current = match self.rows[index] {
            DocumentRow::Card => 0,
            DocumentRow::Spacer => self.messages.len() - 1,
            DocumentRow::Message { message, .. } => message,
        };
        if current != self.current {
            self.current = current;
            self.rail
                .follow(Some(self.messages[self.current].info.rowid));
            self.follow_current();
        }
    }

    pub fn follow_current(&self) {
        if !self.rail.exploring() && !self.messages.is_empty() {
            self.nav_scroll
                .scroll_to_item(self.current, ScrollStrategy::Nearest);
        }
    }

    pub fn evict(&mut self) {
        let mut bytes: usize = self.chunks.values().map(|chunk| chunk.bytes).sum();
        if bytes <= 128 * 1024 * 1024 && self.chunks.len() <= 256 {
            return;
        }
        let mut oldest: Vec<_> = self
            .chunks
            .iter()
            .map(|(key, value)| (*key, value.used, value.bytes))
            .collect();
        oldest.sort_by_key(|(_, used, _)| *used);
        for (key, _, size) in oldest {
            if bytes <= 96 * 1024 * 1024 && self.chunks.len() <= 192 {
                break;
            }
            self.chunks.remove(&key);
            bytes = bytes.saturating_sub(size);
        }
    }
}

/// Reading line position within the viewport for a scroll `offset` out of `max`.
///
/// The line rests at the session card's height, where the first message starts, so no
/// top-of-document ramp is needed. Near the end of the scroll it slides down to the last
/// message's resting bottom edge (`height - spacer`); the trailing spacer keeps that
/// target close to the steady line, so the slide stays short.
fn reading_line(offset: Pixels, max: Pixels, height: Pixels) -> Pixels {
    let card = px(SESSION_CARD_HEIGHT);
    let spacer = px(TRAILING_SPACER_HEIGHT);
    let remaining = max - offset;
    card.max(height - spacer - remaining)
}

#[cfg(test)]
mod tests {
    use super::{
        Document, DocumentRow, SESSION_CARD_HEIGHT, TRAILING_SPACER_HEIGHT, px, reading_line,
    };
    use crate::runtime::DocumentMessage;
    use lexmechanic_core::{model::Role, store::MessageInfo};
    use std::ops::Range;

    #[test]
    fn reading_line_rests_at_card_and_slides_to_last_message() {
        let card = px(SESSION_CARD_HEIGHT);
        let spacer = px(TRAILING_SPACER_HEIGHT);
        let h = px(760.);
        // Steady state: the line sits at the card height anywhere mid-scroll.
        assert_eq!(reading_line(px(0.), px(5000.), h), card);
        assert_eq!(reading_line(px(2000.), px(5000.), h), card);
        assert_eq!(reading_line(px(3300.), px(5000.), h), card);
        // Tail: the line rests at the card while its target is above the card's bottom,
        // then slides to the last message's resting bottom edge.
        assert_eq!(reading_line(px(4940.), px(5000.), h), card);
        assert_eq!(reading_line(px(4990.), px(5000.), h), h - spacer - px(10.));
        assert_eq!(reading_line(px(5000.), px(5000.), h), h - spacer);
        // Short panes clamp the tail slide to the card height.
        assert_eq!(reading_line(px(50.), px(100.), px(300.)), card);
        assert_eq!(reading_line(px(0.), px(0.), px(300.)), card);
    }

    fn message(rowid: i64, ordinal: usize, native: &str, parts: usize) -> DocumentMessage {
        DocumentMessage {
            info: MessageInfo {
                rowid,
                ordinal,
                role: if ordinal.is_multiple_of(2) {
                    Role::User
                } else {
                    Role::Assistant
                },
                time: lexmechanic_core::model::MessageTime::Missing,
                bytes: 12,
                preview: "preview".into(),
                native_id: native.to_owned(),
                attachment_names: Vec::new(),
                model: None,
                usage: None,
            },
            native_id: native.to_owned(),
            parts: (0..parts)
                .map(|part| part * 10..part * 10 + 10)
                .collect::<Vec<Range<usize>>>(),
            attachment_names: Vec::new(),
        }
    }

    #[test]
    fn rebuild_pins_card_and_spacer_rows() {
        let mut document = Document::new("k".into());
        document.messages = vec![message(1, 0, "a", 2), message(2, 1, "b", 1)];
        document.rebuild();
        assert_eq!(document.rows.first(), Some(&DocumentRow::Card));
        assert_eq!(document.rows.last(), Some(&DocumentRow::Spacer));
        assert_eq!(document.rows.len(), 5);
        assert_eq!(document.user_count, 1);
        assert_eq!(document.assistant_count, 1);
        assert_eq!(document.total_bytes, 24);
        // Jumping targets only message rows, never the card or spacer.
        document.jump(1);
        assert_eq!(document.current, 1);
        assert_eq!(document.list.logical_scroll_top().item_ix, 3);
    }

    #[test]
    fn rebuild_collapsed_messages_occupy_one_row() {
        let mut document = Document::new("k".into());
        document.messages = vec![message(1, 0, "a", 3)];
        document.collapsed.insert("a".into());
        document.rebuild();
        assert_eq!(document.rows.len(), 3);
    }
}
