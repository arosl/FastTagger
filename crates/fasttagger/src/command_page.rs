//! The Command Builder (Ctrl-E; SPEC.md §3.4): the commands of FPT's ExifTool
//! Command Builder that the users used, as forms. They act on the photos that were selected when the
//! page was opened. Keywords that they produce are staged, as ticks in the keyword panel are, and are
//! written by Write Changed Metadata; the other operations write no photo. There is no command line.
//!
//! The worker does the work ([`Order`], [`carry_out`]); nothing here reads a file or waits.

use crate::app::{App, Arrived, FileRequest, Page};
use crate::importing::tick;
use crate::pages::head;
use crate::text::{file_name, photos};
use crate::theme::{self, BODY, SMALL, colors};
use crate::worker::Cmd;
use eframe::egui::{self, Align, Label, Layout, RichText, ScrollArea, Ui};
use fasttagger_core::engine::Engine;
use fasttagger_core::files::{FileDone, FilesReport};
use fasttagger_core::model::Reason;
use fasttagger_core::named::{
    ColumnUse, Copying, CsvImport, Delimiter, ExportReport, NewName, Reference, RenameLine, StagedEach, Validation,
    Verdict,
};
use fasttagger_core::{Error, Result};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

/// The operations of the page, in the order of FPT's examples.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Operation {
    #[default]
    CopyKeywords,
    Export,
    Import,
    Rename,
    Validate,
}

impl Operation {
    pub const ALL: [Operation; 5] = [
        Operation::CopyKeywords,
        Operation::Export,
        Operation::Import,
        Operation::Rename,
        Operation::Validate,
    ];

    /// Its name on the page.
    pub fn name(self) -> &'static str {
        match self {
            Operation::CopyKeywords => "Copy keywords from a photo",
            Operation::Export => "Export to CSV",
            Operation::Import => "Import keywords from CSV",
            Operation::Rename => "Rename by date taken",
            Operation::Validate => "Validate",
        }
    }

    fn about(self) -> &'static str {
        match self {
            Operation::CopyKeywords => {
                "The keywords of a reference photo go to each selected photo, as pending changes. A field in \
                 which the reference holds no keywords is left as it is."
            }
            Operation::Export => {
                "A row for each selected photo with what its file holds now: pending changes are not in it. The \
                 first column, SourceFile, is the photo's full path, and a list has semicolons between its items."
            }
            Operation::Import => {
                "The rows name photos by their full path in the column SourceFile, as an export writes it. A \
                 keyword column gives its field these keywords, separated by semicolons. An empty cell changes \
                 nothing, and '' removes the keywords. Other columns are not imported: only keywords are edited. \
                 What the file asks becomes pending changes."
            }
            Operation::Rename => {
                "FastTagger names each photo by the date it was taken, for example 20190623_152738.jpg. Where a \
                 file has that name already, it adds -1, -2 and so on. The extension stays, nothing is \
                 overwritten, and what FastTagger keeps of a photo moves with it."
            }
            Operation::Validate => {
                "FastTagger reads each photo to its end. It shows whether it reads the photo whole, and whether \
                 its keywords can be edited and why not. It also shows what a keyword edit would put at risk. \
                 Nothing is written."
            }
        }
    }
}

/// A field of the settings, for the boxes of the export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldChoice {
    pub field_id: String,
    pub label: String,
    pub ticked: bool,
}

/// What the page asks of the worker.
#[derive(Debug)]
pub enum Order {
    /// The fields of the settings.
    Fields,
    /// The keyword fields of a reference photo.
    Reference {
        photo: PathBuf,
    },
    CopyKeywords {
        reference: Box<Reference>,
        field_ids: Vec<String>,
        copying: Copying,
        photos: Vec<PathBuf>,
    },
    Export {
        photos: Vec<PathBuf>,
        field_ids: Vec<String>,
        delimiter: Delimiter,
        file: PathBuf,
    },
    /// Read a CSV file for the photos. Nothing is staged.
    ReadImport {
        file: PathBuf,
        photos: Vec<PathBuf>,
    },
    StageImport {
        import: Box<CsvImport>,
    },
    /// The new names of the photos. Nothing is renamed.
    PlanNames {
        photos: Vec<PathBuf>,
    },
    Rename {
        lines: Vec<RenameLine>,
    },
    Validate {
        photos: Vec<PathBuf>,
    },
}

impl Order {
    /// It may change what is pending or where photos are: the indicators are sent after it.
    pub fn changes(&self) -> bool {
        matches!(
            self,
            Order::CopyKeywords { .. } | Order::StageImport { .. } | Order::Rename { .. }
        )
    }

    /// It goes through photos one after the other, and may be stopped between them.
    fn photo_count(&self) -> usize {
        match self {
            Order::Export { photos, .. } | Order::PlanNames { photos } | Order::Validate { photos } => photos.len(),
            Order::Rename { lines } => lines.len(),
            _ => 0,
        }
    }
}

