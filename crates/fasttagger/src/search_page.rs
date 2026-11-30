//! The page "Search Metadata" (FPT's search of indexed folders, SPEC.md §3.2, §15): what to look for, in
//! rows of fields, the index, and the searches that are kept. The rows and the sentences are in
//! [`crate::search`]. The worker searches and updates the index; the found photos are shown in the
//! grid, like a folder's.

use crate::app::{App, Arrived, FileRequest, Page};
use crate::pages::head;
use crate::search::{self, Draft, SearchPage, event_note, index_note, result_note, summary};
use crate::text::photos;
use crate::theme::{self, Icon, SMALL, colors};
use crate::worker::Cmd;
use eframe::egui::{self, Align, Frame, Id, Key, Layout, Margin, RichText, ScrollArea, TextEdit, Ui, vec2};
use fasttagger_core::search::{CsvReport, Explored, Search, SearchResult, UpdateEvent, VIEWS};
use std::path::PathBuf;

/// What can be written into a row.
const GRAMMAR: &str = "dog cat: one of the words · +dog -cat: with and without · \"two words\": as written · {dog}: \
                       a whole keyword · [animal]: a keyword list or a branch of one · >=4, <\"m\": compared · \
                       count>=3: so many keywords. All rows with a text must match.";

#[derive(Default)]
pub struct Searching {
    /// What the worker last reported of the index and the kept searches. `None` until then.
    page: Option<SearchPage>,
    /// Why that cannot be read.
    problem: String,
    /// The rows of a term: ID and label of each.
    rows: Vec<(String, String)>,
    draft: Draft,
    /// The photos of the last search, in their order.
    found: Vec<PathBuf>,
    /// A search is being made.
    busy: bool,
    /// The index is being updated.
    updating: bool,
    /// What the update said last.
    update_note: String,
    update_problem: bool,
    /// What the last search found, or why it found nothing, and what became of a kept search.
    note: String,
    note_problem: bool,
    /// The name that the search is saved as, or was loaded by.
    name: String,
    /// Counts up when a row may be another one than before: its entry boxes are then new ones, and
    /// none of them has the cursor or the undo of another.
    generation: u64,
    /// The row that takes the keyboard when it is drawn next.
    focus: Option<(usize, usize)>,
    /// "Add a Term" takes the keyboard when it is drawn next: a term that had it is gone.
    focus_add: bool,
    explorer: Explorer,
}

/// The Metadata Explorer at the bottom of the page (SPEC.md §3.2): the values of one field in
/// the index, each with its photos, filtered in turn, searched, exported, and the view counts.
#[derive(Default)]
struct Explorer {
    /// The values are shown.
    open: bool,
    /// The ID of the field, or [`VIEWS`]. Empty until one is chosen.
    field: String,
    /// What is typed into the filter.
    filter: String,
    /// The filters that were applied, in turn.
    filters: Vec<String>,
    /// What the worker answered for the field and the filters.
    shown: Option<Explored>,
    /// An answer is awaited.
    busy: bool,
    note: String,
    problem: bool,
    /// "Reset View Counts…" asks first.
    asking_reset: bool,
}

/// What the user did on the page, once it is drawn.
enum Act {
    Back,
    Search,
    View,
    Update,
    Stop,
    Folders,
    Recent(usize),
    Saved(usize),
    Save,
    Delete,
    OpenFile,
    AddTerm,
    RemoveTerm(usize),
    Clear,
    /// The explorer is opened or closed.
    Explorer,
    /// A field is chosen in the explorer: its values, without filters.
    Explore(String),
    Filter,
    ClearFilters,
    SearchValues,
    CopyValues,
    ExportCsv,
    ResetViews,
}

impl Searching {
    /// What the page says of the index.
    pub fn index_note(&self) -> String {
        match &self.page {
            _ if !self.problem.is_empty() => self.problem.clone(),
            Some(page) => index_note(page),
            None => "Reading the search index…".to_string(),
        }
    }

    /// What the update of the index said last.
    pub fn update_note(&self) -> &str {
        &self.update_note
    }

    /// What the last search found, or why it found nothing.
    pub fn note(&self) -> &str {
        &self.note
    }

    /// The search as the rows have it.
    pub fn search(&self) -> Search {
        self.draft.search()
    }

    /// How many terms the page has.
    pub fn terms(&self) -> usize {
        self.draft.terms.len()
    }

