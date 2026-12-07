//! The Fast Tagger (FPT: one image, one field, one entry; SPEC.md §3.8): Enter stages
//! what was typed and goes to the next photo. Nothing is written here: that is "Write Changed
//! Metadata". It edits the fields that hold keywords; the keyword panel shows the others to be read.
//!
//! The photo that it is at is the selected photo, so the keyword panel's reading of it is used. An
//! entry leaves its box only when it has been staged: until the worker answers, the Fast Tagger stays,
//! and after a refusal the entry is there with the reason.

use crate::app::{About, App, Page};
use crate::suggest_list;
use crate::text::{file_name, sentence};
use crate::theme::{self, BODY, SMALL, TITLE, colors};
use crate::worker::{Cmd, Stager};
use eframe::egui::{
    self, Align, CentralPanel, Color32, FontFamily, FontId, Frame, Id, Key, Layout, Margin, Panel, Rect, Role, Sense,
    TextEdit, TextureHandle, Ui, WidgetInfo, pos2, vec2,
};
use fasttagger_core::engine::{SelectionField, SelectionView, StageReport};
use fasttagger_core::thumbs::{Thumb, ThumbKey};
use std::collections::VecDeque;
use std::ops::Range;
use std::path::PathBuf;

/// The longer side of the picture, in pixels.
pub(crate) const PREVIEW_EDGE: u32 = 1600;

/// The Fast Tagger and its entries that the worker has not answered yet.
#[derive(Default)]
pub(crate) struct FastTagger {
    open: Option<Tagging>,
    /// In the order they were sent. They outlive a Fast Tagger that was closed meanwhile.
    sent: VecDeque<Sent>,
    /// Counts what is put into the entry box, and the entries that are sent.
    count: u64,
    /// The photo that it was at when it closed last, for the slideshow that waited behind it.
    pub(crate) closed_at: Option<usize>,
}

/// The Fast Tagger while it is open.
struct Tagging {
    /// The photos it goes through, by their places.
    set: Vec<usize>,
    at: usize,
    /// The fields that can be chosen: ID and label.
    fields: Vec<(String, String)>,
    /// The field it tags: ID and label. When another FastTagger took it away, it is not among
    /// `fields`: nothing is staged until the user chooses another one or it is there again.
    field: Option<(String, String)>,
    entry: String,
    /// The box of the entry: it is another one for each text that was put into it, so that Undo does
    /// not bring back what was typed for another photo.
    entry_box: u64,
    /// The entry was typed in for this photo and field.
    touched: bool,
    /// The photo has been read, and the entry holds its value or what was typed over it.
    ready: bool,
    /// The number of the entry that was sent and not answered.
    waiting: Option<u64>,
    /// Why the entry was not staged.
    refusal: String,
    picture: Option<TextureHandle>,
    picture_note: String,
    /// The entry takes the keyboard when it can, and whether it has it.
    take_focus: bool,
    has_focus: bool,
    /// The selection to put back when the Fast Tagger closes, when several photos were selected.
    restore: Option<Vec<usize>>,
}

/// An entry on its way to be staged.
struct Sent {
    number: u64,
    photo: PathBuf,
    text: String,
    then: Then,
    /// [`App::staging_said`] before it was sent.
    said: u64,
}

/// What happens when an entry has been staged.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Then {
    Stay,
    Step(isize),
    Field(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sending {
    /// There was nothing to stage.
    Nothing,
    Sent,
    Refused,
}

/// What the Fast Tagger shows, for the tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FastTaggerView {
    pub name: String,
    /// "2 of 3".
    pub position: String,
    /// The field, and the fields that can be chosen.
    pub field: String,
    pub fields: Vec<String>,
    /// What the photo holds, with staged edits what it will hold.
    pub value: String,
    pub staged: bool,
    pub entry: String,
    pub note: String,
    pub can_edit: bool,
    pub has_picture: bool,
}

enum Ask {
    Enter,
    Step(isize),
    Field(String),
    Done,
}

