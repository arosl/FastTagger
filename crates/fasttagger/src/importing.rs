//! The page that imports FastPhotoTagger's settings (SPEC.md §3.10): the export is
//! chosen, what it holds is shown and ticked, what would change is shown, and only "Confirm and apply"
//! changes anything. What the export means is in [`fasttagger_core::import`]; the export is only read,
//! by the worker.

use crate::app::{About, App, Arrived, FileRequest, Page};
use crate::pages::head;
use crate::text::{file_name, sentence};
use crate::theme::{self, BODY, SMALL, colors};
use crate::worker::{Cmd, SettingsFile};
use eframe::egui::{
    self, Align, Color32, FontFamily, FontId, Frame, Id, Label, Layout, Margin, Rect, Response, RichText, Role,
    ScrollArea, Sense, Stroke, StrokeKind, TextEdit, Ui, Vec2, WidgetInfo, pos2, vec2,
};
use fasttagger_core::import::{Changes, Compared, ImportChoice, ImportPreview, ImportReport};
use std::path::PathBuf;

/// How many lines of a list that is only read the page shows. All of them are in the import report.
const LINES: usize = 200;

/// What the worker was asked for and has not answered. Meanwhile nothing on the page can be changed,
/// so every answer is about what is ticked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Waiting {
    Preview,
    Review,
    Apply,
}

/// What the page shows: the export, what is ticked of it, what it would change, and what it did.
#[derive(Default)]
pub struct Importing {
    preview: Option<ImportPreview>,
    /// For each keyword list file, field and abbreviation of the export: whether it is ticked.
    files: Vec<bool>,
    fields: Vec<bool>,
    abbreviations: Vec<bool>,
    /// The labels of the fields, as the user corrected them.
    labels: Vec<String>,
    replace_files: bool,
    replace_fields: bool,
    replace_abbreviations: bool,
    /// The keywords that FPT suggested are added to the suggested ones.
    suggestions: bool,
    /// FPT's slideshow settings are used.
    slideshow: bool,
    /// What the export holds, in a sentence.
    holds: String,
    /// The line at the top: what the export holds, or the last answer.
    summary: String,
    /// The line at the top says that something was refused.
    problem: bool,
    /// What would change, with the choice that it was worked out for. "Confirm and apply" applies that
    /// choice and no other. `None` while the user is choosing.
    review: Option<(ImportChoice, Changes)>,
    report: Option<ImportReport>,
    /// The lines of the lists that are only read, made once: what was found and is not used, the
    /// settings that are only kept, and the report.
    notes: Vec<String>,
    kept: Vec<String>,
    report_text: String,
    waiting: Option<Waiting>,
}

fn count(n: usize, one: &str) -> String {
    match n {
        0 => format!("no {one}"),
        1 => format!("1 {one}"),
        n => format!("{n} {one}s"),
    }
}

/// What an export holds, in a sentence.
fn holds(preview: &ImportPreview) -> String {
    let found = preview.keyword_files.iter().filter(|file| file.found).count();
    let lists = match (preview.keyword_files.len(), found) {
        (0, _) => "None of them names a keyword list file.".to_string(),
        (1, 1) => "One of them names a keyword list file, which is there.".to_string(),
        (1, _) => "One of them names a keyword list file, which is not there.".to_string(),
        (named, 1) => format!("{named} keyword list files are named in it; 1 of them is there."),
        (named, found) => format!("{named} keyword list files are named in it; {found} of them are there."),
    };
    let some = |n: usize, one: &str| match n {
        0 => String::new(),
        n => format!(" {}.", count(n, one)),
    };
    let slideshow = preview.slideshow.iter().map(|setting| setting.keys.len()).sum();
    format!(
        "The file holds {}. {lists}{}{}{} Nothing of it is in use until FastTagger has shown you what will change and \
         you have confirmed it.",
        count(preview.entries.len(), "setting"),
        some(preview.fields.len(), "field"),
        some(preview.abbreviations.len(), "abbreviation"),
        some(slideshow, "slideshow setting"),
    )
}