    /// The photos that the last search found.
    pub fn found(&self) -> &[PathBuf] {
        &self.found
    }

    pub fn is_updating(&self) -> bool {
        self.updating
    }

    /// The values that the explorer shows, each with its photos.
    pub fn explored(&self) -> Vec<(String, usize)> {
        let values = self.explorer.shown.iter().flat_map(|shown| &shown.values);
        values.map(|counted| (counted.value.clone(), counted.photos)).collect()
    }

    /// What the explorer says of what it did last, or why it did not.
    pub fn explorer_note(&self) -> &str {
        &self.explorer.note
    }

    /// What the explorer says of the values that it shows.
    pub fn explorer_summary(&self) -> String {
        let explorer = &self.explorer;
        match &explorer.shown {
            Some(shown) => explored_note(shown, &explorer.filters),
            None if explorer.busy => "Reading the values…".to_string(),
            None => String::new(),
        }
    }

    /// The explorer waits for an answer.
    pub fn is_exploring(&self) -> bool {
        self.explorer.busy
    }

    /// The fields that the explorer offers: ID and label, the view counts last.
    fn explorer_fields(&self) -> Vec<(String, String)> {
        let mut fields = self.page.as_ref().map(|page| page.fields.clone()).unwrap_or_default();
        fields.push((VIEWS.to_string(), VIEWS_LABEL.to_string()));
        fields
    }

    /// The searches that were made lately, the latest first, as a line each.
    pub fn recent(&self) -> Vec<String> {
        let recent = self.page.iter().flat_map(|page| &page.kept.recent);
        recent.map(|search| summary(search, &self.rows)).collect()
    }

    /// The names of the saved searches.
    pub fn saved(&self) -> Vec<String> {
        let saved = self.page.iter().flat_map(|page| &page.kept.saved);
        saved.map(|saved| saved.name.clone()).collect()
    }

    /// The saved search that has the name that is typed.
    fn saved_by_name(&self) -> Option<String> {
        let wanted = self.name.trim().to_lowercase();
        self.saved().into_iter().find(|name| name.to_lowercase() == wanted)
    }

    pub(crate) fn say(&mut self, note: impl Into<String>, problem: bool) {
        self.note = note.into();
        self.note_problem = problem;
    }

    /// Other rows, or the same ones with other texts.
    fn rows_changed(&mut self) {
        self.generation += 1;
    }

    /// The rows show a search. What this installation has no row for is said.
    fn load(&mut self, search: &Search) {
        let (draft, dropped) = Draft::load(search, &self.rows);
        self.draft = draft;
        self.rows_changed();
        let left_out = match dropped.len() {
            0 => String::new(),
            1 => "1 row of this search was left out: it searches a field that is not there any more.".to_string(),
            n => format!("{n} rows of this search were left out: they search fields that are not there any more."),
        };
        let problem = !left_out.is_empty();
        self.say(left_out, problem);
    }

    /// What the worker says of the index and the kept searches. What is typed stays.
    fn arrived(&mut self, page: SearchPage) {
        let rows = search::rows(&page.fields);
        if self.rows != rows {
            self.draft = if self.rows.is_empty() {
                Draft::new(&rows)
            } else {
                self.draft.with_rows(&rows)
            };
            self.rows = rows;
            self.rows_changed();
        }
        self.updating = page.updating;
        self.problem.clear();
        self.page = Some(page);
    }
}

impl App {
    /// The Search page.
    pub fn searching(&self) -> &Searching {
        &self.searching
    }

    /// The page opens: with the rows as they were left. The explorer reads its values again: the index
    /// or the view counts may have changed since.
    pub(crate) fn open_search(&mut self) {
        self.read_search_page();
        self.searching.focus = Some((0, 0));
        self.explore_again();
    }

    /// The explorer asks for the values of its field with its filters.
    fn explore_again(&mut self) {
        let explorer = &self.searching.explorer;
        if !explorer.open || explorer.field.is_empty() {
            return;
        }
        let cmd = Cmd::Explore {
            field: explorer.field.clone(),
            filters: explorer.filters.clone(),
        };
        match self.try_send(cmd) {
            Ok(()) => self.searching.explorer.busy = true,
            Err(why) => self.searching.explorer.say(why, true),
        }
    }

