//! The entry boxes of the fields that the keyword panel does not choose for: FPT's "Metadata for
//! Selected" (SPEC.md §3.2, §3.6). A box shows what the selected photos hold, with staged edits what
//! they will hold, or `***multiple_values***` where they differ: a display state that is never
//! staged, because an untouched box stages nothing, as in FPT. What is typed replaces the value;
//! `+++` and `---` add to or take from each photo's own value, as the core reads an entry
//! (`plan::parse_entry`), which also turns each line break into a space, as FPT does.
//!
//! Each field's "Change", Ctrl-S and the keyword panel's "Change" stage, as in FPT; nothing is
//! written until "Write Changed Metadata". What was typed and not staged is staged when the
//! selection, the folder or the page changes, at Write and when the window closes, as the panel's
//! ticks are: it is never dropped. One that the worker refused is in its box again, with the reason.

use crate::app::{About, App};
use crate::suggest_list;
use crate::text::{file_name, photos};
use crate::theme::{self, SMALL, colors};
use crate::worker::{Cmd, Stager};
use eframe::egui::{self, Id, Margin, TextEdit, Ui};
use fasttagger_core::engine::{SelectionField, StageReport};
use fasttagger_core::model::EditAction;
use fasttagger_core::plan;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;

/// What is typed into the boxes, and what became of it.
#[derive(Default)]
pub(crate) struct Fields {
    /// What was typed and not staged, by field ID.
    typed: HashMap<String, String>,
    /// The photos that it was typed for.
    photos: Vec<PathBuf>,
    /// What was sent to be staged and not answered yet, in that order.
    sent: VecDeque<Sent>,
    /// What was staged, shown until the photos have been read again.
    settled: HashMap<String, String>,
    /// What the last staging of a field said, and whether that is a problem.
    notes: HashMap<String, (String, bool)>,
    /// The box of each field: the text that it held last, and its number. A box whose text the window
    /// puts in is another one, so that Undo does not bring back the text of other photos.
    boxes: HashMap<String, (String, u64)>,
    count: u64,
}

struct Sent {
    photos: Vec<PathBuf>,
    entries: Vec<(String, String)>,
    /// [`App::staging_said`] before it was sent.
    said: u64,
}

impl Fields {
    /// Something was sent to be staged and is not answered yet.
    pub(crate) fn is_sending(&self) -> bool {
        !self.sent.is_empty()
    }

    /// The panel shows these photos now. What was typed for others has been staged, or could not be.
    pub(crate) fn shows(&mut self, photos: &[PathBuf]) {
        if self.photos != photos {
            self.typed.clear();
            self.notes.clear();
            self.photos = photos.to_vec();
        }
        self.settled.clear();
    }

    /// The photos have been read again: what was staged is in what they hold.
    pub(crate) fn read_again(&mut self) {
        self.settled.clear();
    }

    /// The text that was sent last for this field and these photos, while it is on its way.
    fn on_its_way(&self, field_id: &str, photos: &[PathBuf]) -> Option<&String> {
        let sent = self.sent.iter().rev().filter(|sent| sent.photos == photos);
        let mut texts = sent.flat_map(|sent| sent.entries.iter());
        texts.find(|(id, _)| id == field_id).map(|(_, text)| text)
    }
}

/// What a field holds, with staged edits what it will hold.
fn value_of(field: &SelectionField) -> &str {
    field.staged_text.as_deref().unwrap_or(&field.text)
}

/// The box of a field, by its number.
fn box_id(field_id: &str, number: u64) -> Id {
    Id::unique("field entry").with(field_id).with(number)
}

impl App {
    /// What the box of a field shows: what was typed, or else [`Self::untyped_text`].
    fn box_text(&self, field: &SelectionField) -> String {
        let typed = self.fields.typed.get(&field.field_id);
        typed.map_or_else(|| self.untyped_text(field).to_string(), String::clone)
    }

    /// What the box shows while nothing is typed into it: what is on its way to be staged or was
    /// staged, or else what the photos held when they were read last. Typed text is a change when it
    /// differs from this: the last reading is older than a staging until the photos are read again.
    fn untyped_text<'a>(&'a self, field: &'a SelectionField) -> &'a str {
        let id = field.field_id.as_str();
        let sent = self.fields.on_its_way(id, &self.shown);
        let newer = sent.or_else(|| self.fields.settled.get(id));
        newer.map_or_else(|| value_of(field), String::as_str)
    }