/// The first lines of a list that is only read.
fn first_lines(mut lines: impl Iterator<Item = String>) -> Vec<String> {
    let mut first: Vec<String> = lines.by_ref().take(LINES).collect();
    match lines.count() {
        0 => {}
        more => first.push(format!(
            "… and {more} more. All of them are in the import report that can be saved."
        )),
    }
    first
}

impl Importing {
    /// The page opens. What was ticked and not applied is there again; what would change is worked
    /// out again when it is asked for, because the settings may be other ones by then.
    pub fn open(&mut self) {
        self.review = None;
        if self.report.is_some() {
            *self = Importing::default();
        } else if self.waiting.is_none() {
            self.say_what_it_holds();
        }
    }

    fn say(&mut self, text: impl Into<String>, problem: bool) {
        self.summary = text.into();
        self.problem = problem;
    }

    fn say_what_it_holds(&mut self) {
        let text = self.holds.clone();
        self.say(text, false);
    }

    /// The export was read. What the core proposes is ticked.
    pub fn previewed(&mut self, result: fasttagger_core::Result<Box<ImportPreview>>) {
        *self = Importing::default();
        match result {
            Ok(preview) => {
                let suggested = preview.suggested();
                let ticked = |chosen: &[String], one: &String| chosen.contains(one);
                self.files = preview
                    .keyword_files
                    .iter()
                    .map(|file| ticked(&suggested.keyword_files, &file.path))
                    .collect();
                self.fields = preview
                    .fields
                    .iter()
                    .map(|field| suggested.fields.iter().any(|(key, _)| *key == field.key))
                    .collect();
                self.labels = preview.fields.iter().map(|field| field.label.clone()).collect();
                self.abbreviations = preview
                    .abbreviations
                    .iter()
                    .map(|one| ticked(&suggested.abbreviations, &one.key))
                    .collect();
                self.replace_files = suggested.replace;
                self.replace_fields = suggested.replace_fields;
                self.replace_abbreviations = suggested.replace_abbreviations;
                self.suggestions = suggested.suggestions;
                self.slideshow = suggested.slideshow;
                let own = preview
                    .fpt_files
                    .iter()
                    .map(|file| format!("{file} is a file of FastPhotoTagger's own. It is not used."));
                self.notes = first_lines(own.chain(preview.problems.iter().map(|problem| sentence(problem))));
                let kept = preview.other_entries().into_iter();
                self.kept = first_lines(kept.map(|entry| format!("{} = {}", entry.key, entry.value)));
                self.holds = holds(&preview);
                self.preview = Some(*preview);
                self.say_what_it_holds();
            }
            Err(e) => self.say(
                format!("This file cannot be read as a settings export: {}", e.message),
                true,
            ),
        }
    }

    /// What would change arrived. It is shown only where it is about what is ticked.
    pub fn reviewed(&mut self, choice: ImportChoice, result: fasttagger_core::Result<Changes>) {
        self.waiting = None;
        if self.choice().as_ref() != Some(&choice) {
            return self.say_what_it_holds();
        }
        match result {
            Ok(changes) => {
                self.review = Some((choice, changes));
                self.say("This is what the import will change. Nothing has changed yet.", false);
            }
            Err(e) => self.say(format!("Nothing was imported: {}", e.message), true),
        }
    }

    pub fn applied(&mut self, result: fasttagger_core::Result<ImportReport>) {
        // Applied or refused, what was shown is done with.
        self.waiting = None;
        self.review = None;
        match result {
            Ok(report) => {
                let suggested = match report.suggestions {
                    0 => String::new(),
                    n => format!(", {}", count(n, "suggested keyword")),
                };
                let slideshow = match report.slideshow {
                    0 => String::new(),
                    n => format!(", {}", count(n, "slideshow setting")),
                };
                let text = format!(
                    "The import was applied. In use because of it: {}, {}, {}{suggested}{slideshow}.",
                    count(report.activated.len(), "keyword list file"),
                    count(report.fields.len(), "field"),
                    count(report.abbreviations.len(), "abbreviation"),
                );
                self.report_text = first_lines(report.text().lines().map(str::to_string)).join("\n");
                self.report = Some(report);
                self.say(text, false);
            }
            Err(e) => self.say(format!("Nothing was imported: {}", e.message), true),
        }
    }