    /// A field is chosen in the explorer, also the one that is shown: its filters go (FPT: "Re-select
    /// the metadata selector to remove filters").
    fn explore(&mut self, field: String) {
        let explorer = &mut self.searching.explorer;
        explorer.field = field;
        explorer.filters.clear();
        explorer.shown = None;
        explorer.asking_reset = false;
        self.explore_again();
    }

    /// The filter that is typed is applied to the values that are shown, also while they are still read:
    /// the answer for the filters before it is then not shown.
    fn filter_values(&mut self) {
        let explorer = &mut self.searching.explorer;
        let text = explorer.filter.trim().to_string();
        if explorer.field.is_empty() || text.is_empty() {
            return;
        }
        explorer.filters.push(text);
        explorer.filter.clear();
        self.explore_again();
    }

    /// What the worker found of the explorer's field. An answer for another field or other filters is
    /// not shown; a filter that cannot be understood is taken back.
    pub(crate) fn explored(&mut self, field: String, filters: Vec<String>, result: fasttagger_core::Result<Explored>) {
        let explorer = &mut self.searching.explorer;
        if field != explorer.field || filters != explorer.filters {
            return;
        }
        explorer.busy = false;
        match result {
            Ok(explored) => {
                if explorer.problem {
                    explorer.say("", false);
                }
                explorer.shown = Some(explored);
            }
            Err(e) => {
                if let Some(filter) = explorer.filters.pop() {
                    explorer.filter = filter;
                }
                explorer.say(e.message, true);
            }
        }
    }

    /// The explorer's Search: the photos that hold one of the values that are shown.
    fn search_values(&mut self) {
        let explorer = &self.searching.explorer;
        let values: Vec<String> = explorer
            .shown
            .iter()
            .flat_map(|shown| &shown.values)
            .map(|v| v.value.clone())
            .collect();
        if values.is_empty() || self.searching.busy {
            return;
        }
        let cmd = Cmd::FindValues {
            field: explorer.field.clone(),
            values,
        };
        match self.try_send(cmd) {
            Ok(()) => {
                self.searching.busy = true;
                self.searching.found.clear();
                self.searching.say("Searching…", false);
            }
            Err(why) => self.searching.say(why, true),
        }
    }

    /// The values that are shown go to the clipboard, a line each: the value, a tab, its photos.
    fn copy_values(&mut self) {
        let explorer = &mut self.searching.explorer;
        let values = explorer.shown.iter().flat_map(|shown| &shown.values);
        let text: String = values.map(|v| format!("{}\t{}\n", v.value, v.photos)).collect();
        let count = explorer.shown.as_ref().map_or(0, |shown| shown.values.len());
        self.ctx.copy_text(text);
        explorer.say(format!("{} copied.", values_text(count)), false);
    }

    /// Asks where the export goes.
    fn ask_csv_file(&mut self) {
        let post = self.post.clone();
        (self.pick_file)(
            FileRequest::ExportIndex,
            Box::new(move |choice| {
                if let Some(file) = choice {
                    post.send(Arrived::CsvFile(file));
                }
            }),
        );
    }

    /// The file of the export was chosen.
    pub(crate) fn csv_file_chosen(&mut self, file: PathBuf) {
        match self.try_send(Cmd::ExportCsv { file }) {
            Ok(()) => self.searching.explorer.say("Exporting the index…", false),
            Err(why) => self.searching.explorer.say(why, true),
        }
    }

    pub(crate) fn csv_exported(&mut self, result: fasttagger_core::Result<CsvReport>) {
        let note = match result {
            Ok(report) => (csv_note(&report), false),
            Err(e) => (format!("Nothing was exported: {}", e.message), true),
        };
        self.searching.explorer.say(note.0, note.1);
    }

    fn reset_views(&mut self) {
        self.searching.explorer.asking_reset = false;
        if let Err(why) = self.try_send(Cmd::ResetViews) {
            self.searching.explorer.say(why, true);
        }
    }

    pub(crate) fn views_reset(&mut self, result: fasttagger_core::Result<usize>) {
        match result {
            Ok(had) => {
                let note = format!("The view counts are 0 again. {} had views.", photos(had));
                self.searching.explorer.say(note, false);
                if self.searching.explorer.field == VIEWS {
                    self.explore_again();
                }
            }
            Err(e) => self.searching.explorer.say(e.message, true),
        }
    }

    /// The views of the found photos could not be counted: the page says so when it is open next.
    pub(crate) fn views_not_counted(&mut self, result: fasttagger_core::Result<()>) {
        if let Err(e) = result {
            self.searching
                .explorer
                .say(format!("The views were not counted: {}", e.message), true);
        }
    }