impl Tagging {
    /// The place of the photo it is at.
    fn place(&self) -> Option<usize> {
        self.set.get(self.at).copied()
    }

    /// The ID of its field, if that is there.
    fn field_id(&self) -> Option<&str> {
        let (id, _) = self.field.as_ref()?;
        self.fields
            .iter()
            .find(|(known, _)| known == id)
            .map(|(id, _)| id.as_str())
    }

    fn position(&self) -> String {
        format!("{} of {}", self.at + 1, self.set.len())
    }

    /// The label of its field, also of one that is gone.
    fn label(&self) -> String {
        match &self.field {
            None => "No field".to_string(),
            Some((_, label)) if self.field_id().is_none() => format!("{label} (not there any more)"),
            Some((_, label)) => label.clone(),
        }
    }

    /// Puts a text into the entry box, as it is and not as typed.
    fn put(&mut self, text: &str, count: &mut u64) {
        self.entry = text.to_string();
        *count += 1;
        self.entry_box = *count;
        self.take_focus |= self.has_focus;
    }
}

/// What a field holds, with staged edits what it will hold.
fn value_of(field: &SelectionField) -> &str {
    field.staged_text.as_deref().unwrap_or(&field.text)
}

impl App {
    /// What the Fast Tagger shows, while it is open.
    pub fn fast_tagger(&self) -> Option<FastTaggerView> {
        let tagging = self.fast.open.as_ref()?;
        let field = self.fast_field();
        Some(FastTaggerView {
            name: self.entries().get(tagging.place()?)?.name.clone(),
            position: tagging.position(),
            field: tagging.label(),
            fields: tagging.fields.iter().map(|(_, label)| label.clone()).collect(),
            value: field.map(value_of).unwrap_or_default().to_string(),
            staged: field.is_some_and(|field| field.staged_text.is_some()),
            entry: tagging.entry.clone(),
            note: self.fast_note().0,
            can_edit: self.fast_can_edit(),
            has_picture: tagging.picture.is_some(),
        })
    }

    pub(crate) fn is_fast_tagging(&self) -> bool {
        self.fast.open.is_some()
    }

    /// It can be opened: there are photos to go through, and no table goes through them.
    pub(crate) fn can_fast_tag(&self) -> bool {
        !self.shown.is_empty() && !self.is_fast_tagging() && !self.tables.is_open()
    }

    /// The field that is tagged, as the photo was read last.
    fn fast_field(&self) -> Option<&SelectionField> {
        let id = self.fast.open.as_ref()?.field_id()?;
        let fields = &self.view.as_ref()?.fields;
        fields.iter().find(|field| field.field_id == id)
    }

    /// Something can be typed for the photo.
    fn fast_can_edit(&self) -> bool {
        let reads = |view: &SelectionView| view.count == 1 && view.read_only.is_empty() && view.unreadable.is_empty();
        self.fast
            .open
            .as_ref()
            .is_some_and(|tagging| tagging.ready && tagging.waiting.is_none())
            && self.view.as_ref().is_some_and(reads)
            && self.fast_field().is_some()
    }

    /// Something was typed that the photo does not hold, and is not staged.
    pub(crate) fn is_entry_changed(&self) -> bool {
        let typed = |tagging: &Tagging| tagging.touched && self.fast_field().map(value_of) != Some(&tagging.entry);
        self.fast.open.as_ref().is_some_and(typed)
    }

    /// What is to be said about the photo, and whether it is a problem.
    fn fast_note(&self) -> (String, bool) {
        let Some(tagging) = &self.fast.open else {
            return (String::new(), false);
        };
        if tagging.waiting.is_some() {
            return ("Staging…".to_string(), false);
        }
        if !tagging.refusal.is_empty() {
            return (tagging.refusal.clone(), true);
        }
        if !tagging.ready {
            return ("Reading the metadata…".to_string(), false);
        }
        if self.view.is_none() {
            return (self.photo_note.clone(), true);
        }
        if tagging.field_id().is_none() {
            let note = match &tagging.field {
                None => "There is no keyword field that can be tagged.".to_string(),
                Some((_, label)) if tagging.touched => format!(
                    "The field “{label}” is not there any more. What was typed for it is not staged, and goes when you \
                     choose another field or photo, or close the Fast Tagger."
                ),
                Some((_, label)) => format!("The field “{label}” is not there any more. Choose another field."),
            };
            return (note, true);
        }
        if !self.photo_note.is_empty() {
            return (self.photo_note.clone(), true);
        }
        (tagging.picture_note.clone(), true)
    }