    pub fn saved(&mut self, result: fasttagger_core::Result<PathBuf>) {
        match result {
            Ok(file) => self.say(format!("The import report was saved as {}.", file.display()), false),
            Err(e) => self.say(format!("The import report was not saved: {}", e.message), true),
        }
    }

    /// The fields or settings in use are other ones now, and not because of this import: what was
    /// shown does not hold any more.
    pub fn configuration_changed(&mut self) {
        if self.review.is_some() && self.waiting != Some(Waiting::Apply) {
            self.review = None;
            self.say(
                "The fields or settings in use were changed in the meantime. Nothing was imported. Choose \"Show what \
                 will change\" again.",
                true,
            );
        }
    }

    /// Something can be ticked and corrected.
    fn is_open(&self) -> bool {
        self.report.is_none() && self.waiting.is_none()
    }

    fn can_review(&self) -> bool {
        self.is_open() && self.preview.as_ref().is_some_and(|preview| !preview.entries.is_empty())
    }

    /// What is ticked, as the core wants it.
    fn choice(&self) -> Option<ImportChoice> {
        let preview = self.preview.as_ref()?;
        let ticked = |ticks: &[bool], at: usize| ticks.get(at).copied().unwrap_or(false);
        Some(ImportChoice {
            keyword_files: (0..)
                .zip(&preview.keyword_files)
                .filter(|(at, _)| ticked(&self.files, *at))
                .map(|(_, file)| file.path.clone())
                .collect(),
            replace: self.replace_files,
            fields: (0..)
                .zip(preview.fields.iter().zip(&self.labels))
                .filter(|(at, _)| ticked(&self.fields, *at))
                .map(|(_, (field, label))| (field.key.clone(), label.clone()))
                .collect(),
            replace_fields: self.replace_fields,
            abbreviations: (0..)
                .zip(&preview.abbreviations)
                .filter(|(at, _)| ticked(&self.abbreviations, *at))
                .map(|(_, one)| one.key.clone())
                .collect(),
            replace_abbreviations: self.replace_abbreviations,
            suggestions: self.suggestions && !preview.suggestions.is_empty(),
            slideshow: self.slideshow && preview.slideshow_usable(),
        })
    }

    /// What will change is being shown.
    pub fn is_reviewing(&self) -> bool {
        self.review.is_some()
    }

    /// "Cancel": back to the choice. Nothing was changed, and nothing is.
    pub fn cancel_review(&mut self) {
        // An import that is being applied cannot be called back.
        if self.review.is_some() && self.waiting.is_none() {
            self.review = None;
            self.say_what_it_holds();
        }
    }

    /// The line at the top.
    pub fn summary(&self) -> &str {
        &self.summary
    }

    /// What would change, while it is shown.
    pub fn changes(&self) -> Option<&Changes> {
        self.review.as_ref().map(|(_, changes)| changes)
    }

    /// What the import did, once it was applied.
    pub fn report(&self) -> Option<&ImportReport> {
        self.report.as_ref()
    }
}

/// What the user did on the page, once it is drawn.
enum Act {
    Back,
    Choose,
    Review,
    Confirm,
    Cancel,
    Save,
    /// Something was ticked or corrected.
    Changed,
}

impl App {
    /// Asks for the settings export.
    fn ask_export(&mut self) {
        let post = self.post.clone();
        (self.pick_file)(
            FileRequest::SettingsExport,
            Box::new(move |choice| {
                if let Some(export) = choice {
                    post.send(Arrived::SettingsExport(export));
                }
            }),
        );
    }

    /// The export was chosen: the worker reads it.
    pub(crate) fn export_chosen(&mut self, export: PathBuf) {
        // Another one is being read, or an import is being applied.
        if self.importing.waiting.is_some() {
            return;
        }
        self.importing = Importing::default();
        self.ask_worker(
            Cmd::PreviewImport { export },
            Waiting::Preview,
            "Reading the settings export…",
        );
    }

    /// "Show what will change": the worker works it out, and nothing is changed (SPEC.md §3.10).
    fn review_import(&mut self) {
        if let (Some(preview), Some(choice)) = (&self.importing.preview, self.importing.choice()) {
            let cmd = Cmd::ReviewImport {
                preview: Box::new(preview.clone()),
                choice,
            };
            self.ask_worker(cmd, Waiting::Review, "Finding what will change…");
        }
    }