/// What the worker answers.
#[derive(Debug)]
pub enum Answer {
    /// So many photos of the running order are done.
    Progress {
        done: usize,
        total: usize,
    },
    Fields(Vec<FieldChoice>),
    Reference(Result<Reference>),
    Staged(Result<StagedEach>),
    /// `None`: it was stopped, and no file was written.
    Exported(Result<Option<ExportReport>>),
    Import(Result<CsvImport>),
    Names(Result<Option<Vec<RenameLine>>>),
    Renamed(Result<FilesReport>),
    Validated(Result<Option<Vec<Validation>>>),
}

/// How often the progress of an order is told, in photos.
const TELL_EVERY: usize = 50;

/// Carries out an order on the worker's thread: one call of a core function. `cancel` stops one that
/// goes through photos, between two of them; `tell` gets its progress.
pub fn carry_out(engine: &Engine, order: Order, cancel: &AtomicBool, tell: &dyn Fn(Answer)) -> Answer {
    let total = order.photo_count();
    let stop = || cancel.load(Ordering::SeqCst);
    let mut progress = |done: usize| {
        if done.is_multiple_of(TELL_EVERY) && done < total {
            tell(Answer::Progress { done, total });
        }
    };
    match order {
        Order::Fields => {
            let fields = engine.fields().iter().map(|field| FieldChoice {
                field_id: field.id.clone(),
                label: field.label.clone(),
                ticked: true,
            });
            Answer::Fields(fields.collect())
        }
        Order::Reference { photo } => Answer::Reference(engine.reference(&photo)),
        Order::CopyKeywords {
            reference,
            field_ids,
            copying,
            photos,
        } => Answer::Staged(engine.copy_keywords(&reference, &field_ids, copying, &photos)),
        Order::Export {
            photos,
            field_ids,
            delimiter,
            file,
        } => Answer::Exported(engine.export_csv(&photos, &field_ids, delimiter, &file, &stop, &mut progress)),
        Order::ReadImport { file, photos } => Answer::Import(engine.csv_import(&file, &photos)),
        Order::StageImport { import } => Answer::Staged(engine.stage_csv(&import)),
        Order::PlanNames { photos } => Answer::Names(engine.rename_plan(&photos, &stop, &mut progress)),
        Order::Rename { lines } => Answer::Renamed(engine.rename_by_date(&lines, cancel, &mut progress)),
        Order::Validate { photos } => Answer::Validated(engine.validate(&photos, &stop, &mut progress)),
    }
}

/// The Command Builder's state.
#[derive(Default)]
pub struct CommandPage {
    /// The photos that the operations act on: those that were selected when the page was opened, under
    /// their present names.
    photos: Vec<PathBuf>,
    chosen: Operation,
    fields: Vec<FieldChoice>,
    /// The number of the latest order. An answer to an older one is dropped.
    generation: u64,
    /// What the running order does, as a sentence, while one runs.
    busy: Option<String>,
    progress: String,
    /// What the last order of the operation that is shown did, or why it did nothing.
    notes: HashMap<OperationKey, (String, bool)>,
    reference: Option<Reference>,
    /// The fields of the reference that are ticked, by ID.
    copy_fields: Vec<String>,
    copying: Copying,
    delimiter: Delimiter,
    import: Option<CsvImport>,
    /// What the import's rows are, as lines.
    import_lines: Vec<String>,
    renames: Option<Vec<RenameLine>>,
    rename_lines: Vec<String>,
    validations: Option<Vec<Validation>>,
    validation_lines: Vec<String>,
}

type OperationKey = u8;

fn key(operation: Operation) -> OperationKey {
    operation as OperationKey
}

impl CommandPage {
    /// The photos that the operations act on.
    pub fn photos(&self) -> &[PathBuf] {
        &self.photos
    }

    pub fn chosen(&self) -> Operation {
        self.chosen
    }

    /// The fields of the settings, with whether the export has each.
    pub fn fields(&self) -> &[FieldChoice] {
        &self.fields
    }

    /// An order runs.
    pub fn is_busy(&self) -> bool {
        self.busy.is_some()
    }

    /// What the last order of this operation did, or why it did nothing.
    pub fn note(&self, operation: Operation) -> &str {
        self.notes.get(&key(operation)).map_or("", |(note, _)| note.as_str())
    }

    pub fn reference(&self) -> Option<&Reference> {
        self.reference.as_ref()
    }

    pub fn import(&self) -> Option<&CsvImport> {
        self.import.as_ref()
    }

    pub fn renames(&self) -> Option<&[RenameLine]> {
        self.renames.as_deref()
    }

    pub fn validations(&self) -> Option<&[Validation]> {
        self.validations.as_deref()
    }

    /// The lines that the list of the operation that is shown has.
    pub fn lines(&self) -> &[String] {
        match self.chosen {
            Operation::Import => &self.import_lines,
            Operation::Rename => &self.rename_lines,
            Operation::Validate => &self.validation_lines,
            Operation::CopyKeywords | Operation::Export => &[],
        }
    }

    fn say(&mut self, operation: Operation, note: impl Into<String>, problem: bool) {
        self.notes.insert(key(operation), (note.into(), problem));
    }