    // ---------------------------------------------------------------------------------------------
    // Opening, going on, closing

    /// Goes through the selected photos; with one photo selected, through all that are shown, beginning
    /// at that photo.
    pub(crate) fn open_fast_tagger(&mut self) {
        let chosen = self.grid.selection().indices();
        let (set, at, restore) = match (self.fast_preset.take(), chosen.as_slice()) {
            // From a slideshow: its photos, from the slide that is shown.
            (Some((set, at)), _) => (set, at, Some(chosen)),
            (None, []) => return,
            (None, [one]) => ((0..self.entries().len()).collect(), *one, None),
            (None, _) => (chosen.clone(), 0, Some(chosen)),
        };
        self.fast.open = Some(Tagging {
            set,
            at,
            fields: Vec::new(),
            field: None,
            entry: String::new(),
            entry_box: 0,
            touched: false,
            ready: false,
            waiting: None,
            refusal: String::new(),
            picture: None,
            picture_note: String::new(),
            take_focus: true,
            has_focus: false,
            restore,
        });
        self.show_tagged();
    }

    /// Closes the Fast Tagger, if it is open. Several photos that were selected are selected again, and
    /// what was held back meanwhile is shown.
    pub(crate) fn close_fast_tagger(&mut self) {
        let Some(tagging) = self.fast.open.take() else { return };
        self.fast.closed_at = tagging.place();
        if let Some(restore) = tagging.restore {
            self.select(|selection, _| {
                for (step, index) in restore.iter().enumerate() {
                    selection.click(*index, step > 0, false);
                }
            });
        }
        if !self.fast.sent.is_empty() {
            // The panel ticks nothing over what its photos held before the last entry.
            self.show(self.shown.clone());
        }
        self.reveal_cursor = true;
        self.photos_free();
    }

    /// Shows the photo that the Fast Tagger is at: it becomes the selected photo, and its picture is
    /// asked for.
    fn show_tagged(&mut self) {
        let count = &mut self.fast.count;
        let Some(tagging) = &mut self.fast.open else { return };
        let Some(index) = tagging.place() else { return };
        tagging.touched = false;
        tagging.ready = false;
        tagging.refusal.clear();
        tagging.picture = None;
        tagging.picture_note.clear();
        tagging.take_focus = true;
        tagging.put("", count);
        self.select(|selection, _| selection.click(index, false, false));
        // A photo that was selected already has been read.
        self.fast_refresh();
        self.request_preview();
    }

    /// The photo has been read: the entry starts as the value, to be changed or added to. What was typed
    /// stays.
    pub(crate) fn fast_refresh(&mut self) {
        // What is on its way to be staged is not in this reading. The one after it has it.
        if self.is_staging() || !self.fast.sent.is_empty() {
            return;
        }
        let Some(view) = &self.view else { return };
        let count = &mut self.fast.count;
        let Some(tagging) = &mut self.fast.open else { return };
        let usable = |field: &&SelectionField| field.keywords && field.read_only.is_none();
        tagging.fields = view
            .fields
            .iter()
            .filter(usable)
            .map(|field| (field.field_id.clone(), field.label.clone()))
            .collect();
        // It starts with the keywords. If its field is gone later, it takes no other one by itself: the
        // user may be typing.
        tagging.field = match &tagging.field {
            None => {
                let start = tagging.fields.iter().find(|(id, _)| id == "keywords");
                start.or(tagging.fields.first()).cloned()
            }
            Some((at, _)) => {
                let now = tagging.fields.iter().find(|(id, _)| id == at);
                now.or(tagging.field.as_ref()).cloned()
            }
        };
        tagging.ready = true;
        if !tagging.touched {
            let id = tagging.field_id();
            let field = view.fields.iter().find(|field| Some(field.field_id.as_str()) == id);
            let value = field.map(value_of).unwrap_or_default();
            if tagging.entry != value {
                tagging.put(value, count);
            }
        }
    }