    /// "Confirm and apply": the choice that was shown goes to the worker, which saves it with the report
    /// in one step.
    fn confirm_import(&mut self) {
        if let (Some(preview), Some((choice, _))) = (&self.importing.preview, &self.importing.review) {
            let cmd = Cmd::ApplyImport {
                preview: Box::new(preview.clone()),
                choice: choice.clone(),
            };
            self.ask_worker(cmd, Waiting::Apply, "Applying the import…");
        }
    }

    fn ask_worker(&mut self, cmd: Cmd, waiting: Waiting, text: &str) {
        match self.try_send(cmd) {
            Ok(()) => {
                self.importing.waiting = Some(waiting);
                self.importing.say(text, false);
            }
            Err(why) => self.importing.say(why, true),
        }
    }

    /// Asks where the import report is to be saved.
    fn ask_save_report(&mut self) {
        let Some(text) = self.importing.report.as_ref().map(ImportReport::text) else {
            return;
        };
        let post = self.post.clone();
        (self.pick_file)(
            FileRequest::SaveReport,
            Box::new(move |choice| {
                if let Some(file) = choice {
                    post.send(Arrived::ReportFile { file, text });
                }
            }),
        );
    }

    /// Export Settings: asks where the settings in use are to be written.
    pub(crate) fn ask_settings_file(&mut self) {
        let post = self.post.clone();
        (self.pick_file)(
            FileRequest::SaveSettings,
            Box::new(move |choice| {
                if let Some(file) = choice {
                    post.send(Arrived::SettingsFile(file));
                }
            }),
        );
    }

    /// The file for Export Settings was chosen: the worker writes the settings that are saved.
    pub(crate) fn settings_file_chosen(&mut self, file: PathBuf) {
        if let Err(why) = self.try_send(Cmd::ExportSettings { file }) {
            self.notice(About::Export, format!("The settings were not exported: {why}"), true);
        }
    }

    /// The answer of the worker to Export Settings.
    pub(crate) fn settings_exported(&mut self, result: fasttagger_core::Result<PathBuf>) {
        match result {
            Ok(file) => {
                let mut text = format!(
                    "The settings were exported to {}, in FastPhotoTagger's format. Another FastTagger can import \
                     them with Import Settings.",
                    file.display()
                );
                if self.settings.is_changed() {
                    text.push_str(" What is changed on the Settings page and not saved is not in the file.");
                }
                self.notice(About::Export, text, false);
            }
            Err(e) => self.notice(
                About::Export,
                format!("The settings were not exported: {}", e.message),
                true,
            ),
        }
    }

    /// "Keep Settings Next to the Program" in the menu (portable use, SPEC.md §15).
    pub(crate) fn keep_settings_beside(&mut self) {
        if let Err(why) = self.try_send(Cmd::KeepSettingsBeside) {
            let text = format!("The settings are not kept next to the program: {why}");
            self.notice(About::Portable, text, true);
        }
    }

    /// The worker says where the settings are kept: at the start, and after "Keep Settings Next to the
    /// Program".
    pub(crate) fn settings_file_said(&mut self, state: SettingsFile) {
        self.notice(About::Portable, state.said.clone(), state.problem);
        self.settings_file = Some(state);
    }

    /// The file for the report was chosen.
    pub(crate) fn report_file_chosen(&mut self, file: PathBuf, text: String) {
        if let Err(why) = self.try_send(Cmd::SaveReport { file, text }) {
            let text = format!("The import report was not saved: {why}");
            self.importing.say(text, true);
        }
    }