    /// The photos are under other names now.
    fn renamed(&mut self, report: &FilesReport) {
        let moved: HashMap<&str, &str> = report
            .files
            .iter()
            .filter_map(|(from, done)| match done {
                FileDone::At { path, .. } => Some((from.as_str(), path.as_str())),
                _ => None,
            })
            .collect();
        for photo in &mut self.photos {
            if let Some(to) = moved.get(photo.to_string_lossy().as_ref()) {
                *photo = PathBuf::from(to);
            }
        }
    }
}

/// What the user did on the page, once it is drawn.
enum Act {
    Back,
    Stop,
    Choose(Operation),
    PickReference,
    StageCopy,
    PickExport,
    PickImport,
    StageImport,
    PlanNames,
    Rename,
    Validate,
}

const ROW: f32 = 22.0;

impl App {
    /// The Command Builder, for the tests.
    pub fn commands(&self) -> &CommandPage {
        &self.commands
    }

    /// Photos are selected, and the page can be opened on them.
    pub(crate) fn can_command(&self) -> bool {
        self.page == Page::Browse && !self.selection().is_empty()
    }

    pub(crate) fn open_commands(&mut self) {
        let photos: Vec<PathBuf> = self
            .selection()
            .into_iter()
            .filter_map(|index| self.entries().get(index).map(|entry| entry.path.clone()))
            .collect();
        let old = std::mem::take(&mut self.commands);
        self.commands = CommandPage {
            photos,
            chosen: old.chosen,
            generation: old.generation,
            copying: old.copying,
            delimiter: old.delimiter,
            ..CommandPage::default()
        };
        self.order(Order::Fields, None);
        if self.commands.chosen == Operation::Rename {
            self.plan_names();
        }
    }

    /// Sends an order; `busy` says what it does while it runs.
    fn order(&mut self, order: Order, busy: Option<&str>) {
        self.commands.generation += 1;
        let generation = self.commands.generation;
        match self.try_send(Cmd::Named { generation, order }) {
            Ok(()) => {
                self.commands.busy = busy.map(str::to_string);
                self.commands.progress.clear();
            }
            Err(why) => {
                let chosen = self.commands.chosen;
                self.commands.say(chosen, format!("Nothing was done: {why}"), true);
            }
        }
    }

    /// A file that a dialog of the page answered with.
    pub(crate) fn command_file_chosen(&mut self, request: FileRequest, file: PathBuf) {
        if self.page != Page::Commands || self.commands.is_busy() {
            return;
        }
        let photos = self.commands.photos.clone();
        match request {
            FileRequest::ReferencePhoto => self.order(Order::Reference { photo: file }, Some("Reading the photo…")),
            FileRequest::ExportCsv => {
                let field_ids = self
                    .commands
                    .fields
                    .iter()
                    .filter(|field| field.ticked)
                    .map(|field| field.field_id.clone())
                    .collect();
                let delimiter = self.commands.delimiter;
                let order = Order::Export {
                    photos,
                    field_ids,
                    delimiter,
                    file,
                };
                self.order(order, Some("Exporting…"));
            }
            FileRequest::ImportCsv => self.order(Order::ReadImport { file, photos }, Some("Reading the file…")),
            _ => {}
        }
    }

    fn pick(&mut self, request: FileRequest) {
        let post = self.post.clone();
        (self.pick_file)(
            request,
            Box::new(move |choice| {
                if let Some(file) = choice {
                    post.send(Arrived::CommandFile { request, file });
                }
            }),
        );
    }

    fn plan_names(&mut self) {
        self.commands.renames = None;
        self.commands.rename_lines.clear();
        let photos = self.commands.photos.clone();
        self.order(Order::PlanNames { photos }, Some("Reading the dates…"));
    }