    /// The photo could not be read: the keyword panel's note says why.
    pub(crate) fn fast_unread(&mut self) {
        if let Some(tagging) = &mut self.fast.open {
            tagging.ready = true;
        }
    }

    /// What the photo holds is read again: until then, nothing is typed over the old value.
    fn read_tagged(&mut self) {
        if let Some(tagging) = &mut self.fast.open {
            tagging.ready = false;
        }
        self.refresh_view();
    }

    /// Goes on by `step`, if there is a photo.
    fn move_tagged(&mut self, step: isize) -> bool {
        let Some(tagging) = &mut self.fast.open else {
            return false;
        };
        let target = tagging.at.checked_add_signed(step);
        let Some(target) = target.filter(|target| *target < tagging.set.len()) else {
            return false;
        };
        tagging.at = target;
        self.show_tagged();
        true
    }

    // ---------------------------------------------------------------------------------------------
    // The entry

    /// Stages the entry, if it was typed in for this photo and differs from the value. Everything that
    /// leaves the entry comes through here: nothing that was typed is dropped, unless its field is gone.
    fn send_entry(&mut self, then: Then) -> Sending {
        let Some(tagging) = &self.fast.open else {
            return Sending::Nothing;
        };
        if tagging.waiting.is_some() || !self.is_entry_changed() {
            return Sending::Nothing;
        }
        let photo = tagging.place().and_then(|place| self.entries().get(place));
        let photo = photo.map(|entry| entry.path.clone());
        let (Some(photo), Some(field_id)) = (photo, tagging.field_id().map(str::to_string)) else {
            return Sending::Nothing;
        };
        let text = tagging.entry.clone();
        let sent = self.try_send(Cmd::Stage {
            from: Stager::FastTagger,
            photos: vec![photo.clone()],
            entries: vec![(field_id, text.clone())],
        });
        self.fast.count += 1;
        let number = self.fast.count;
        let Some(tagging) = &mut self.fast.open else {
            return Sending::Nothing;
        };
        match sent {
            Ok(()) => {
                tagging.touched = false;
                tagging.refusal.clear();
                tagging.waiting = Some(number);
                self.fast.sent.push_back(Sent {
                    number,
                    photo,
                    text,
                    then,
                    said: self.staging_said,
                });
                Sending::Sent
            }
            Err(why) => {
                tagging.refusal = format!("Not staged: {why}");
                tagging.take_focus = true;
                Sending::Refused
            }
        }
    }

    /// What was typed is staged, and the Fast Tagger may be left. `false` when the worker did not take
    /// it: the entry stays, with the reason.
    pub(crate) fn stage_entry(&mut self) -> bool {
        self.send_entry(Then::Stay) != Sending::Refused
    }

    /// Enter, Prev and Next. At the last photo Enter stages and stays (SPEC.md §3.8: Enter stages and
    /// advances, and never writes).
    fn step_tagged(&mut self, step: isize) {
        let Some(tagging) = &self.fast.open else { return };
        if tagging.waiting.is_none() && self.send_entry(Then::Step(step)) == Sending::Nothing {
            self.move_tagged(step);
        }
    }

    /// Another field is chosen. What was typed is staged for the field that it was typed for.
    fn choose_tagged(&mut self, field_id: String) {
        let Some(tagging) = &self.fast.open else { return };
        if tagging.waiting.is_none() && self.send_entry(Then::Field(field_id.clone())) == Sending::Nothing {
            self.take_field(&field_id);
            self.fast_refresh();
        }
    }