    /// Asks for what the page shows of the index and the kept searches.
    fn read_search_page(&mut self) {
        if let Err(why) = self.try_send(Cmd::SearchPage) {
            self.searching.problem = why;
        }
    }

    /// The fields, the settings or the kept searches may be other ones now.
    pub(crate) fn search_may_differ(&mut self) {
        if self.page == Page::Search {
            self.read_search_page();
        }
    }

    pub(crate) fn search_page_arrived(&mut self, result: fasttagger_core::Result<SearchPage>) {
        match result {
            Ok(page) => self.searching.arrived(page),
            Err(e) => self.searching.problem = e.message,
        }
    }

    fn run_search(&mut self) {
        let search = self.searching.search();
        if search.is_empty() {
            return self.searching.say("There is nothing to search for.", true);
        }
        if self.searching.busy {
            return;
        }
        match self.try_send(Cmd::Search { search }) {
            Ok(()) => {
                self.searching.busy = true;
                self.searching.found.clear();
                self.searching.say("Searching…", false);
            }
            Err(why) => self.searching.say(why, true),
        }
    }

    /// A search was made, or it was not.
    pub(crate) fn searched(&mut self, result: fasttagger_core::Result<SearchResult>) {
        let page = &mut self.searching;
        page.busy = false;
        match result {
            Ok(result) => {
                page.say(result_note(&result), false);
                page.found = result.photos.into_iter().map(PathBuf::from).collect();
            }
            Err(e) => {
                page.found.clear();
                page.say(e.message, true);
            }
        }
    }

    fn update_index(&mut self) {
        if let Err(why) = self.try_send(Cmd::UpdateIndex) {
            self.searching.update_note = why;
            self.searching.update_problem = true;
        }
    }

    /// What the update of the index reports. After it, the explorer shows what the index holds now.
    pub(crate) fn index_event(&mut self, event: UpdateEvent) {
        let page = &mut self.searching;
        page.updating = matches!(event, UpdateEvent::Progress(_));
        page.update_problem = matches!(event, UpdateEvent::Finished(Err(_)));
        if let Some(note) = event_note(&event) {
            page.update_note = note;
        }
        if matches!(event, UpdateEvent::Finished(_)) && self.page == Page::Search {
            self.explore_again();
        }
    }

    fn load_recent_search(&mut self, place: usize) {
        let recent = self.searching.page.as_ref().map(|page| &page.kept.recent);
        if let Some(search) = recent.and_then(|recent| recent.get(place)).cloned() {
            self.searching.load(&search);
        }
    }

    fn load_saved_search(&mut self, place: usize) {
        let saved = self.searching.page.as_ref().map(|page| &page.kept.saved);
        if let Some(saved) = saved.and_then(|saved| saved.get(place)).cloned() {
            self.searching.name = saved.name;
            self.searching.load(&saved.search);
        }
    }

    fn save_search(&mut self) {
        let cmd = Cmd::SaveSearch {
            name: self.searching.name.clone(),
            search: self.searching.search(),
        };
        if let Err(why) = self.try_send(cmd) {
            self.searching.say(why, true);
        }
    }

    fn delete_saved_search(&mut self) {
        if let Some(name) = self.searching.saved_by_name()
            && let Err(why) = self.try_send(Cmd::DeleteSearch { name })
        {
            self.searching.say(why, true);
        }
    }

    /// A search was saved or deleted, or it was not.
    pub(crate) fn searches_kept(&mut self, result: fasttagger_core::Result<String>) {
        match result {
            Ok(done) => self.searching.say(done, false),
            Err(e) => self.searching.say(e.message, true),
        }
    }

    /// FastPhotoTagger's search file was chosen.
    pub(crate) fn search_file_chosen(&mut self, file: PathBuf) {
        if let Err(why) = self.try_send(Cmd::OpenSearchFile { file }) {
            self.searching.say(why, true);
        }
    }

    /// The search of a file is shown in the rows.
    pub(crate) fn search_loaded(&mut self, result: fasttagger_core::Result<(Search, Vec<String>)>) {
        let page = &mut self.searching;
        match result {
            Ok((search, unknown)) => {
                page.load(&search);
                if !unknown.is_empty() {
                    let note = format!(
                        "Not all of the file can be searched: it searches for {}, which no field of this \
                         installation shows.",
                        unknown.join(", ")
                    );
                    page.say(note, true);
                }
            }
            Err(e) => page.say(e.message, true),
        }
    }