    /// Something is typed into a box that the photos do not hold, and it is not staged.
    pub(crate) fn fields_changed(&self) -> bool {
        let Some(view) = &self.view else {
            return !self.fields.typed.is_empty();
        };
        view.fields.iter().any(|field| self.field_changed(field))
    }

    fn field_changed(&self, field: &SelectionField) -> bool {
        let typed = self.fields.typed.get(&field.field_id);
        typed.is_some_and(|text| text != self.untyped_text(field))
    }

    /// Can a field be typed into: it is not refused for every photo, and not every photo is.
    fn can_type(&self, field: &SelectionField) -> bool {
        let photos_can = self
            .view
            .as_ref()
            .is_some_and(|view| view.count > 0 && view.read_only.len() < view.count);
        photos_can && field.read_only.is_none()
    }

    /// Every change of the selection, the folder or the page, Write and the end of the window: what is
    /// ticked and what is typed is staged, as by Change, except that no emptied box is
    /// ([`Self::stage_fields`]). `false` when the worker did not take it: then it stays, with the reason.
    pub(crate) fn stage_panel(&mut self) -> bool {
        self.stage_choice() && self.stage_fields(None, false)
    }

    /// The keyword panel's "Change" and Ctrl-S: what is ticked and what is typed is staged, also a
    /// box that was emptied.
    pub(crate) fn change_panel(&mut self) -> bool {
        self.stage_choice() && self.stage_fields(None, true)
    }

    /// Stages what was typed, into one field or into every one. Each entry is staged for the photos
    /// that it was typed for. `false` when the worker did not take it.
    ///
    /// An emptied box takes the value out of the photos only when that is `asked` for by a Change or
    /// Ctrl-S (as in FPT; SPEC.md §3.6 "Clearing the mixed indicator is not 'delete all' without
    /// an explicit request"). Otherwise it is not staged, and a notice says so: nothing is taken out by
    /// leaving the photos.
    fn stage_fields(&mut self, only: Option<&str>, asked: bool) -> bool {
        let Some(view) = &self.view else { return true };
        // Before the notice below: the answer to what is sent here must leave it.
        let said = self.staging_said;
        let mut entries = Vec::new();
        let mut same = Vec::new();
        let mut emptied = Vec::new();
        for field in &view.fields {
            let id = field.field_id.as_str();
            if only.is_some_and(|only| only != id) {
                continue;
            }
            let Some(text) = self.fields.typed.get(id) else {
                continue;
            };
            let clears = matches!(plan::parse_entry(text, field.kind), Ok(EditAction::Clear));
            if text == self.untyped_text(field) {
                same.push(id.to_string());
            } else if clears && !asked {
                emptied.push((id.to_string(), field.label.clone()));
            } else {
                entries.push((id.to_string(), text.clone()));
            }
        }
        // What was typed back to what the photos hold is nothing to stage.
        for id in same {
            self.fields.typed.remove(&id);
        }
        // A field that is not in the settings any more takes nothing (as in the Fast Tagger).
        let known = |id: &String| view.fields.iter().any(|field| field.field_id == *id);
        self.fields.typed.retain(|id, _| known(id));
        if !emptied.is_empty() {
            let labels: Vec<String> = emptied.iter().map(|(_, label)| label.clone()).collect();
            let note = format!(
                "Not staged: {} emptied. Only Change or {} removes a value.",
                labels.join(", "),
                crate::keys::STAGE.name()
            );
            for (id, _) in emptied {
                self.fields.typed.remove(&id);
            }
            self.notice(About::Staging, note, true);
        }
        if entries.is_empty() {
            return true;
        }
        let photos = self.fields.photos.clone();
        let cmd = Cmd::Stage {
            from: Stager::Fields,
            photos: photos.clone(),
            entries: entries.clone(),
        };
        match self.try_send(cmd) {
            Ok(()) => {
                self.arranging.untouched = false;
                for (id, _) in &entries {
                    self.fields.typed.remove(id);
                    self.fields.notes.insert(id.clone(), ("Staging…".to_string(), false));
                }
                self.fields.sent.push_back(Sent { photos, entries, said });
                true
            }
            Err(why) => {
                for (id, _) in &entries {
                    self.fields
                        .notes
                        .insert(id.clone(), (format!("Not staged: {why}"), true));
                }
                false
            }
        }
    }