    fn take_field(&mut self, field_id: &str) {
        let count = &mut self.fast.count;
        let Some(tagging) = &mut self.fast.open else { return };
        if let Some(chosen) = tagging.fields.iter().find(|(id, _)| id == field_id).cloned() {
            tagging.field = Some(chosen);
            tagging.touched = false;
            tagging.refusal.clear();
            tagging.take_focus = true;
            tagging.put("", count);
        }
    }

    /// The worker's answer to an entry. Only a persisted edit is shown as staged; one that was refused
    /// is in its box again.
    pub(crate) fn entry_staged(&mut self, results: Vec<(String, fasttagger_core::Result<StageReport>)>) {
        let Some(sent) = self.fast.sent.pop_front() else { return };
        let refusal = results.into_iter().find_map(|(_, result)| match result {
            Err(e) => Some(e.message),
            Ok(report) if report.staged.is_empty() => {
                report.not_staged.first().map(|(_, why)| why.message().to_string())
            }
            Ok(_) => None,
        });
        let tagging = self.fast.open.as_mut();
        let here = tagging.filter(|tagging| tagging.waiting == Some(sent.number));
        match (refusal, here) {
            (Some(why), Some(tagging)) => {
                tagging.waiting = None;
                tagging.touched = true;
                tagging.refusal = format!("Not staged: {why}");
                tagging.take_focus = true;
                self.read_tagged();
            }
            // Its photo is not shown any more: the notice has what was typed.
            (Some(why), None) => {
                let name = file_name(&sent.photo.to_string_lossy());
                let what = format!("Not staged for {name}: {why} What was typed: “{}”", sent.text);
                self.notice(About::Staging, what, true);
                self.refresh_view();
            }
            (None, Some(tagging)) => {
                tagging.waiting = None;
                self.staging_went_through(sent.said);
                match sent.then {
                    Then::Step(step) if self.move_tagged(step) => {}
                    Then::Field(field_id) => {
                        self.take_field(&field_id);
                        self.read_tagged();
                    }
                    Then::Step(_) | Then::Stay => self.read_tagged(),
                }
            }
            (None, None) => {
                self.staging_went_through(sent.said);
                self.refresh_view();
            }
        }
    }

    // ---------------------------------------------------------------------------------------------
    // The picture

    /// Asks for the picture of the photo, and of the one after it. Where a revision is not known yet,
    /// the picture is asked for when that arrives.
    pub(crate) fn request_preview(&mut self) {
        let Some(tagging) = &self.fast.open else { return };
        let Some(place) = tagging.place() else { return };
        let next = tagging.set.get(tagging.at + 1).copied();
        let key = |index: usize| {
            let entry = self.entries().get(index)?;
            let key = ThumbKey {
                path: entry.path.clone(),
                revision: entry.revision?,
                edge: PREVIEW_EDGE,
            };
            Some((index, key))
        };
        let wanted: Vec<(usize, ThumbKey)> = [Some(place), next].into_iter().flatten().filter_map(key).collect();
        self.ask_pictures(place, wanted);
    }

    /// These photos have their revisions now.
    pub(crate) fn preview_revisions(&mut self, arrived: Range<usize>) {
        let Some(tagging) = &self.fast.open else { return };
        let waits = [tagging.place(), tagging.set.get(tagging.at + 1).copied()];
        if waits.into_iter().flatten().any(|place| arrived.contains(&place)) {
            self.request_preview();
        }
    }

    /// A picture of this size is ready. It is shown if the Fast Tagger is at its photo.
    pub(crate) fn show_preview(&mut self, thumb: &Thumb) {
        let here = |tagging: &Tagging| tagging.place() == Some(thumb.index);
        if !self.fast.open.as_ref().is_some_and(here) {
            return;
        }
        let texture = thumb.picture.as_ref().map(|picture| self.texture(&thumb.key, picture));
        let Some(tagging) = &mut self.fast.open else { return };
        match texture {
            Ok(texture) => {
                tagging.picture = Some(texture);
                tagging.picture_note.clear();
            }
            Err(why) => tagging.picture_note = format!("The picture cannot be shown: {}", sentence(why)),
        }
    }