    // ---------------------------------------------------------------------------------------------
    // How it is drawn

    pub(crate) fn search_page(&mut self, ui: &mut Ui) {
        let c = colors(ui);
        let mut acts = Vec::new();
        let page = &mut self.searching;
        let back = head(ui, "Search Metadata", |ui| {
            if theme::button(ui, "Search Folders…", true)
                .on_hover_text("The folders that the index holds. They are in the Settings.")
                .clicked()
            {
                acts.push(Act::Folders);
            }
            if page.updating {
                let stop = theme::button(ui, "Stop", true).on_hover_text("What was read is kept.");
                if stop.accessible_name("Stop the update of the index").clicked() {
                    acts.push(Act::Stop);
                }
                ui.spinner();
            } else if theme::button(ui, "Update Index", true)
                .on_hover_text("Reads the photos that are new or have changed. Nothing is written into them.")
                .clicked()
            {
                acts.push(Act::Update);
            }
            let ink = if page.problem.is_empty() { c.quiet } else { c.problem };
            let note = page.index_note();
            theme::elided(ui, RichText::new(&note).color(ink)).on_hover_text(note);
        });
        if back {
            acts.push(Act::Back);
        }
        if !page.update_note.is_empty() {
            let ink = if page.update_problem { c.problem } else { c.quiet };
            ui.add(egui::Label::new(RichText::new(&page.update_note).color(ink)).wrap());
            ui.add_space(6.0);
        }
        if page.page.is_some() {
            page.kept_searches(ui, &mut acts);
            ui.add_space(6.0);
            theme::rule(ui);
            ui.add_space(8.0);
            // What was found stays below the rows, however many of them there are.
            egui::Panel::bottom("search result")
                .frame(Frame::new().inner_margin(Margin::symmetric(0, 8)))
                .show_separator_line(false)
                .show(ui, |ui| page.result(ui, &mut acts));
            // FPT's explorer is at the bottom of its Search window too, above what was found.
            egui::Panel::bottom("metadata explorer")
                .frame(Frame::new().inner_margin(Margin::symmetric(0, 6)))
                .show_separator_line(false)
                .show(ui, |ui| page.explorer(ui, &mut acts));
            egui::CentralPanel::default().frame(Frame::new()).show(ui, |ui| {
                ScrollArea::vertical()
                    .id_salt("search terms")
                    .auto_shrink(false)
                    .show(ui, |ui| {
                        // The scroll bar is beside the rows and not on them.
                        ui.set_max_width(ui.available_width() - 14.0);
                        page.terms_of_rows(ui, &mut acts);
                    });
            });
        }
        for act in acts {
            match act {
                Act::Back => self.open_page(Page::Browse),
                Act::Search => self.run_search(),
                Act::View => self.open_photos(self.searching.found.clone()),
                Act::Update => self.update_index(),
                Act::Stop => self.worker.stop_index(),
                Act::Folders => self.open_search_folders(),
                Act::Recent(place) => self.load_recent_search(place),
                Act::Saved(place) => self.load_saved_search(place),
                Act::Save => self.save_search(),
                Act::Delete => self.delete_saved_search(),
                Act::OpenFile => self.ask_search_file(),
                Act::AddTerm => {
                    let page = &mut self.searching;
                    page.draft.add_term(&page.rows);
                    page.focus = Some((page.draft.terms.len() - 1, 0));
                }
                Act::RemoveTerm(at) => {
                    let page = &mut self.searching;
                    page.draft.remove_term(at, &page.rows);
                    page.rows_changed();
                    page.focus_add = true;
                }
                Act::Clear => {
                    let page = &mut self.searching;
                    page.draft = Draft::new(&page.rows);
                    page.name.clear();
                    page.found.clear();
                    page.say("", false);
                    page.rows_changed();
                    page.focus = Some((0, 0));
                }
                Act::Explorer => {
                    let explorer = &mut self.searching.explorer;
                    explorer.open = !explorer.open;
                    explorer.asking_reset = false;
                    if explorer.open && explorer.field.is_empty() {
                        // The first field, as FPT's selector has it, so that something is shown at once.
                        let first = self.searching.explorer_fields().into_iter().next();
                        if let Some((id, _)) = first {
                            self.explore(id);
                        }
                    } else {
                        self.explore_again();
                    }
                }
                Act::Explore(field) => self.explore(field),
                Act::Filter => self.filter_values(),
                Act::ClearFilters => {
                    let field = self.searching.explorer.field.clone();
                    self.explore(field);
                }
                Act::SearchValues => self.search_values(),
                Act::CopyValues => self.copy_values(),
                Act::ExportCsv => self.ask_csv_file(),
                Act::ResetViews => self.reset_views(),
            }
        }
    }
}