    /// The answer of the worker to an order of the page.
    pub(crate) fn command_answered(&mut self, generation: u64, answer: Answer) {
        let page = &mut self.commands;
        // The fields are what they are, whatever was asked after them.
        if let Answer::Fields(fields) = answer {
            page.fields = fields;
            return;
        }
        if generation != page.generation {
            return;
        }
        if let Answer::Progress { done, total } = answer {
            page.progress = format!("{done} of {total}");
            return;
        }
        page.busy = None;
        page.progress.clear();
        match answer {
            Answer::Progress { .. } | Answer::Fields(_) => {}
            Answer::Reference(read) => match read {
                Ok(reference) => {
                    page.copy_fields = reference
                        .fields
                        .iter()
                        .filter(|field| field.why_not.is_none())
                        .map(|field| field.field_id.clone())
                        .collect();
                    page.notes.remove(&key(Operation::CopyKeywords));
                    page.reference = Some(reference);
                }
                Err(e) => {
                    page.reference = None;
                    page.say(
                        Operation::CopyKeywords,
                        format!("The photo cannot be read: {}", e.message),
                        true,
                    );
                }
            },
            Answer::Staged(staged) => {
                let operation = match page.chosen {
                    Operation::Import => Operation::Import,
                    _ => Operation::CopyKeywords,
                };
                let (note, problem) = match &staged {
                    Ok(staged) => (staged_summary(staged), !staged.not_staged().is_empty()),
                    Err(e) => (format!("Nothing was staged: {}", e.message), true),
                };
                page.say(operation, note, problem);
                if operation == Operation::Import && staged.is_ok() {
                    page.import = None;
                    page.import_lines.clear();
                }
            }
            Answer::Exported(exported) => {
                let (note, problem) = match &exported {
                    Ok(Some(report)) => (export_summary(report), !report.not_read.is_empty()),
                    Ok(None) => ("Stopped: no file was written.".to_string(), false),
                    Err(e) => (format!("Nothing was exported: {}", e.message), true),
                };
                page.say(Operation::Export, note, problem);
            }
            Answer::Import(read) => match read {
                Ok(import) => {
                    page.import_lines = import_lines(&import);
                    page.say(Operation::Import, import_summary(&import), import.photos.is_empty());
                    page.import = Some(import);
                }
                Err(e) => {
                    page.import = None;
                    page.import_lines.clear();
                    page.say(
                        Operation::Import,
                        format!("The file cannot be used: {}", e.message),
                        true,
                    );
                }
            },
            Answer::Names(planned) => match planned {
                Ok(Some(lines)) => {
                    page.rename_lines = lines.iter().map(rename_line).collect();
                    let note = rename_plan_summary(&lines);
                    page.say(Operation::Rename, note, false);
                    page.renames = Some(lines);
                }
                Ok(None) => page.say(Operation::Rename, "Stopped.", false),
                Err(e) => page.say(
                    Operation::Rename,
                    format!("The dates cannot be read: {}", e.message),
                    true,
                ),
            },
            Answer::Renamed(renamed) => match &renamed {
                Ok(report) => {
                    page.renamed(report);
                    // The list says what became of each photo; the names are read again on request.
                    page.renames = None;
                    page.rename_lines = renamed_lines(report);
                    let problem = report
                        .files
                        .iter()
                        .any(|(_, done)| !matches!(done, FileDone::At { .. }));
                    page.say(Operation::Rename, renamed_summary(report), problem);
                }
                Err(e) => page.say(Operation::Rename, format!("Nothing was renamed: {}", e.message), true),
            },
            Answer::Validated(found) => match found {
                Ok(Some(found)) => {
                    page.validation_lines = found.iter().map(validation_line).collect();
                    page.say(Operation::Validate, validation_summary(&found), false);
                    page.validations = Some(found);
                }
                Ok(None) => page.say(Operation::Validate, "Stopped.", false),
                Err(e) => page.say(
                    Operation::Validate,
                    format!("The photos were not checked: {}", e.message),
                    true,
                ),
            },
        }
    }

    pub(crate) fn command_page(&mut self, ui: &mut Ui) {
        let free = !self.writing;
        let acts = self.commands.draw(ui, free);
        for act in acts {
            match act {
                Act::Back => self.open_page(Page::Browse),
                Act::Stop => self.worker.cancel(),
                Act::Choose(operation) => {
                    self.commands.chosen = operation;
                    if operation == Operation::Rename && self.commands.renames.is_none() && !self.commands.is_busy() {
                        self.plan_names();
                    }
                }
                Act::PickReference => self.pick(FileRequest::ReferencePhoto),
                Act::PickExport => self.pick(FileRequest::ExportCsv),
                Act::PickImport => self.pick(FileRequest::ImportCsv),
                Act::StageCopy => {
                    let page = &self.commands;
                    if let Some(reference) = &page.reference {
                        let order = Order::CopyKeywords {
                            reference: Box::new(reference.clone()),
                            field_ids: page.copy_fields.clone(),
                            copying: page.copying,
                            photos: page.photos.clone(),
                        };
                        self.order(order, Some("Staging…"));
                    }
                }
                Act::StageImport => {
                    if let Some(import) = &self.commands.import {
                        let order = Order::StageImport {
                            import: Box::new(import.clone()),
                        };
                        self.order(order, Some("Staging…"));
                    }
                }
                Act::PlanNames => self.plan_names(),
                Act::Rename => {
                    if let Some(lines) = self.commands.renames.clone() {
                        self.order(Order::Rename { lines }, Some("Renaming…"));
                    }
                }
                Act::Validate => {
                    self.commands.validations = None;
                    self.commands.validation_lines.clear();
                    let photos = self.commands.photos.clone();
                    self.order(Order::Validate { photos }, Some("Checking…"));
                }
            }
        }
    }
}