    pub(crate) fn import_page(&mut self, ui: &mut Ui) {
        let c = colors(ui);
        let mut acts = Vec::new();
        let free = self.importing.waiting.is_none();
        if head(ui, "Import Settings", |ui| {
            // Without an export it is what the page is for.
            let button = match self.importing.preview {
                None => theme::primary,
                Some(_) => theme::button,
            };
            if button(ui, "Choose the settings export…", free).clicked() {
                acts.push(Act::Choose);
            }
        }) {
            acts.push(Act::Back);
        }
        wrapped(
            ui,
            "\"Export Settings\" of FastPhotoTagger, or of FastTagger (in the menu), writes a file. Choose that file \
             here. FastTagger shows what it holds. It uses nothing until it has shown you what will change and you \
             have confirmed it. The file is only read, never changed. FastTagger can use fields, pairs of hierarchical \
             and flat keywords, keyword list files, abbreviations and the slideshow's settings. It can also use the \
             keywords that FPT suggested (its autokeywords.txt). Everything else is kept in the import report and not \
             used.",
            c.quiet,
        );
        if let Some(preview) = &self.importing.preview {
            let source = format!("Settings export: {}", file_name(&preview.source));
            theme::elided(ui, RichText::new(source).color(c.quiet)).on_hover_text(preview.source.as_str());
        }
        if !self.importing.summary.is_empty() {
            let ink = if self.importing.problem { c.problem } else { c.text };
            ui.add(Label::new(theme::strong(&self.importing.summary, BODY).color(ink)).wrap());
        }
        ui.add_space(6.0);
        theme::rule(ui);
        if self.importing.preview.is_some() {
            egui::Panel::bottom("import foot")
                .frame(Frame::new().inner_margin(Margin {
                    top: 10,
                    ..Margin::ZERO
                }))
                .show(ui, |ui| self.import_foot(ui, &mut acts));
            let reviewing = self.importing.is_reviewing();
            // The two lists are scrolled on their own.
            let name = if reviewing { "import changes" } else { "import choice" };
            ScrollArea::vertical().id_salt(name).auto_shrink(false).show(ui, |ui| {
                // The scroll bar covers nothing.
                Frame::new().inner_margin(Margin::symmetric(2, 8)).show(ui, |ui| {
                    ui.set_width((ui.available_width() - 14.0).max(100.0));
                    if reviewing {
                        self.import_changes(ui);
                    } else {
                        self.import_choice(ui, &mut acts);
                    }
                });
            });
        }
        for act in acts {
            match act {
                Act::Back => self.open_page(Page::Browse),
                Act::Choose => self.ask_export(),
                Act::Review => self.review_import(),
                Act::Confirm => self.confirm_import(),
                Act::Cancel => self.importing.cancel_review(),
                Act::Save => self.ask_save_report(),
                // What the last answer said is not about this choice.
                Act::Changed => self.importing.say_what_it_holds(),
            }
        }
    }

    fn import_foot(&self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let importing = &self.importing;
        let free = importing.waiting.is_none();
        ui.horizontal(|ui| {
            if importing.is_reviewing() {
                if theme::primary(ui, "Confirm and apply", free).clicked() {
                    acts.push(Act::Confirm);
                }
                if theme::button(ui, "Cancel the import", free).clicked() {
                    acts.push(Act::Cancel);
                }
            } else if importing.report.is_some() {
                if theme::primary(ui, "Save the import report…", free).clicked() {
                    acts.push(Act::Save);
                }
            } else if theme::primary(ui, "Show what will change", importing.can_review()).clicked() {
                acts.push(Act::Review);
            }
            if !free {
                ui.spinner();
            }
        });
    }

    /// What would change, and FPT's settings next to FastTagger's.
    fn import_changes(&self, ui: &mut Ui) {
        let c = colors(ui);
        let Some(changes) = self.importing.changes() else {
            return;
        };
        title(ui, "What will change");
        for line in &changes.lines {
            // The core indents what belongs to the line above.
            let inner = line.trim_start();
            ui.horizontal_top(|ui| {
                if inner.len() < line.len() {
                    ui.add_space(16.0);
                }
                wrapped(ui, inner, c.text);
            });
        }
        comparison(ui, &changes.compared);
        ui.add_space(8.0);
        wrapped(
            ui,
            "Nothing has changed yet. \"Confirm and apply\" makes this change. \"Cancel the import\" returns to your \
             choice and changes nothing.",
            c.quiet,
        );
    }

