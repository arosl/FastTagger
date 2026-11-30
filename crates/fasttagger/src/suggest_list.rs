//! The list of suggestions under an entry box for keywords (FPT's suggestions while typing, SPEC.md
//! §3.2): while a keyword is typed, the keywords that were used before and fit it, the first row
//! chosen. Up and Down move in it, Enter or a click takes a row, Esc closes the list only. Taking one
//! changes the text in the box as typing does; nothing is staged by it. The list goes with the focus
//! of its box, with another photo, field or page, and when suggestions are switched off. What fits
//! and what taking one does are in [`fasttagger_core::suggest`].

use crate::theme::{BODY, colors};
use eframe::egui::text::{CCursor, CCursorRange};
use eframe::egui::text_edit::TextEditState;
use eframe::egui::{
    Align2, Area, Context, EventFilter, FontId, Frame, Id, Key, Margin, Modifiers, Order, Rect, Role, ScrollArea,
    Sense, Ui, WidgetInfo, pos2, vec2,
};
use fasttagger_core::engine::SelectionField;
use fasttagger_core::suggest::{self, Suggestions};
use std::sync::Arc;

/// The rows that are seen at once; more scroll.
const ROWS: usize = 10;
const ROW: f32 = 24.0;

/// The keywords that are suggested, and the list while one is shown.
#[derive(Default)]
pub struct Suggest {
    /// `None` while the settings say that none are suggested.
    known: Option<Arc<Suggestions>>,
    /// What is wrong with the file of suggestions, as the worker last said.
    pub problem: String,
    list: Option<List>,
}

/// The list under one entry box.
struct List {
    /// The entry box that it belongs to.
    entry: Id,
    /// The text of the box that the rows were found for. Another one, put in by the window, ends it.
    text: String,
    rows: Vec<String>,
    current: usize,
    /// The current row is brought into view.
    reveal: bool,
    /// The pass in which the list was drawn last, and where.
    drawn: u64,
    rect: Rect,
    /// The row that Enter took, for the box to put in when it is drawn next.
    taken: Option<String>,
}

/// What the list shows, for the tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuggestView {
    pub rows: Vec<String>,
    pub current: usize,
}

/// The fields that suggestions are made for, and whether paths are among them there.
pub(crate) fn takes_paths(field: Option<&SelectionField>) -> Option<bool> {
    field.filter(|field| field.keywords).map(|field| field.paths)
}

/// Where the cursor of an entry box is, in bytes; at its end when that is not known.
fn cursor_of(ctx: &Context, entry: Id, text: &str) -> usize {
    let state = TextEditState::load(ctx, entry);
    let at = state.and_then(|state| state.cursor.char_range());
    at.map_or(text.len(), |range| byte_at(text, range.primary.index.0))
}

/// The place in bytes of the character with this number.
fn byte_at(text: &str, chars: usize) -> usize {
    text.char_indices().nth(chars).map_or(text.len(), |(at, _)| at)
}

impl Suggest {
    /// The worker said what is suggested now.
    /// The settings say that keywords are suggested, as the worker said last.
    pub(crate) fn is_on(&self) -> bool {
        self.known.is_some()
    }

    pub(crate) fn set(&mut self, known: Option<Arc<Suggestions>>, problem: String) {
        if known.is_none() {
            self.list = None;
        }
        self.known = known;
        self.problem = problem;
    }

    pub(crate) fn close(&mut self) {
        self.list = None;
    }

    /// What the list shows, while it is open.
    pub fn view(&self) -> Option<SuggestView> {
        self.list.as_ref().map(|list| SuggestView {
            rows: list.rows.clone(),
            current: list.current,
        })
    }

    /// The list of this box, while it is there: it was drawn in the pass before, and the box has the
    /// keyboard.
    fn list_of(&mut self, ctx: &Context) -> Option<&mut List> {
        let pass = ctx.cumulative_pass_nr();
        let list = self.list.as_mut()?;
        let seen = list.drawn + 1 >= pass;
        let typing = ctx.memory(|memory| memory.has_focus(list.entry));
        (seen && typing).then_some(list)
    }

    /// The keys of the list, before anything else takes them: Up, Down, Enter and Esc.
    pub(crate) fn keys(&mut self, ctx: &Context) {
        let Some(list) = self.list_of(ctx) else { return };
        let pressed = |key| ctx.input_mut(|input| input.consume_key(Modifiers::NONE, key));
        if pressed(Key::ArrowDown) && list.current + 1 < list.rows.len() {
            list.current += 1;
            list.reveal = true;
        }
        if pressed(Key::ArrowUp) && list.current > 0 {
            list.current -= 1;
            list.reveal = true;
        }
        if pressed(Key::Enter) {
            list.taken = list.rows.get(list.current).cloned();
        }
        if pressed(Key::Escape) {
            self.list = None;
        }
    }

    /// The keys that an entry box keeps while its list is open: Up, Down and Esc are the list's.
    pub(crate) fn filter(&self, entry: Id) -> EventFilter {
        EventFilter {
            horizontal_arrows: true,
            vertical_arrows: true,
            escape: self.list.as_ref().is_some_and(|list| list.entry == entry),
            ..EventFilter::default()
        }
    }

    /// The row that Enter took for this box, if it did.
    pub(crate) fn taken(&mut self, entry: Id) -> Option<String> {
        let list = self.list.as_mut().filter(|list| list.entry == entry)?;
        list.taken.take()
    }