impl CommandPage {
    fn draw(&mut self, ui: &mut Ui, free: bool) -> Vec<Act> {
        let c = colors(ui);
        let mut acts = Vec::new();
        let busy = self.busy.clone();
        let stoppable =
            busy.is_some() && matches!(self.chosen, Operation::Export | Operation::Rename | Operation::Validate);
        if head(ui, "Command Builder", |ui| {
            if stoppable && theme::button(ui, "Stop", true).clicked() {
                acts.push(Act::Stop);
            }
        }) {
            acts.push(Act::Back);
        }
        let about = format!(
            "The commands of FPT's Command Builder that are used, as forms. They act on the {} that were \
             selected. Write Changed Metadata writes what they stage.",
            photos(self.photos.len())
        );
        ui.add(Label::new(RichText::new(about).color(c.quiet)).wrap());
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            for operation in Operation::ALL {
                let name = RichText::new(operation.name()).color(c.text);
                if ui.selectable_label(self.chosen == operation, name).clicked() {
                    acts.push(Act::Choose(operation));
                }
            }
        });
        ui.add_space(4.0);
        theme::rule(ui);
        ui.add_space(6.0);
        ui.add(Label::new(theme::strong(self.chosen.name(), theme::TITLE)));
        ui.add(Label::new(RichText::new(self.chosen.about()).color(c.quiet)).wrap());
        ui.add_space(6.0);
        let can = free && busy.is_none();
        match self.chosen {
            Operation::CopyKeywords => self.copy_form(ui, can, &mut acts),
            Operation::Export => self.export_form(ui, can, &mut acts),
            Operation::Import => self.import_form(ui, can, &mut acts),
            Operation::Rename => self.rename_form(ui, can, &mut acts),
            Operation::Validate => {
                let text = format!("Validate {}", photos(self.photos.len()));
                if theme::primary(ui, &text, can && !self.photos.is_empty()).clicked() {
                    acts.push(Act::Validate);
                }
            }
        }
        ui.add_space(6.0);
        if let Some(busy) = &busy {
            let text = match self.progress.is_empty() {
                true => busy.clone(),
                false => format!("{busy} {}", self.progress),
            };
            ui.add(Label::new(theme::strong(text, BODY)).wrap());
        } else if let Some((note, problem)) = self.notes.get(&key(self.chosen)) {
            let ink = if *problem { c.problem } else { c.text };
            ui.add(Label::new(RichText::new(note).color(ink).size(BODY)).wrap());
        }
        let lines = self.lines();
        if !lines.is_empty() {
            ui.add_space(6.0);
            theme::rule(ui);
            ScrollArea::vertical()
                .id_salt(("command lines", key(self.chosen)))
                .auto_shrink(false)
                .show_rows(ui, ROW, lines.len(), |ui, range| {
                    for line in &lines[range] {
                        let size = egui::vec2(ui.available_width(), ROW);
                        ui.allocate_ui_with_layout(size, Layout::left_to_right(Align::Center), |ui| {
                            ui.add(Label::new(line.as_str()).truncate());
                        });
                    }
                });
        }
        acts
    }

    fn copy_form(&mut self, ui: &mut Ui, can: bool, acts: &mut Vec<Act>) {
        let c = colors(ui);
        ui.horizontal(|ui| {
            if theme::button(ui, "Choose the reference photo…", can).clicked() {
                acts.push(Act::PickReference);
            }
            let named = match &self.reference {
                Some(reference) => format!("Reference: {}", reference.path),
                None => "No reference photo is chosen.".to_string(),
            };
            ui.add(Label::new(RichText::new(named).color(c.quiet)).truncate());
        });
        ui.add_space(4.0);
        let fields = self
            .reference
            .as_ref()
            .map_or(&[][..], |reference| reference.fields.as_slice());
        for field in fields {
            let mut on = self.copy_fields.contains(&field.field_id);
            let text = match &field.why_not {
                None => format!("{}: {}", field.label, field.keywords.join("; ")),
                Some(why) => format!("{}: not copied, {why}", field.label),
            };
            if tick(ui, can && field.why_not.is_none(), &mut on, &text, true).changed() {
                self.copy_fields.retain(|id| *id != field.field_id);
                if on {
                    self.copy_fields.push(field.field_id.clone());
                }
            }
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.radio_value(&mut self.copying, Copying::Replace, "Replace each photo's keywords");
            ui.radio_value(&mut self.copying, Copying::Add, "Add them to each photo's keywords");
        });
        ui.add_space(4.0);
        let text = format!("Stage for {}", photos(self.photos.len()));
        if theme::primary(
            ui,
            &text,
            can && !self.copy_fields.is_empty() && !self.photos.is_empty(),
        )
        .clicked()
        {
            acts.push(Act::StageCopy);
        }
    }

    fn export_form(&mut self, ui: &mut Ui, can: bool, acts: &mut Vec<Act>) {
        ui.label(theme::strong("Fields", SMALL));
        ui.horizontal_wrapped(|ui| {
            for field in &mut self.fields {
                tick(ui, can, &mut field.ticked, &field.label, true);
            }
        });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.radio_value(&mut self.delimiter, Delimiter::Tab, "Columns separated by tabs");
            ui.radio_value(&mut self.delimiter, Delimiter::Comma, "Columns separated by commas");
        });
        ui.add_space(4.0);
        let text = format!("Export {}…", photos(self.photos.len()));
        let any = self.fields.iter().any(|field| field.ticked);
        if theme::primary(ui, &text, can && any && !self.photos.is_empty()).clicked() {
            acts.push(Act::PickExport);
        }
    }

    fn import_form(&mut self, ui: &mut Ui, can: bool, acts: &mut Vec<Act>) {
        ui.horizontal(|ui| {
            if theme::button(ui, "Choose a CSV file…", can).clicked() {
                acts.push(Act::PickImport);
            }
            if let Some(import) = &self.import {
                ui.add(Label::new(RichText::new(format!("File: {}", import.file)).color(colors(ui).quiet)).truncate());
            }
        });
        let Some(import) = &self.import else {
            return;
        };
        let count = import.photos.len();
        ui.add_space(4.0);
        let text = format!("Stage for {}", photos(count));
        if theme::primary(ui, &text, can && count > 0 && !import.fields().is_empty()).clicked() {
            acts.push(Act::StageImport);
        }
    }

    fn rename_form(&mut self, ui: &mut Ui, can: bool, acts: &mut Vec<Act>) {
        let count = self.renames.as_ref().map_or(0, |lines| {
            lines
                .iter()
                .filter(|line| matches!(line.name, NewName::To { .. }))
                .count()
        });
        ui.horizontal(|ui| {
            let text = format!("Rename {}", photos(count));
            if theme::primary(ui, &text, can && count > 0).clicked() {
                acts.push(Act::Rename);
            }
            if theme::button(ui, "Read the dates again", can).clicked() {
                acts.push(Act::PlanNames);
            }
        });
    }
}

