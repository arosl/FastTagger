//! About and Diagnostics (SPEC.md §3.2, §14.3, §18.4): what this build is, its licence and those of what
//! is in it, where its state is, and the self-test.

use crate::app::{App, Page};
use crate::pages::head;
use crate::text::size_text;
use crate::theme::{self, SMALL, TITLE, colors};
use crate::worker::Cmd;
use eframe::egui::{self, ScrollArea, Ui};
use fasttagger_core::engine::{Check, CheckResult, SelfTest};

#[derive(Default)]
pub struct AboutPage {
    /// The metadata backend, the store and the counters, one fact per line.
    facts: Vec<String>,
    checks: Vec<Check>,
    /// How the self-test ended, or why it did not run.
    note: String,
    passed: bool,
    running: bool,
    /// What draws the window, and why where it is not the first choice; empty without a native window.
    drawn_with: String,
}

impl AboutPage {
    pub fn facts(&self) -> &[String] {
        &self.facts
    }

    /// The checks of the self-test.
    pub fn checks(&self) -> &[Check] {
        &self.checks
    }

    pub fn note(&self) -> &str {
        &self.note
    }

    /// The self-test is running.
    pub fn is_running(&self) -> bool {
        self.running
    }

    pub(crate) fn tested(&mut self, report: SelfTest) {
        self.running = false;
        self.passed = report.passed();
        self.note = if self.passed {
            "The self-test passed."
        } else {
            "The self-test did not pass."
        }
        .to_string();
        self.checks = report.checks;
    }
}

impl App {
    /// What the About page shows.
    pub fn about(&self) -> &AboutPage {
        &self.about
    }

    /// Says on the About page what draws the window (the native window's start does).
    pub fn drawn_with(&mut self, how: String) {
        self.about.drawn_with = how;
    }

    pub(crate) fn open_about(&mut self) {
        self.about = AboutPage {
            running: self.about.running,
            drawn_with: std::mem::take(&mut self.about.drawn_with),
            ..AboutPage::default()
        };
        if let Err(why) = self.try_send(Cmd::Diagnostics) {
            self.about.facts = vec![why];
        }
    }

    pub(crate) fn diagnostics_arrived(&mut self, mut facts: Vec<String>) {
        let stats = self.picture_stats();
        facts.push(format!(
            "Thumbnails: {} decoded, {} shown from memory, {} from the disk cache, {} could not be shown, {} requests \
             dropped. {} of pictures in memory, {}.",
            stats.decoded,
            stats.from_memory,
            stats.from_disk,
            stats.failed,
            stats.dropped,
            size_text(stats.memory_bytes),
            match stats.disk_bytes {
                Some(bytes) => format!("{} in the disk cache", size_text(bytes)),
                None => "no disk cache in use".to_string(),
            }
        ));
        if !self.about.drawn_with.is_empty() {
            facts.push(self.about.drawn_with.clone());
        }
        self.about.facts = facts;
    }

    fn run_selftest(&mut self) {
        self.about.note.clear();
        self.about.checks.clear();
        match self.try_send(Cmd::SelfTest) {
            Ok(()) => self.about.running = true,
            Err(why) => {
                self.about.passed = false;
                self.about.note = format!("The self-test did not run: {why}");
            }
        }
    }

    pub(crate) fn about_page(&mut self, ui: &mut Ui) {
        let mut run = false;
        let page = &self.about;
        let back = head(ui, "About FastTagger", |_| {});
        ScrollArea::vertical().id_salt("about").auto_shrink(false).show(ui, |ui| {
            let c = colors(ui);
            let wrapped = |ui: &mut Ui, text: &str| {
                ui.add(egui::Label::new(egui::RichText::new(text).color(c.text)).wrap());
            };
            ui.label(theme::strong(
                format!("FastTagger {}", env!("CARGO_PKG_VERSION")),
                TITLE,
            ));
            wrapped(
                ui,
                "A standalone app for tagging photo metadata. It reads and writes the metadata itself, and it needs \
                 and starts no other program for it.",
            );
            ui.add_space(10.0);
            ui.label(theme::strong("Licences", SMALL).color(c.quiet));
            wrapped(ui, "FastTagger is free software under the MIT licence.");
            wrapped(
                ui,
                "The window is made with egui (MIT or Apache-2.0), and its font is Roboto (Apache-2.0). The software \
                 of others in it, with the licence texts, is listed in the file THIRD_PARTY_LICENSES that comes with \
                 the application.",
            );
            ui.add_space(10.0);
            ui.label(theme::strong("Diagnostics", SMALL).color(c.quiet));
            for fact in &page.facts {
                wrapped(ui, fact);
            }
            ui.add_space(10.0);
            ui.label(theme::strong("Self-test", SMALL).color(c.quiet));
            wrapped(
                ui,
                "The self-test checks the store, and one complete write on a picture that it generates itself. It \
                 never touches a photo.",
            );
            ui.horizontal(|ui| {
                let text = if page.running {
                    "The self-test is running…"
                } else {
                    "Run the self-test"
                };
                let button = theme::button(ui, text, !page.running).accessible_name("Run the self-test");
                if button.gained_focus() {
                    button.scroll_to_me(None);
                }
                run = button.clicked();
                if page.running {
                    ui.spinner();
                }
                if !page.note.is_empty() {
                    let ink = if page.passed { c.written } else { c.problem };
                    ui.label(theme::strong(&page.note, theme::BODY).color(ink));
                }
            });
            for check in &page.checks {
                let (result, ink, ground) = match check.result {
                    CheckResult::Pass => ("PASS", c.written, c.written_ground),
                    CheckResult::Fail => ("FAIL", c.problem, c.problem_ground),
                    CheckResult::NotRun => ("NOT_RUN", c.staged, c.staged_ground),
                };
                ui.horizontal_wrapped(|ui| {
                    theme::pill(ui, result, ink, ground);
                    ui.label(theme::strong(&check.name, theme::BODY));
                    ui.label(egui::RichText::new(&check.detail).color(c.text));
                });
            }
        });
        if back {
            self.open_page(Page::Browse);
        } else if run {
            self.run_selftest();
        }
    }
}