    /// The worker's answer: per field, what was staged, or why nothing was. A refused entry is in its
    /// box again while its photos are shown; otherwise a notice has what was typed.
    pub(crate) fn fields_staged(&mut self, results: Vec<(String, fasttagger_core::Result<StageReport>)>) {
        let Some(sent) = self.fields.sent.pop_front() else {
            return;
        };
        let here = sent.photos == self.shown;
        let label_of = |id: &str| {
            let fields = self.view.iter().flat_map(|view| &view.fields);
            let mut known = fields.filter(|field| field.field_id == id);
            known.next().map_or_else(|| id.to_string(), |field| field.label.clone())
        };
        let mut notices = Vec::new();
        for (id, result) in results {
            let text = sent.entries.iter().find(|(sent, _)| *sent == id);
            let text = text.map(|(_, text)| text.clone()).unwrap_or_default();
            let label = label_of(&id);
            let refusal = match &result {
                Err(e) => Some(e.message.clone()),
                Ok(report) if report.staged.is_empty() => {
                    report.not_staged.first().map(|(_, why)| why.message().to_string())
                }
                Ok(_) => None,
            };
            let fields = &mut self.fields;
            match (refusal, result) {
                (Some(why), _) if here => {
                    // What was typed meanwhile is newer.
                    fields.typed.entry(id.clone()).or_insert(text);
                    fields.notes.insert(id, (format!("Not staged: {why}"), true));
                }
                (Some(why), _) => {
                    let photos = photos(sent.photos.len());
                    notices.push(format!(
                        "{label} not staged for {photos}: {why} What was typed: “{text}”"
                    ));
                }
                (None, Ok(report)) => {
                    let note = match report.not_staged.first() {
                        Some((path, why)) => {
                            let note = format!(
                                "{label}: not staged for {}. The first, {}: {}",
                                photos(report.not_staged.len()),
                                file_name(path),
                                why.message()
                            );
                            notices.push(note.clone());
                            Some((note, true))
                        }
                        None if report.staged.is_empty() => Some(("The photos already hold this.".to_string(), false)),
                        None => None,
                    };
                    if here {
                        fields.settled.insert(id.clone(), text);
                        match note {
                            Some(note) => fields.notes.insert(id, note),
                            None => fields.notes.remove(&id),
                        };
                    }
                }
                (None, Err(_)) => {}
            }
        }
        if notices.is_empty() {
            self.staging_went_through(sent.said);
        } else {
            self.notice(About::Staging, notices.join(" "), true);
        }
        self.refresh_view();
    }

    // ---------------------------------------------------------------------------------------------
    // How it is drawn

    /// The fields that the panel does not choose for: an entry box for each that can be typed into,
    /// and the value with the reason for the others.
    pub(crate) fn field_rows(&mut self, ui: &mut Ui) {
        let Some(view) = &self.view else { return };
        // The panel's field, also while its lists are still read.
        let chosen = self.panel_field().map(|field| field.field_id.clone());
        let others: Vec<SelectionField> = view
            .fields
            .iter()
            .filter(|field| Some(&field.field_id) != chosen.as_ref())
            .cloned()
            .collect();
        for field in &others {
            if self.can_type(field) {
                self.field_entry(ui, field);
            } else {
                self.field_value(ui, field);
            }
            ui.add_space(6.0);
        }
    }