// -------------------------------------------------------------------------------------------------
// The sentences of the page

/// The first few of a list of things, and how many more there are.
fn some_of(items: &[String]) -> String {
    const SHOWN: usize = 3;
    let mut text = items.iter().take(SHOWN).cloned().collect::<Vec<_>>().join("; ");
    if items.len() > SHOWN {
        text.push_str(&format!("; and {} more", items.len() - SHOWN));
    }
    text
}

fn pending_changes(count: usize) -> String {
    match count {
        1 => "1 pending change".to_string(),
        n => format!("{n} pending changes"),
    }
}

fn why(reason: &Reason) -> String {
    reason.message().trim_end_matches('.').to_string()
}

/// What a staging of a named operation did.
pub fn staged_summary(staged: &StagedEach) -> String {
    let count = staged.staged();
    let mut parts = Vec::new();
    if count > 0 {
        parts.push(format!(
            "Staged: {} for {}. Write Changed Metadata writes them.",
            pending_changes(count),
            photos(staged.photos())
        ));
    }
    let not: Vec<String> = staged
        .not_staged()
        .iter()
        .map(|(photo, field, reason)| format!("{} ({field}): {}", file_name(photo), why(reason)))
        .collect();
    if count == 0 && not.is_empty() {
        parts.push("Nothing to stage: the photos hold these keywords already.".to_string());
    }
    if !not.is_empty() {
        parts.push(format!("Not staged: {}.", some_of(&not)));
    }
    parts.join(" ")
}

/// What an export did.
pub fn export_summary(report: &ExportReport) -> String {
    let mut text = format!("{} exported to {}.", photos(report.rows), report.file);
    if !report.not_read.is_empty() {
        let not: Vec<String> = report
            .not_read
            .iter()
            .map(|(photo, reason)| format!("{}: {}", file_name(photo), why(reason)))
            .collect();
        text.push_str(&format!(" Not read, and not in the file: {}.", some_of(&not)));
    }
    if report.not_shown > 0 {
        text.push_str(&format!(
            " {} cannot be shown, and their cells are empty.",
            match report.not_shown {
                1 => "1 value".to_string(),
                n => format!("{n} values"),
            }
        ));
    }
    text
}

/// What the import would stage.
pub fn import_summary(import: &CsvImport) -> String {
    let fields: Vec<&str> = import.fields().iter().map(|(_, label)| *label).collect();
    let mut parts = vec![match fields.as_slice() {
        [] => "No column of the file has the keywords of a field.".to_string(),
        [field] => format!("The file has keywords for the field {field}."),
        fields => format!("The file has keywords for the fields {}.", fields.join(" and ")),
    }];
    parts.push(format!(
        "Its rows name {} of the selected.",
        photos(import.photos.len())
    ));
    if !import.elsewhere.is_empty() {
        let lines: Vec<String> = import.elsewhere.iter().map(|(line, _)| line.to_string()).collect();
        let (count, line) = match lines.len() {
            1 => ("1 row names".to_string(), "line"),
            n => (format!("{n} rows name"), "lines"),
        };
        parts.push(format!(
            "{count} no selected photo ({line} {}): a row names its photo by the full path.",
            some_of(&lines)
        ));
    }
    if import.unnamed > 0 {
        let is = if import.unnamed == 1 { "is" } else { "are" };
        parts.push(format!("{} of the selected {is} in no row.", photos(import.unnamed)));
    }
    if !import.twice.is_empty() {
        let names: Vec<String> = import.twice.iter().map(|photo| file_name(photo)).collect();
        parts.push(format!(
            "Named in more than one row, and left as they are: {}.",
            some_of(&names)
        ));
    }
    parts.join(" ")
}

