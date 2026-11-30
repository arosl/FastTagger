//! The state of the Search page without its window: the rows as they are typed, and the sentences that
//! say what the index holds and what a search found. No toolkit is used here; the page is
//! [`crate::search_page`].

use crate::text::photos;
use fasttagger_core::engine::{Engine, KeptSearches};
use fasttagger_core::search::{
    Entry, FILE_DATE, FILE_PATH, IndexStatus, Join, Search, SearchResult, Term, UpdateEvent, UpdateProgress,
    UpdateReport,
};

/// What a search page shows besides its rows.
#[derive(Debug, Clone, Default)]
pub struct SearchPage {
    pub status: IndexStatus,
    pub kept: KeptSearches,
    /// The fields that can be searched: ID and label.
    pub fields: Vec<(String, String)>,
    /// The folders that the index holds, as the settings have them.
    pub folders: usize,
    /// An update is running now.
    pub updating: bool,
}

impl SearchPage {
    /// What the page shows now. `updating`: an update of the index is running.
    pub fn of(engine: &Engine, updating: bool) -> fasttagger_core::Result<SearchPage> {
        Ok(SearchPage {
            status: engine.index_status()?,
            kept: engine.kept_searches()?,
            fields: engine
                .fields()
                .iter()
                .map(|field| (field.id.clone(), field.label.clone()))
                .collect(),
            folders: engine.settings().repositories.len(),
            updating,
        })
    }
}

/// One term of the page: the rows in the order they are shown, with the text of each.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TermDraft {
    /// Joined to the term before it with OR (and with AND otherwise).
    pub or: bool,
    pub texts: Vec<(String, String)>,
}

/// The labels of the rows that every term has besides the fields.
pub const PATH_LABEL: &str = "File path";
pub const DATE_LABEL: &str = "File date (GMT)";

/// The rows of a term in the order of the page: the fields, then the two others. Each is an ID and
/// a label.
pub fn rows(fields: &[(String, String)]) -> Vec<(String, String)> {
    let mut rows = fields.to_vec();
    rows.push((FILE_PATH.to_string(), PATH_LABEL.to_string()));
    rows.push((FILE_DATE.to_string(), DATE_LABEL.to_string()));
    rows
}

/// A term without text for every row.
fn blank_term(rows: &[(String, String)], or: bool) -> TermDraft {
    TermDraft {
        or,
        texts: rows.iter().map(|(id, _)| (id.clone(), String::new())).collect(),
    }
}

/// The terms of the page.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Draft {
    pub terms: Vec<TermDraft>,
}

impl Draft {
    pub fn new(rows: &[(String, String)]) -> Draft {
        Draft {
            terms: vec![blank_term(rows, false)],
        }
    }

    /// The rows with their texts, for a search. The IDs of the texts are those of the page's rows.
    pub fn search(&self) -> Search {
        let terms = self
            .terms
            .iter()
            .map(|term| Term {
                join: if term.or { Join::Or } else { Join::And },
                entries: term
                    .texts
                    .iter()
                    .filter(|(_, text)| !text.trim().is_empty())
                    .map(|(field, text)| Entry {
                        field: field.clone(),
                        text: text.clone(),
                    })
                    .collect(),
            })
            .filter(|term| !term.entries.is_empty())
            .collect();
        Search { terms }
    }

    /// The page shows a search. Rows that the page does not have (a field that is not there any
    /// more) are dropped, and their labels or IDs are returned.
    pub fn load(search: &Search, rows: &[(String, String)]) -> (Draft, Vec<String>) {
        let mut dropped = Vec::new();
        let mut terms: Vec<TermDraft> = Vec::new();
        for term in &search.terms {
            let mut draft = blank_term(rows, term.join == Join::Or && !terms.is_empty());
            for entry in &term.entries {
                match draft.texts.iter_mut().find(|(id, _)| *id == entry.field) {
                    Some((_, text)) => *text = entry.text.clone(),
                    None => dropped.push(entry.field.clone()),
                }
            }
            terms.push(draft);
        }
        if terms.is_empty() {
            terms.push(blank_term(rows, false));
        }
        (Draft { terms }, dropped)
    }

    /// The rows have changed (the fields were edited): the texts stay with their fields.
    pub fn with_rows(&self, rows: &[(String, String)]) -> Draft {
        Draft {
            terms: self
                .terms
                .iter()
                .map(|term| {
                    let mut now = blank_term(rows, term.or);
                    for (id, text) in &mut now.texts {
                        if let Some((_, old)) = term.texts.iter().find(|(old, _)| old == id) {
                            *text = old.clone();
                        }
                    }
                    now
                })
                .collect(),
        }
    }