impl Searching {
    /// The searches that were made lately, and those that were saved.
    fn kept_searches(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let (recent, saved) = (self.recent(), self.saved());
        let known = self.saved_by_name();
        ui.horizontal(|ui| {
            let place = chosen(ui, "Recent searches", "Recent searches", &recent, 200.0);
            acts.extend(place.map(Act::Recent));
            let shown = known.as_deref().unwrap_or("Saved searches");
            let place = chosen(ui, "Saved searches", shown, &saved, 160.0);
            acts.extend(place.map(Act::Saved));
            let name = TextEdit::singleline(&mut self.name)
                .id(Id::unique("search name"))
                .hint_text("Name of the search")
                .margin(Margin::symmetric(8, 6))
                .desired_width(150.0);
            ui.add(name).accessible_name("Name of the search");
            if theme::button(ui, "Save Search", !self.name.trim().is_empty()).clicked() {
                acts.push(Act::Save);
            }
            let delete = theme::icon_button(ui, Icon::Close, "Delete the saved search", known.is_some());
            if delete.clicked() {
                acts.push(Act::Delete);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if theme::button(ui, "Open a File…", true)
                    .on_hover_text("A search that FastPhotoTagger saved")
                    .clicked()
                {
                    acts.push(Act::OpenFile);
                }
            });
        });
    }

    fn terms_of_rows(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let c = colors(ui);
        let several = self.draft.terms.len() > 1;
        ui.add(egui::Label::new(RichText::new(GRAMMAR).size(SMALL).color(c.quiet)).wrap());
        ui.add_space(8.0);
        let label_width = 190.0;
        for (number, term) in self.draft.terms.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                ui.set_min_height(30.0);
                if number == 0 {
                    ui.label(theme::strong("Find photos with", theme::BODY));
                } else {
                    let combo = egui::ComboBox::from_id_salt(("search join", number, self.generation))
                        .width(80.0)
                        .selected_text(if term.or { "OR" } else { "AND" })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut term.or, false, "AND");
                            ui.selectable_value(&mut term.or, true, "OR");
                        });
                    combo
                        .response
                        .accessible_name(format!("How term {} is joined to the one before it", number + 1));
                }
                if several {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let name = format!("Remove search term {}", number + 1);
                        if theme::icon_button(ui, Icon::Close, &name, true).clicked() {
                            acts.push(Act::RemoveTerm(number));
                        }
                    });
                }
            });
            for (place, (id, text)) in term.texts.iter_mut().enumerate() {
                let Some((_, label)) = self.rows.iter().find(|(row, _)| row == id) else {
                    continue;
                };
                ui.horizontal(|ui| {
                    let size = vec2(label_width, 30.0);
                    ui.allocate_ui_with_layout(size, Layout::left_to_right(Align::Center), |ui| {
                        ui.set_min_width(label_width);
                        let ink = if text.trim().is_empty() { c.quiet } else { c.text };
                        theme::elided(ui, RichText::new(label).color(ink));
                    });
                    let edit = TextEdit::singleline(text)
                        .id(Id::unique("search row").with((number, id.as_str(), self.generation)))
                        .margin(Margin::symmetric(8, 6))
                        .desired_width(ui.available_width() - 16.0);
                    // The panel behind the page has an entry for the same fields.
                    let name = if several {
                        format!("Search {label} in term {}", number + 1)
                    } else {
                        format!("Search {label}")
                    };
                    let entry = ui.add(edit).accessible_name(name);
                    if entry.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter)) {
                        acts.push(Act::Search);
                        // One may go on typing.
                        entry.request_focus();
                    }
                    if self.focus == Some((number, place)) {
                        self.focus = None;
                        entry.request_focus();
                        entry.scroll_to_me(None);
                    }
                    if entry.gained_focus() {
                        entry.scroll_to_me(None);
                    }
                });
            }
            ui.add_space(8.0);
        }
        ui.horizontal(|ui| {
            let add = theme::button(ui, "Add a Term", true);
            if std::mem::take(&mut self.focus_add) {
                add.request_focus();
            }
            if add.clicked() {
                acts.push(Act::AddTerm);
            }
            if theme::button(ui, "Clear", true).clicked() {
                acts.push(Act::Clear);
            }
        });
    }

    /// What was found, and the way to it.
    fn result(&self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let c = colors(ui);
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if theme::button(ui, "View the Photos", !self.found.is_empty()).clicked() {
                    acts.push(Act::View);
                }
                if theme::primary(ui, "Search", !self.busy).clicked() {
                    acts.push(Act::Search);
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let ink = if self.note_problem { c.problem } else { c.text };
                    ui.add(egui::Label::new(RichText::new(&self.note).color(ink)).wrap());
                });
            });
        });
    }
}