/// The lines of the import's list: its columns, then its photos.
fn import_lines(import: &CsvImport) -> Vec<String> {
    let mut lines: Vec<String> = import
        .columns
        .iter()
        .map(|(name, used)| match used {
            ColumnUse::SourceFile => format!("Column {name}: names the photo"),
            ColumnUse::Field { label, .. } => format!("Column {name}: keywords of {label}"),
            ColumnUse::NotUsed { why } => format!("Column {name}: not imported, {why}"),
        })
        .collect();
    let labels: HashMap<&str, &str> = import.fields().into_iter().collect();
    for photo in &import.photos {
        let values: Vec<String> = photo
            .values
            .iter()
            .map(|(field_id, cell)| {
                let label = labels.get(field_id.as_str()).copied().unwrap_or(field_id);
                let what = match cell {
                    fasttagger_core::named::CellValue::Keep => "as it is".to_string(),
                    fasttagger_core::named::CellValue::Clear => "no keywords".to_string(),
                    fasttagger_core::named::CellValue::List(items) => items.join("; "),
                };
                format!("{label}: {what}")
            })
            .collect();
        let name = file_name(&photo.photo.to_string_lossy());
        lines.push(format!("{name}: {}", values.join(", ")));
    }
    lines
}

/// One line of the rename's list.
fn rename_line(line: &RenameLine) -> String {
    let name = file_name(&line.photo.to_string_lossy());
    match &line.name {
        NewName::To { name: new } => format!("{name} becomes {new}"),
        NewName::Same => format!("{name}: has this name already"),
        NewName::Kept { why } => format!("{name}: stays, {}", why.trim_end_matches('.').to_lowercase()),
    }
}

fn rename_plan_summary(lines: &[RenameLine]) -> String {
    let count = |matches: fn(&NewName) -> bool| lines.iter().filter(|line| matches(&line.name)).count();
    let to = count(|name| matches!(name, NewName::To { .. }));
    let same = count(|name| *name == NewName::Same);
    let kept = count(|name| matches!(name, NewName::Kept { .. }));
    let one = |count: usize, one: &str, many: &str| match count {
        1 => format!("1 photo {one}"),
        n => format!("{n} photos {many}"),
    };
    let mut parts = vec![format!("{}.", one(to, "gets a new name", "get a new name"))];
    if same > 0 {
        parts.push(format!(
            "{}.",
            one(same, "has its name already", "have their names already")
        ));
    }
    if kept > 0 {
        parts.push(format!(
            "{}: see the list.",
            one(kept, "keeps its name", "keep their names")
        ));
    }
    parts.join(" ")
}

/// What a rename did.
fn renamed_summary(report: &FilesReport) -> String {
    let done = report
        .files
        .iter()
        .filter(|(_, done)| matches!(done, FileDone::At { .. }))
        .count();
    let mut parts = vec![format!("Renamed: {}.", photos(done))];
    let not: Vec<String> = report
        .files
        .iter()
        .filter_map(|(photo, done)| match done {
            FileDone::NotDone { why: reason } => Some(format!("{}: {}", file_name(photo), why(reason))),
            FileDone::Interrupted { message } => Some(format!("{}: {message}", file_name(photo))),
            FileDone::At { .. } | FileDone::InTrash => None,
        })
        .collect();
    if !not.is_empty() {
        parts.push(format!("Not renamed: {}.", some_of(&not)));
    }
    if !report.not_started.is_empty() {
        parts.push(format!("Stopped: {} not started.", photos(report.not_started.len())));
    }
    parts.join(" ")
}

/// What became of each photo of a rename.
fn renamed_lines(report: &FilesReport) -> Vec<String> {
    let mut lines: Vec<String> = report
        .files
        .iter()
        .map(|(photo, done)| {
            let name = file_name(photo);
            match done {
                FileDone::At { path, .. } => format!("{name} is {} now", file_name(path)),
                FileDone::NotDone { why: reason } => format!("{name}: not renamed, {}", why(reason)),
                FileDone::Interrupted { message } => format!("{name}: interrupted, {message}"),
                FileDone::InTrash => format!("{name}: in the trash"),
            }
        })
        .collect();
    lines.extend(
        report
            .not_started
            .iter()
            .map(|photo| format!("{}: not started", file_name(photo))),
    );
    lines
}

fn validation_line(found: &Validation) -> String {
    let name = file_name(&found.photo);
    let verdict = match found.verdict {
        Verdict::Good => "good",
        Verdict::Notes => "good, with notes",
        Verdict::ReadOnly => "read only",
        Verdict::Unreadable => "cannot be read",
    };
    match found.lines.as_slice() {
        [] => format!("{name}: {verdict}"),
        lines => format!("{name}: {verdict}. {}", lines.join(" ")),
    }
}

/// What the check found, counted.
pub fn validation_summary(found: &[Validation]) -> String {
    let count = |verdict: Verdict| found.iter().filter(|one| one.verdict == verdict).count();
    format!(
        "Checked: {}. Good: {}; with notes: {}; read only: {}; cannot be read: {}.",
        photos(found.len()),
        count(Verdict::Good),
        count(Verdict::Notes),
        count(Verdict::ReadOnly),
        count(Verdict::Unreadable)
    )
}

/// The file that a dialog of the page answers with, by what it is for, and the title of the dialog.
pub fn dialog_title(request: FileRequest) -> &'static str {
    match request {
        FileRequest::ReferencePhoto => "Choose the reference photo",
        FileRequest::ExportCsv => "Export to a CSV file",
        FileRequest::ImportCsv => "Import keywords from a CSV file",
        _ => "",
    }
}