    /// The label of a field, with whether something of it is staged. Returns the label's ID. `button`
    /// is the word of the field's button, once its entry differs from what is there.
    fn field_head(&self, ui: &mut Ui, field: &SelectionField, button: Option<&str>) -> (Id, bool) {
        let c = colors(ui);
        let mut clicked = false;
        let label = ui.horizontal(|ui| {
            let label = ui.label(theme::strong(&field.label, SMALL).color(c.quiet));
            if field.staged_text.is_some() {
                theme::pill(ui, "staged, not written", c.staged, c.staged_ground);
            }
            // FPT shows the button of a field once its entry differs from what is there.
            if let Some(word) = button {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let button = ui.small_button(word).accessible_name(format!("{word} {}", field.label));
                    let hint =
                        crate::keys::text("Stage what was typed (Ctrl-S stages every field). Nothing is written.");
                    clicked = button.on_hover_text(hint).clicked();
                });
            }
            label.id
        });
        (label.inner, clicked)
    }

    /// A field that cannot be typed into: what the photos hold, and why.
    fn field_value(&self, ui: &mut Ui, field: &SelectionField) {
        let c = colors(ui);
        let (label, _) = self.field_head(ui, field, None);
        let text = value_of(field);
        let (text, ink) = if text.is_empty() {
            ("–", c.quiet)
        } else {
            (text, c.text)
        };
        let value = egui::Label::new(egui::RichText::new(text).color(ink));
        ui.add(value.wrap().selectable(true)).labelled_by(label);
        // When every photo is refused, the head of the panel says why.
        if let Some(refusal) = &field.read_only {
            let why = egui::Label::new(egui::RichText::new(&refusal.message).size(SMALL).color(c.problem));
            ui.add(why.wrap());
        }
    }

    /// The entry box of a field.
    fn field_entry(&mut self, ui: &mut Ui, field: &SelectionField) {
        let c = colors(ui);
        let id = field.field_id.clone();
        let mut text = self.box_text(field);
        // Text that the window puts in gets a new box; the keyboard stays where it was.
        let (held, number) = self
            .fields
            .boxes
            .entry(id.clone())
            .or_insert_with(|| (text.clone(), 0))
            .clone();
        let number = if held == text || self.fields.typed.contains_key(&id) {
            number
        } else {
            self.fields.count += 1;
            let next = self.fields.count;
            if ui.memory(|memory| memory.has_focus(box_id(&id, number))) {
                ui.memory_mut(|memory| memory.request_focus(box_id(&id, next)));
            }
            next
        };
        let entry_id = box_id(&id, number);
        // The suggestion that Enter took is in the box before it is drawn.
        let mut typed = false;
        if let Some(keyword) = self.suggest.taken(entry_id) {
            self.suggest.put(ui.ctx(), entry_id, &mut text, &keyword);
            typed = true;
        }
        let changed = self.field_changed(field) || typed;
        // FPT's button reads Append for a +++ entry, Remove for a --- entry and Change for any other.
        let word = changed.then(|| match plan::parse_entry(&text, field.kind) {
            Ok(EditAction::Append(_)) => "Append",
            Ok(EditAction::Remove(_)) => "Remove",
            _ => "Change",
        });
        let (_, change) = self.field_head(ui, field, word);
        let hint = if field.kind == plan::TagKind::List {
            "items; +++ adds, --- removes"
        } else {
            "+++ adds, --- removes"
        };
        let edit = if field.multiline {
            // A large box takes line breaks; each becomes a space when it is staged, as in FPT.
            TextEdit::multiline(&mut text).desired_rows(2)
        } else {
            // In a one-line box a typed Return does nothing, as in FPT: it neither stages nor leaves the box.
            TextEdit::singleline(&mut text).return_key(None)
        };
        let edit = edit
            .id(entry_id)
            .event_filter(self.suggest.filter(entry_id))
            .hint_text(hint)
            .margin(Margin::symmetric(8, 5))
            .desired_width(f32::INFINITY);
        // Named by the label above it (kittest and the window's MCP server find boxes by their name).
        let entry = ui.add(edit).accessible_name(&field.label);
        if entry.gained_focus() {
            entry.scroll_to_me(None);
        }
        let paths = suggest_list::takes_paths(Some(field));
        if entry.changed() {
            typed = true;
            self.suggest.typed(ui.ctx(), entry_id, &text, paths);
        }
        if let Some(keyword) = self.suggest.show(ui, entry_id, &text, entry.rect) {
            self.suggest.put(ui.ctx(), entry_id, &mut text, &keyword);
            typed = true;
        }
        if typed {
            if self.fields.typed.is_empty() {
                self.fields.photos = self.shown.clone();
            }
            self.fields.typed.insert(id.clone(), text.clone());
            self.fields.notes.remove(&id);
        }
        self.fields.boxes.insert(id.clone(), (text, number));
        if let Some((note, problem)) = self.fields.notes.get(&id) {
            let ink = if *problem { c.problem } else { c.quiet };
            ui.add(egui::Label::new(egui::RichText::new(note).size(SMALL).color(ink)).wrap());
        }
        if change {
            self.stage_fields(Some(&id), true);
        }
    }
}