    /// What the export holds, with a box for everything that can be used; and the report, once the
    /// import was applied.
    fn import_choice(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let c = colors(ui);
        let free = self.importing.is_open();
        let importing = &mut self.importing;
        let Some(preview) = &importing.preview else { return };
        if let Some(report) = &importing.report {
            comparison(ui, &report.compared);
            title(ui, "Import report");
            let label = Label::new(RichText::new(&importing.report_text).color(c.text)).wrap();
            ui.add(label.selectable(true)).accessible_name("Import report");
            return;
        }
        let mut changed = false;
        if !preview.keyword_files.is_empty() {
            title(ui, "Keyword list files named in the export");
            for (file, on) in preview.keyword_files.iter().zip(&mut importing.files) {
                let state = match (file.found, file.active) {
                    (false, _) => "   (not there)",
                    (true, Some(true)) => "",
                    (true, Some(false)) => "   (not active in FastPhotoTagger)",
                    (true, None) => "   (not known whether it was active in FastPhotoTagger)",
                };
                changed |= tick(ui, free && file.found, on, &format!("{}{state}", file.path), true).changed();
            }
            let text = "Use only these lists, in place of the lists that are set";
            changed |= tick(ui, free, &mut importing.replace_files, text, true).changed();
        }
        if !preview.fields.is_empty() {
            title(ui, "Fields");
            wrapped(ui, "The ticked ones are used. Their labels can be corrected.", c.quiet);
            let rows = preview.fields.iter().zip(&mut importing.fields);
            for (row, ((field, on), label)) in (1..).zip(rows.zip(&mut importing.labels)) {
                ui.horizontal(|ui| {
                    changed |= tick(ui, free, on, &format!("Use the field {}", field.label), false).changed();
                    let edit = TextEdit::singleline(label)
                        .id(Id::unique("label of an imported field").with(row))
                        .hint_text("Label")
                        .margin(Margin::symmetric(8, 5))
                        .align(egui::Align2::LEFT_CENTER)
                        .desired_width(200.0);
                    let edit = ui.add_enabled(free, edit);
                    changed |= edit.changed();
                    into_view(edit.accessible_name(format!("Label of the field {}", field.label)));
                    let definition = field.legacy();
                    theme::elided(ui, RichText::new(&definition).color(c.text)).on_hover_text(&definition);
                });
                if !field.read_only.is_empty() {
                    ui.horizontal_top(|ui| {
                        ui.add_space(34.0);
                        wrapped(ui, &field.read_only, c.staged);
                    });
                }
            }
            let text = "Use only these fields, in place of the fields that are set";
            changed |= tick(ui, free, &mut importing.replace_fields, text, true).changed();
        }
        if !preview.abbreviations.is_empty() {
            title(ui, "Abbreviations");
            for (one, on) in preview.abbreviations.iter().zip(&mut importing.abbreviations) {
                let problem = match one.problem.as_str() {
                    "" => String::new(),
                    why => format!("   (cannot be used: {why})"),
                };
                let text = format!("{} → {}{problem}", one.short, one.long);
                changed |= tick(ui, free && one.problem.is_empty(), on, &text, true).changed();
            }
            let text = "Use only these abbreviations, in place of the ones that are set";
            changed |= tick(ui, free, &mut importing.replace_abbreviations, text, true).changed();
        }
        if !preview.suggestions.is_empty() {
            title(ui, "Suggested keywords");
            let text = match preview.suggestions.len() {
                1 => "Suggest the keyword that FastPhotoTagger suggested (1, in ".to_string(),
                n => format!("Suggest the keywords that FastPhotoTagger suggested ({n}, in "),
            };
            let text = format!("{text}{})", preview.suggestions_file);
            changed |= tick(ui, free, &mut importing.suggestions, &text, true).changed();
        }
        if !preview.slideshow.is_empty() {
            title(ui, "Slideshow");
            let usable = preview.slideshow_usable();
            let text = "Use FastPhotoTagger's slideshow settings, in place of the ones that are set";
            changed |= tick(ui, free && usable, &mut importing.slideshow, text, true).changed();
            for setting in &preview.slideshow {
                let problem = match setting.value {
                    Some(_) => String::new(),
                    None => format!("   (cannot be used: {})", setting.problem),
                };
                ui.horizontal_top(|ui| {
                    ui.add_space(24.0);
                    wrapped(ui, &format!("{}: {}{problem}", setting.what, setting.legacy), c.text);
                });
            }
        }
        listed(ui, "Found and not used; problems", &importing.notes);
        let title = "Settings that are kept in the import report and not used";
        listed(ui, title, &importing.kept);
        if changed {
            acts.push(Act::Changed);
        }
    }
}