    /// Adds a term without text after the others.
    pub fn add_term(&mut self, rows: &[(String, String)]) {
        self.terms.push(blank_term(rows, false));
    }

    /// Removes a term; the last one stays and is emptied instead.
    pub fn remove_term(&mut self, at: usize, rows: &[(String, String)]) {
        if self.terms.len() > 1 && at < self.terms.len() {
            self.terms.remove(at);
            if let Some(first) = self.terms.first_mut() {
                first.or = false;
            }
        } else {
            self.terms = vec![blank_term(rows, false)];
        }
    }
}

/// One line for a search, as the lists of recent and saved searches show it.
pub fn summary(search: &Search, rows: &[(String, String)]) -> String {
    let label = |id: &str| {
        rows.iter()
            .find(|(row, _)| row == id)
            .map_or_else(|| id.to_string(), |(_, label)| label.clone())
    };
    let mut line = String::new();
    for (at, term) in search.terms.iter().enumerate() {
        if at > 0 {
            line.push_str(if term.join == Join::Or { " OR " } else { " AND " });
        }
        let parts: Vec<String> = term
            .entries
            .iter()
            .map(|entry| format!("{}: {}", label(&entry.field), entry.text.trim()))
            .collect();
        line.push_str(&parts.join(", "));
    }
    const LONGEST: usize = 90;
    if line.chars().count() > LONGEST {
        let mut short: String = line.chars().take(LONGEST - 1).collect();
        short.push('…');
        return short;
    }
    line
}

/// What the page says of the index.
pub fn index_note(page: &SearchPage) -> String {
    if page.folders == 0 {
        return "No search folders. Add them in Settings, under \"Search folders\".".to_string();
    }
    let folders = if page.folders == 1 { "1 folder" } else { "{n} folders" }.replace("{n}", &page.folders.to_string());
    let mut note = format!("Index: {} in {folders}", photos(page.status.photos));
    match page.status.updated_ms {
        None => note.push_str(", never updated. Press Update Index."),
        Some(_) if page.status.out_of_date => {
            note.push_str(". The fields changed since it was made: press Update Index.");
        }
        Some(_) => note.push('.'),
    }
    if page.status.unreadable > 0 {
        note.push_str(&format!(
            " {} could not be read.",
            match page.status.unreadable {
                1 => "1 photo".to_string(),
                n => format!("{n} photos"),
            }
        ));
    }
    note
}

/// What a running update has to say.
pub fn progress_note(at: &UpdateProgress) -> String {
    if at.folder.is_empty() {
        return "Updating the index…".to_string();
    }
    format!(
        "Updating the index: {} found, {} read. {}",
        photos(at.found),
        photos(at.read),
        at.folder
    )
}

/// What an update did, as a sentence. The first of its problems are named.
pub fn update_note(report: &UpdateReport) -> String {
    let mut note = format!(
        "The index holds {}. {} read",
        photos(report.photos),
        match report.read {
            0 => "Nothing had to be".to_string(),
            n => format!("{} {}", photos(n), if n == 1 { "was" } else { "were" }),
        }
    );
    if report.removed > 0 {
        note.push_str(&format!(", {} removed because they are gone", photos(report.removed)));
    }
    note.push_str(&format!(" in {:.1} seconds.", report.elapsed_ms as f64 / 1000.0));
    if report.cancelled {
        note.push_str(" The update was stopped. Run it again to continue.");
    }
    if report.unreadable_count > 0 {
        note.push_str(&format!(" {} could not be read", photos(report.unreadable_count)));
        if let Some(first) = report.unreadable.first() {
            note.push_str(&format!(", the first of them {} ({})", first.path, first.reason));
        }
        note.push('.');
    }
    if report.skipped > 0 {
        note.push_str(&format!(
            " {} left out: links, and names that are not Unicode.",
            match report.skipped {
                1 => "1 file was".to_string(),
                n => format!("{n} files were"),
            }
        ));
    }
    for problem in report.folders.iter().take(3) {
        note.push_str(&format!(
            " The folder {} was not read: {}.",
            problem.path, problem.reason
        ));
    }
    note
}

/// What an event of the update has to say; `None` where it says nothing.
pub fn event_note(event: &UpdateEvent) -> Option<String> {
    match event {
        UpdateEvent::Progress(at) => Some(progress_note(at)),
        UpdateEvent::Finished(Ok(report)) => Some(update_note(report)),
        UpdateEvent::Finished(Err(e)) => Some(format!("The index was not updated: {}", e.message)),
    }
}