impl Explorer {
    fn say(&mut self, note: impl Into<String>, problem: bool) {
        self.note = note.into();
        self.problem = problem;
    }
}

/// The height of a line of values in the explorer, and how many lines it shows.
const VALUE_ROW: f32 = 22.0;
const VALUE_ROWS: f32 = 9.0;

impl Searching {
    /// The Metadata Explorer: a button opens it; then its field, its filter, its values and what is
    /// done with them.
    fn explorer(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let c = colors(ui);
        let fields = self.explorer_fields();
        let summary = self.explorer_summary();
        let searching = self.busy;
        let explorer = &mut self.explorer;
        theme::rule(ui);
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let toggle = if explorer.open {
                "Hide the Metadata Explorer"
            } else {
                "Metadata Explorer"
            };
            if theme::button(ui, toggle, true)
                .on_hover_text("The values of a field in the index, each with the number of its photos")
                .clicked()
            {
                acts.push(Act::Explorer);
            }
            if !explorer.open {
                return;
            }
            let shown = fields
                .iter()
                .find(|(id, _)| *id == explorer.field)
                .map_or("Choose a field", |(_, label)| label.as_str());
            let combo = egui::ComboBox::from_id_salt("explorer field")
                .width(170.0)
                // Every field, and the view counts after them, without a scroll bar where the window has room.
                .height(480.0)
                .truncate()
                .selected_text(shown)
                .show_ui(ui, |ui| {
                    for (id, label) in &fields {
                        // The field that is shown, chosen again, loses its filters.
                        if ui.selectable_label(*id == explorer.field, label.as_str()).clicked() {
                            acts.push(Act::Explore(id.clone()));
                        }
                    }
                });
            combo.response.accessible_name("Field to explore");
            let filter = TextEdit::singleline(&mut explorer.filter)
                .id(Id::unique("explorer filter"))
                .hint_text("Filter, as a search row")
                .margin(Margin::symmetric(8, 6))
                .desired_width(200.0);
            let entry = ui.add(filter).accessible_name("Filter the values");
            if entry.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter)) {
                acts.push(Act::Filter);
                entry.request_focus();
            }
            let can_filter = !explorer.filter.trim().is_empty() && !explorer.field.is_empty();
            if theme::button(ui, "Filter", can_filter)
                .on_hover_text("Keeps the values that match, out of those that are shown")
                .clicked()
            {
                acts.push(Act::Filter);
            }
            if theme::button(ui, "Clear Filters", !explorer.filters.is_empty()).clicked() {
                acts.push(Act::ClearFilters);
            }
        });
        if !explorer.open {
            return;
        }
        let values = explorer.shown.as_ref().map_or(&[][..], |shown| shown.values.as_slice());
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if theme::button(ui, "Reset View Counts…", true)
                    .on_hover_text("Sets the view counts of all photos back to 0. No photo is changed.")
                    .clicked()
                {
                    explorer.asking_reset = true;
                }
                if theme::button(ui, "Export CSV…", true)
                    .on_hover_text("Writes every photo of the index with its fields and view count into a file, with tabs between the columns")
                    .clicked()
                {
                    acts.push(Act::ExportCsv);
                }
                if theme::button(ui, "Copy Values", !values.is_empty()).clicked() {
                    acts.push(Act::CopyValues);
                }
                if theme::button(ui, "Search These Values", !values.is_empty() && !searching)
                    .on_hover_text("Finds the photos that hold one of the values that are shown")
                    .clicked()
                {
                    acts.push(Act::SearchValues);
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    theme::elided(ui, RichText::new(&summary).color(c.quiet)).on_hover_text(&summary);
                });
            });
        });
        if explorer.asking_reset {
            ui.horizontal(|ui| {
                ui.label("Set the view counts of all photos back to 0?");
                if theme::primary(ui, "Set to 0", true).clicked() {
                    acts.push(Act::ResetViews);
                }
                if theme::button(ui, "Cancel", true).clicked() {
                    explorer.asking_reset = false;
                }
            });
        }
        if !explorer.note.is_empty() {
            let ink = if explorer.problem { c.problem } else { c.text };
            ui.add(egui::Label::new(RichText::new(&explorer.note).color(ink)).wrap());
        }
        ui.add_space(4.0);
        Frame::new()
            .stroke(egui::Stroke::new(1.0, c.line))
            .inner_margin(Margin::symmetric(8, 4))
            .show(ui, |ui| {
                ui.set_min_height(VALUE_ROW * VALUE_ROWS);
                if values.is_empty() {
                    let what = if explorer.busy {
                        "Reading the values…"
                    } else {
                        "No values."
                    };
                    ui.label(RichText::new(what).color(c.quiet));
                    return;
                }
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Value").size(SMALL).color(c.quiet));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.add_space(8.0);
                        ui.label(RichText::new("Photos").size(SMALL).color(c.quiet));
                    });
                });
                ScrollArea::vertical()
                    .id_salt("explored values")
                    .max_height(VALUE_ROW * VALUE_ROWS)
                    .auto_shrink([false, true])
                    .show_rows(ui, VALUE_ROW, values.len(), |ui, lines| {
                        for counted in &values[lines] {
                            ui.horizontal(|ui| {
                                ui.set_height(VALUE_ROW);
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.add_space(8.0);
                                    ui.label(RichText::new(counted.photos.to_string()).color(c.quiet));
                                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                        theme::elided(ui, counted.value.as_str()).on_hover_text(&counted.value);
                                    });
                                });
                            });
                        }
                    });
            });
    }
}