    /// Something was typed into a box: the keywords that fit what is in front of the cursor are
    /// listed under it. `paths` is `None` where the field gets no suggestions.
    pub(crate) fn typed(&mut self, ctx: &Context, entry: Id, text: &str, paths: Option<bool>) {
        let rows: Vec<String> = match (&self.known, paths) {
            (Some(known), Some(paths)) => {
                let cursor = cursor_of(ctx, entry, text);
                let matching = known.matching(text, cursor, paths);
                matching.into_iter().map(str::to_string).collect()
            }
            _ => Vec::new(),
        };
        self.list = (!rows.is_empty()).then(|| List {
            entry,
            text: text.to_string(),
            rows,
            current: 0,
            reveal: true,
            drawn: ctx.cumulative_pass_nr(),
            rect: Rect::NOTHING,
            taken: None,
        });
    }

    /// Draws the list of this box under it, or above it where there is no room below. Returns the row
    /// that was clicked.
    pub(crate) fn show(&mut self, ui: &Ui, entry: Id, text: &str, under: Rect) -> Option<String> {
        let ctx = ui.ctx().clone();
        let list = self.list.as_mut().filter(|list| list.entry == entry)?;
        let typing = ctx.memory(|memory| memory.has_focus(entry));
        // A press on the list (a row, its scroll bar) takes the keyboard from the box; it is given back.
        // Tab and a press elsewhere take it away.
        let on_list = ctx.input(|input| {
            let pressing = input.pointer.any_down() || input.pointer.any_released();
            pressing && input.pointer.hover_pos().is_some_and(|at| list.rect.contains(at))
        });
        if list.text != text || !(typing || on_list) {
            self.list = None;
            return None;
        }
        if !typing {
            ctx.memory_mut(|memory| memory.request_focus(entry));
        }
        let c = colors(ui);
        let shown = list.rows.len().min(ROWS);
        let height = shown as f32 * ROW + 8.0;
        let width = under.width().max(220.0);
        let below = ctx.content_rect().bottom() - under.bottom() >= height + 4.0;
        let (at, pivot) = match below {
            true => (under.left_bottom() + vec2(0.0, 2.0), Align2::LEFT_TOP),
            false => (under.left_top() - vec2(0.0, 2.0), Align2::LEFT_BOTTOM),
        };
        let mut clicked = None;
        let area = Area::new(entry.with("suggestions"))
            .order(Order::Foreground)
            .fixed_pos(at)
            .pivot(pivot)
            .show(&ctx, |ui| {
                let frame = Frame::popup(ui.style()).fill(c.field).inner_margin(Margin::same(4));
                frame.show(ui, |ui| {
                    ui.set_width(width - 8.0);
                    let rows = ScrollArea::vertical()
                        .id_salt(entry.with("suggestion rows"))
                        .max_height(shown as f32 * ROW)
                        .auto_shrink([false, true]);
                    rows.show_rows(ui, ROW, list.rows.len(), |ui, range| {
                        for at in range {
                            let keyword = &list.rows[at];
                            let (rect, row) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::CLICK);
                            let current = at == list.current;
                            // Not an option of a list box: those are the photos of the grid.
                            row.widget_info(|| WidgetInfo::selected(Role::ListItem, true, current, keyword));
                            if current {
                                ui.painter().rect_filled(rect, 4.0, c.selected);
                                if std::mem::take(&mut list.reveal) {
                                    ui.scroll_to_rect(rect, None);
                                }
                            } else if row.hovered() {
                                ui.painter().rect_filled(rect, 4.0, c.hover);
                            }
                            let ink = if current { c.on_accent } else { c.text };
                            let font = FontId::proportional(BODY);
                            let text_at = pos2(rect.left() + 8.0, rect.center().y);
                            ui.painter().text(text_at, Align2::LEFT_CENTER, keyword, font, ink);
                            if row.clicked() {
                                clicked = Some(keyword.clone());
                            }
                        }
                    });
                });
            });
        area.response
            .widget_info(|| WidgetInfo::labeled(Role::ListBox, true, "Suggested keywords"));
        list.rect = area.response.rect;
        list.drawn = ctx.cumulative_pass_nr();
        clicked
    }

    /// Puts a suggestion into a box: what was typed of it is replaced, and the typing goes on behind
    /// it (more of the typed words than FPT replaces: an INTENTIONAL_DIFFERENCE). The list goes.
    pub(crate) fn put(&mut self, ctx: &Context, entry: Id, text: &mut String, keyword: &str) {
        let completed = suggest::complete(text, cursor_of(ctx, entry, text), keyword);
        let chars = completed.text[..completed.cursor].chars().count();
        let mut state = TextEditState::load(ctx, entry).unwrap_or_default();
        state
            .cursor
            .set_char_range(Some(CCursorRange::one(CCursor::new(chars))));
        state.store(ctx, entry);
        ctx.memory_mut(|memory| memory.request_focus(entry));
        *text = completed.text;
        self.list = None;
    }
}

impl crate::app::App {
    /// The list of suggestions, while it is open: for the tests.
    pub fn suggestion_list(&self) -> Option<SuggestView> {
        self.suggest.view()
    }

    /// The keywords that are suggested, as the worker said last; `None` while none are: for the tests.
    pub fn suggested(&self) -> Option<Vec<String>> {
        let known = self.suggest.known.as_ref()?;
        Some(known.keywords().map(str::to_string).collect())
    }

    /// What is wrong with the file of the suggestions, as the worker said last: for the tests.
    pub fn suggestions_problem(&self) -> &str {
        &self.suggest.problem
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_in_characters_become_places_in_bytes() {
        assert_eq!(byte_at("äb", 0), 0);
        assert_eq!(byte_at("äb", 1), 2);
        assert_eq!(byte_at("äb", 2), 3);
        assert_eq!(byte_at("äb", 9), 3);
    }
}