/// The error of an order that the worker could not carry out, when it has no engine.
pub fn without_engine(order: &Order, why: &Error) -> Answer {
    let failed = Error::new(why.kind, format!("FastTagger cannot do it: {}", why.message));
    match order {
        Order::Fields => Answer::Fields(Vec::new()),
        Order::Reference { .. } => Answer::Reference(Err(failed)),
        Order::CopyKeywords { .. } | Order::StageImport { .. } => Answer::Staged(Err(failed)),
        Order::Export { .. } => Answer::Exported(Err(failed)),
        Order::ReadImport { .. } => Answer::Import(Err(failed)),
        Order::PlanNames { .. } => Answer::Names(Err(failed)),
        Order::Rename { .. } => Answer::Renamed(Err(failed)),
        Order::Validate { .. } => Answer::Validated(Err(failed)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fasttagger_core::engine::StageReport;
    use fasttagger_core::model::{Refusal, RefusalCode};
    use fasttagger_core::named::{CellValue, CsvPhoto};

    #[test]
    fn what_a_staging_did_is_said_with_what_was_not_staged() {
        let refused = Reason::Refused(Refusal::new(RefusalCode::AssociatedSidecar, "It has a sidecar."));
        let report = |staged: usize, not: Vec<(String, Reason)>| {
            let mut report = StageReport {
                staged: Vec::new(),
                unchanged: Vec::new(),
                not_staged: not,
            };
            report.staged.reserve(staged);
            report
        };
        let none = StagedEach {
            fields: vec![("Keywords".to_string(), report(0, Vec::new()))],
        };
        assert_eq!(
            staged_summary(&none),
            "Nothing to stage: the photos hold these keywords already."
        );
        let refused_one = StagedEach {
            fields: vec![(
                "Keywords".to_string(),
                report(0, vec![("/p/IMG_1.jpg".to_string(), refused)]),
            )],
        };
        assert_eq!(
            staged_summary(&refused_one),
            "Not staged: IMG_1.jpg (Keywords): It has a sidecar."
        );
    }

    #[test]
    fn the_import_says_what_it_would_stage_and_what_not() {
        let import = CsvImport {
            file: "/f.csv".to_string(),
            columns: vec![
                ("SourceFile".to_string(), ColumnUse::SourceFile),
                (
                    "Keywords".to_string(),
                    ColumnUse::Field {
                        field_id: "keywords".to_string(),
                        label: "Keywords".to_string(),
                    },
                ),
                (
                    "Title".to_string(),
                    ColumnUse::NotUsed {
                        why: "only keywords are edited".to_string(),
                    },
                ),
            ],
            photos: vec![CsvPhoto {
                photo: PathBuf::from("/p/a.jpg"),
                line: 2,
                values: vec![(
                    "keywords".to_string(),
                    CellValue::List(vec!["x".to_string(), "y".to_string()]),
                )],
            }],
            elsewhere: vec![(3, "b.jpg".to_string()), (4, "/q/c.jpg".to_string())],
            twice: vec!["/p/d.jpg".to_string()],
            unnamed: 2,
        };
        assert_eq!(
            import_summary(&import),
            "The file has keywords for the field Keywords. Its rows name 1 photo of the selected. 2 rows name no \
             selected photo (lines 3; 4): a row names its photo by the full path. 2 photos of the selected are in \
             no row. Named in more than one row, and left as they are: d.jpg."
        );
        assert_eq!(
            import_lines(&import),
            [
                "Column SourceFile: names the photo",
                "Column Keywords: keywords of Keywords",
                "Column Title: not imported, only keywords are edited",
                "a.jpg: Keywords: x; y",
            ]
        );
    }

    #[test]
    fn the_lines_of_a_rename_and_of_a_check_say_what_becomes_of_each_photo() {
        let line = |name: NewName| RenameLine {
            photo: PathBuf::from("/p/IMG_1.jpg"),
            taken: None,
            name,
        };
        assert_eq!(
            rename_line(&line(NewName::To {
                name: "20190623_152738.jpg".to_string()
            })),
            "IMG_1.jpg becomes 20190623_152738.jpg"
        );
        assert_eq!(rename_line(&line(NewName::Same)), "IMG_1.jpg: has this name already");
        assert_eq!(
            rename_line(&line(NewName::Kept {
                why: "The photo has no date taken.".to_string()
            })),
            "IMG_1.jpg: stays, the photo has no date taken"
        );
        let found = [
            Validation {
                photo: "/p/a.jpg".to_string(),
                verdict: Verdict::Good,
                lines: Vec::new(),
            },
            Validation {
                photo: "/p/b.jpg".to_string(),
                verdict: Verdict::ReadOnly,
                lines: vec!["It has a sidecar.".to_string()],
            },
        ];
        assert_eq!(validation_line(&found[0]), "a.jpg: good");
        assert_eq!(validation_line(&found[1]), "b.jpg: read only. It has a sidecar.");
        assert_eq!(
            validation_summary(&found),
            "Checked: 2 photos. Good: 1; with notes: 0; read only: 1; cannot be read: 0."
        );
    }
}