/// What a search found, as a sentence.
pub fn result_note(result: &SearchResult) -> String {
    let mut note = match result.photos.len() {
        0 => "No photos found".to_string(),
        n => format!("{} found", photos(n)),
    };
    note.push_str(&format!(" in {}.", photos(result.searched)));
    if result.unknown > 0 {
        note.push_str(&format!(
            " {} left out, because a value that the search asks for could not be read in them.",
            match result.unknown {
                1 => "1 photo was".to_string(),
                n => format!("{n} photos were"),
            }
        ));
    }
    if result.unreadable > 0 {
        note.push_str(&format!(
            " {} of the index could not be read and are never found.",
            match result.unreadable {
                1 => "1 photo".to_string(),
                n => format!("{n} photos"),
            }
        ));
    }
    note
}

#[cfg(test)]
mod tests {
    use super::*;

    fn some_rows() -> Vec<(String, String)> {
        rows(&[
            ("keywords".to_string(), "Keywords".to_string()),
            ("title".to_string(), "Title".to_string()),
        ])
    }

    #[test]
    fn a_draft_gives_the_rows_with_text_and_loads_them_back() {
        let rows = some_rows();
        assert_eq!(rows.len(), 4);
        let mut draft = Draft::new(&rows);
        assert!(draft.search().is_empty());
        draft.terms[0].texts[0].1 = "dog".to_string();
        draft.add_term(&rows);
        draft.terms[1].or = true;
        draft.terms[1].texts[1].1 = "  ".to_string();
        draft.terms[1].texts[2].1 = "/photos".to_string();
        let search = draft.search();
        assert_eq!(search.terms.len(), 2);
        assert_eq!(
            search.terms[0].entries,
            [Entry {
                field: "keywords".into(),
                text: "dog".into()
            }]
        );
        assert_eq!(search.terms[1].join, Join::Or);
        assert_eq!(search.terms[1].entries[0].field, FILE_PATH);
        let (loaded, dropped) = Draft::load(&search, &rows);
        assert_eq!(loaded.search(), search);
        assert!(dropped.is_empty());

        // A field that is not there any more is dropped and named.
        let (_, dropped) = Draft::load(&search, &rows[1..]);
        assert_eq!(dropped, ["keywords"]);

        // Terms go; the last one is emptied.
        let mut draft = loaded;
        draft.remove_term(0, &rows);
        assert_eq!(draft.terms.len(), 1);
        assert!(!draft.terms[0].or, "the first term is joined to nothing");
        draft.remove_term(0, &rows);
        assert!(draft.search().is_empty());

        // New rows keep the texts of the fields that stay.
        let mut draft = Draft::new(&rows);
        draft.terms[0].texts[1].1 = "Zulu".to_string();
        let moved = draft.with_rows(&rows[1..]);
        assert_eq!(moved.terms[0].texts[0], ("title".to_string(), "Zulu".to_string()));
    }

    #[test]
    fn the_sentences_say_what_was_found_and_what_is_missing() {
        let result = SearchResult {
            photos: vec!["/a/b.jpg".into()],
            searched: 10,
            unknown: 1,
            unreadable: 2,
        };
        let note = result_note(&result);
        assert_eq!(
            note,
            "1 photo found in 10 photos. 1 photo was left out, because a value that the search asks for could not be read in them. 2 photos of the index could not be read and are never found."
        );
        let mut page = SearchPage {
            status: IndexStatus::default(),
            kept: KeptSearches::default(),
            fields: Vec::new(),
            folders: 0,
            updating: false,
        };
        assert!(index_note(&page).starts_with("No search folders."));
        page.folders = 2;
        page.status.photos = 3;
        assert!(index_note(&page).contains("never updated"));
        page.status.updated_ms = Some(1);
        assert_eq!(index_note(&page), "Index: 3 photos in 2 folders.");
        page.status.out_of_date = true;
        assert!(index_note(&page).contains("The fields changed"));
        let report = UpdateReport {
            photos: 5,
            read: 2,
            removed: 1,
            elapsed_ms: 1500,
            ..UpdateReport::default()
        };
        assert_eq!(
            update_note(&report),
            "The index holds 5 photos. 2 photos were read, 1 photo removed because they are gone in 1.5 seconds."
        );
        let rows = some_rows();
        let search = Draft::load(
            &Search {
                terms: vec![
                    Term {
                        join: Join::And,
                        entries: vec![Entry {
                            field: "keywords".into(),
                            text: "dog cat".into(),
                        }],
                    },
                    Term {
                        join: Join::Or,
                        entries: vec![Entry {
                            field: FILE_PATH.into(),
                            text: "x".into(),
                        }],
                    },
                ],
            },
            &rows,
        )
        .0
        .search();
        assert_eq!(summary(&search, &rows), "Keywords: dog cat OR File path: x");
    }
}