    // ---------------------------------------------------------------------------------------------
    // How it is drawn

    pub(crate) fn fast_tagger_page(&mut self, ui: &mut Ui) {
        let Some(tagging) = &self.fast.open else { return };
        let Some(place) = tagging.place() else { return };
        let mut asks = Vec::new();
        let name = self.entries().get(place).map(|entry| entry.name.clone());
        let name = name.unwrap_or_default();
        // Until its own picture is there, the small one of the grid.
        let picture = tagging.picture.clone();
        let picture = picture.or_else(|| self.grid.picture(place).map(|small| small.texture.clone()));
        let canvas = Frame::new().fill(colors(ui).canvas);
        let side = Frame::new()
            .fill(colors(ui).panel)
            .inner_margin(Margin::symmetric(18, 14));
        Panel::right("fast tagger")
            .frame(side)
            .default_size(420.0)
            .size_range(340.0..=640.0)
            .show(ui, |ui| self.fast_tagger_side(ui, &name, &mut asks));
        CentralPanel::default()
            .frame(canvas)
            .show(ui, |ui| show_photo(ui, &name, picture.as_ref()));
        for ask in asks {
            match ask {
                Ask::Enter => self.step_tagged(1),
                Ask::Step(step) => self.step_tagged(step),
                Ask::Field(id) => self.choose_tagged(id),
                Ask::Done => self.open_page(Page::Browse),
            }
        }
    }