fn title(ui: &mut Ui, text: &str) {
    ui.add_space(8.0);
    ui.label(theme::strong(text, BODY));
}

fn wrapped(ui: &mut Ui, text: &str, ink: Color32) {
    ui.add(Label::new(RichText::new(text).color(ink)).wrap());
}

/// Lines that are only read, under a title.
fn listed(ui: &mut Ui, text: &str, lines: &[String]) {
    if lines.is_empty() {
        return;
    }
    let c = colors(ui);
    title(ui, text);
    for line in lines {
        wrapped(ui, line, c.quiet);
    }
}

/// What takes the keyboard is brought into view.
fn into_view(response: Response) -> Response {
    if response.gained_focus() {
        response.scroll_to_me(None);
    }
    response
}

/// A box that can be ticked, with its name beside it where it is shown.
pub(crate) fn tick(ui: &mut Ui, enabled: bool, on: &mut bool, name: &str, shown: bool) -> Response {
    const BOX: f32 = 16.0;
    const GAP: f32 = 8.0;
    let c = colors(ui);
    let ink = if enabled { c.text } else { c.disabled };
    let text = shown.then(|| {
        let width = (ui.available_width() - BOX - GAP).max(40.0);
        let font = FontId::new(BODY, FontFamily::Proportional);
        ui.painter().layout(name.to_string(), font, ink, width)
    });
    let text_size = text.as_ref().map_or(Vec2::ZERO, |text| text.size() + vec2(GAP, 0.0));
    let size = vec2(BOX + text_size.x, (text_size.y + 8.0).max(26.0));
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, mut response) = ui.allocate_exact_size(size, sense);
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    response.widget_info(|| WidgetInfo::selected(Role::CheckBox, enabled, *on, name));
    if response.hovered() && enabled || response.has_focus() {
        ui.painter().rect_filled(rect.expand2(vec2(4.0, 0.0)), 5.0, c.hover);
    }
    if response.has_focus() {
        let edge = Stroke::new(1.5, c.accent);
        ui.painter()
            .rect_stroke(rect.expand2(vec2(4.0, 0.0)), 5.0, edge, StrokeKind::Inside);
    }
    let at = Rect::from_center_size(pos2(rect.left() + BOX / 2.0, rect.center().y), Vec2::splat(BOX));
    theme::paint_tick(ui.painter(), at, *on, false, enabled, c);
    if let Some(text) = text {
        let top = rect.center().y - text.size().y / 2.0;
        ui.painter().galley(pos2(rect.left() + BOX + GAP, top), text, ink);
    }
    into_view(response)
}

/// FPT's settings next to FastTagger's, to read (SPEC.md §3.10: "A read-only comparison shows the legacy
/// settings beside the imported ones").
fn comparison(ui: &mut Ui, rows: &[Compared]) {
    if rows.is_empty() {
        return;
    }
    let c = colors(ui);
    title(ui, "FastPhotoTagger's settings next to FastTagger's after the import");
    let row = |ui: &mut Ui, cells: [RichText; 4]| {
        ui.columns(4, |columns| {
            for (column, cell) in columns.iter_mut().zip(cells) {
                column.with_layout(Layout::top_down(Align::Min), |ui| ui.add(Label::new(cell).wrap()));
            }
        });
        theme::rule(ui);
    };
    let heads = ["Setting", "In FastPhotoTagger", "In FastTagger", "Note"];
    row(ui, heads.map(|text| theme::strong(text, SMALL).color(c.quiet)));
    for one in rows {
        row(
            ui,
            [
                RichText::new(&one.what).color(c.text),
                RichText::new(&one.legacy).color(c.text),
                RichText::new(&one.now).color(c.text),
                RichText::new(&one.note).color(c.quiet),
            ],
        );
    }
}