/// The name of the view counts in the explorer's list of fields.
pub const VIEWS_LABEL: &str = "View count (FPTVIEWS)";

/// "1 value", "3 values".
fn values_text(count: usize) -> String {
    if count == 1 {
        "1 value".to_string()
    } else {
        format!("{count} values")
    }
}

/// What the explorer says of what it shows.
fn explored_note(explored: &Explored, filters: &[String]) -> String {
    let mut note = if filters.is_empty() {
        format!("{} in {}.", values_text(explored.all), photos(explored.searched))
    } else {
        let quoted: Vec<String> = filters.iter().map(|filter| format!("\"{filter}\"")).collect();
        format!(
            "{} of {} in {}, filtered by {}.",
            values_text(explored.values.len()),
            explored.all,
            photos(explored.searched),
            quoted.join(", then ")
        )
    };
    if explored.unknown > 0 {
        note.push_str(&format!(
            " {} a value that FastTagger cannot read, and {} not counted.",
            match explored.unknown {
                1 => "1 photo holds".to_string(),
                n => format!("{n} photos hold"),
            },
            if explored.unknown == 1 { "is" } else { "are" }
        ));
    }
    if explored.unreadable > 0 {
        note.push_str(&format!(
            " {} of the index could not be read.",
            photos(explored.unreadable)
        ));
    }
    note
}

/// What an export wrote.
fn csv_note(report: &CsvReport) -> String {
    let mut note = format!(
        "{} exported to {}.",
        photos(report.photos),
        report.file.to_string_lossy()
    );
    if report.unreadable > 0 {
        note.push_str(&format!(
            " {} could not be read: their fields are empty, and the column \"Not read\" says why.",
            photos(report.unreadable)
        ));
    }
    note
}

/// A list that a search is chosen from. The place of the one that was chosen.
fn chosen(ui: &mut Ui, name: &str, shown: &str, lines: &[String], width: f32) -> Option<usize> {
    let mut place = None;
    let combo = egui::ComboBox::from_id_salt(name)
        .width(width)
        .truncate()
        .selected_text(shown)
        .show_ui(ui, |ui| {
            if lines.is_empty() {
                ui.label(RichText::new("There is none yet.").color(colors(ui).quiet));
            }
            for (at, line) in lines.iter().enumerate() {
                if ui.selectable_label(false, line.as_str()).clicked() {
                    place = Some(at);
                }
            }
        });
    combo.response.accessible_name(name);
    place
}