    fn fast_tagger_side(&mut self, ui: &mut Ui, name: &str, asks: &mut Vec<Ask>) {
        let c = colors(ui);
        let quiet = |text: &str| egui::RichText::new(text).color(c.quiet);
        let can_edit = self.fast_can_edit();
        let (note, problem) = self.fast_note();
        let value = self.fast_field().map(value_of).unwrap_or_default().to_string();
        let staged = self.fast_field().is_some_and(|field| field.staged_text.is_some());
        let paths = suggest_list::takes_paths(self.fast_field()).filter(|_| can_edit);
        let Some(tagging) = &mut self.fast.open else { return };
        let entry_id = Id::unique("fast tagger entry").with(tagging.entry_box);
        // The suggestion that Enter took is in the box before it is drawn.
        if let Some(keyword) = self.suggest.taken(entry_id) {
            self.suggest.put(ui.ctx(), entry_id, &mut tagging.entry, &keyword);
            tagging.touched = true;
            tagging.refusal.clear();
        }

        ui.horizontal(|ui| {
            ui.label(theme::strong("Fast Tagger", TITLE));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(quiet(&tagging.position()));
            });
        });
        theme::elided(ui, quiet(name)).on_hover_text(name);
        ui.add_space(12.0);

        let label = tagging.label();
        let width = ui.available_width();
        let combo = egui::ComboBox::from_id_salt("the field to tag")
            .width(width)
            .truncate()
            .selected_text(label.as_str())
            .show_ui(ui, |ui| {
                for (id, label) in &tagging.fields {
                    let chosen = tagging.field.as_ref().is_some_and(|(at, _)| at == id);
                    if ui.selectable_label(chosen, label.as_str()).clicked() && !chosen {
                        asks.push(Ask::Field(id.clone()));
                    }
                }
            });
        combo.response.accessible_name("The field to tag");
        ui.add_space(12.0);

        let held = ui.horizontal(|ui| {
            let held = if staged { "Will hold" } else { "Holds" };
            let held = ui.label(theme::strong(held, SMALL).color(c.quiet));
            if staged {
                theme::pill(ui, "staged, not written", c.staged, c.staged_ground);
            }
            held.id
        });
        let (text, ink) = match value.as_str() {
            "" => ("–", c.quiet),
            value => (value, c.text),
        };
        let text = egui::Label::new(egui::RichText::new(text).color(ink).size(BODY + 1.0));
        ui.add(text.wrap()).labelled_by(held.inner);
        ui.add_space(12.0);

        let edit = TextEdit::singleline(&mut tagging.entry)
            .id(entry_id)
            .event_filter(self.suggest.filter(entry_id))
            .hint_text("keywords; +++ adds, --- removes")
            .margin(Margin::symmetric(10, 8))
            .desired_width(f32::INFINITY);
        let entry = ui.add_enabled(can_edit, edit).accessible_name("Fast Tagger entry");
        if entry.changed() {
            tagging.touched = true;
            tagging.refusal.clear();
            self.suggest.typed(ui.ctx(), entry_id, &tagging.entry, paths);
        }
        // With a list of suggestions, Enter takes one of them (`Suggest::keys`); the next one goes on.
        if let Some(keyword) = self.suggest.show(ui, entry_id, &tagging.entry, entry.rect) {
            self.suggest.put(ui.ctx(), entry_id, &mut tagging.entry, &keyword);
            tagging.touched = true;
            tagging.refusal.clear();
        }
        if entry.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter)) {
            asks.push(Ask::Enter);
            tagging.take_focus = true;
        }
        // It gets the keyboard back when it can be used again.
        tagging.take_focus |= tagging.has_focus && !can_edit;
        if can_edit && std::mem::take(&mut tagging.take_focus) {
            entry.request_focus();
        }
        tagging.has_focus = entry.has_focus();
        let (first, last) = (tagging.at == 0, tagging.at + 1 >= tagging.set.len());
        // Of one height, so that the buttons below stay under the pointer.
        let size = vec2(ui.available_width(), 46.0);
        ui.allocate_ui_with_layout(size, Layout::top_down(Align::Min), |ui| {
            ui.set_min_size(size);
            if !note.is_empty() {
                let ink = if problem { c.problem } else { c.quiet };
                ui.add(egui::Label::new(egui::RichText::new(&note).color(ink)).wrap());
            }
        });

        let free = tagging.waiting.is_none();
        // Where nothing can be typed, Enter goes on all the same. It does not go past what was typed.
        let stuck = tagging.ready && free && !can_edit && !tagging.touched;
        let takes = stuck && std::mem::take(&mut tagging.take_focus);
        ui.horizontal(|ui| {
            let previous = theme::button(ui, "Prev", free && !first).on_hover_text("The photo before");
            if previous.clicked() {
                asks.push(Ask::Step(-1));
            }
            let next = theme::button(ui, "Next", free && !last).on_hover_text("The photo after");
            if next.clicked() {
                asks.push(Ask::Step(1));
            }
            let done = theme::button(ui, "Done", true).on_hover_text("Closes the Fast Tagger (Esc).");
            if done.clicked() {
                asks.push(Ask::Done);
            }
            if takes {
                if last { done } else { next }.request_focus();
            }
        });
        ui.add_space(10.0);
        let hint = if last {
            "Enter stages the entry. This is the last photo."
        } else {
            "Enter stages the entry and goes to the next photo."
        };
        ui.label(quiet(hint));
        ui.label(quiet("Nothing is written until “Write Changed Metadata”."));
    }
}

/// The photo to fit, in the place that there is.
fn show_photo(ui: &Ui, name: &str, picture: Option<&TextureHandle>) {
    let c = colors(ui);
    let area = ui.max_rect().shrink(14.0);
    let response = ui.interact(area, Id::unique("the photo that is tagged"), Sense::hover());
    response.widget_info(|| WidgetInfo::labeled(Role::Image, true, format!("The photo {name}")));
    let Some(picture) = picture else {
        let font = FontId::new(24.0, FontFamily::Proportional);
        ui.painter()
            .text(area.center(), egui::Align2::CENTER_CENTER, "…", font, c.quiet);
        return;
    };
    let size = picture.size_vec2();
    let scale = (area.width() / size.x).min(area.height() / size.y);
    let at = Rect::from_center_size(area.center(), size * scale);
    let whole = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    ui.painter().image(picture.id(), at, whole, Color32::WHITE);
}
