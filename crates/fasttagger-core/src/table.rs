//! The tables of Inspect and Compare (FPT's "Inspect Metadata" and "Compare Metadata"): their
//! data, and searching, replacing and counting in it. Reading and staging are in
//! [`crate::engine`].
//!
//! Every field is shown and searched; only keyword fields are changed (an `INTENTIONAL_DIFFERENCE`: FPT edits
//! every writable tag there).

use crate::model::{FieldValue, Reason};
use crate::plan;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

/// A field that a table can show.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TableField {
    pub field_id: String,
    pub label: String,
    /// Why the field is read-only in every photo, if so: it does not hold keywords, or its
    /// mapping is not verified.
    pub read_only: Option<String>,
}

/// What one photo holds in one field, its staged edits included.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TableCell {
    pub value: FieldValue,
    /// Staged edits are in the value; the photo does not hold them yet.
    pub staged: bool,
    /// Why this cell cannot be edited, if so.
    pub read_only: Option<String>,
    /// The photo could not be read; the value says why.
    pub unreadable: bool,
}

/// Inspect: one field of many photos.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FieldTable {
    /// The fields to choose from, in the order of the settings.
    pub fields: Vec<TableField>,
    /// The place of the one that is shown; `None` when there are no fields.
    pub shown: Option<usize>,
    /// One for each photo, in the order in which the photos were named.
    pub cells: Vec<TableCell>,
}

/// One tag of a comparison, as the photos have it on disk. Read-only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ComparedTag {
    pub group: String,
    pub tag: String,
    /// One for each photo; `None` where the photo does not have the tag.
    pub values: Vec<Option<String>>,
    /// What each value means, where the standard gives it a meaning ([`crate::meanings`]).
    pub meanings: Vec<Option<String>>,
}

/// Compare: everything that a few photos hold, side by side.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Comparison {
    /// Each field of the settings, with one cell for each photo.
    pub fields: Vec<(TableField, Vec<TableCell>)>,
    /// Each tag of the files, by group and tag.
    pub tags: Vec<ComparedTag>,
}

/// What a cell is changed to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum CellEntry {
    /// Typed or pasted: an entry like one of the panel, with `+++` and `---`.
    Typed(String),
    /// The value of another photo.
    Copied(Vec<String>),
    /// What a search and replace made of the value that the cell showed. In a field whose tags
    /// hold different lists it changes each tag's own list, as `---` and `+++` do.
    Replaced(Vec<String>),
}

impl CellEntry {
    /// The entry as a cell shows it.
    pub fn text(&self) -> String {
        match self {
            CellEntry::Typed(text) => text.clone(),
            CellEntry::Copied(items) | CellEntry::Replaced(items) => plan::display(&FieldValue::List(items.clone())),
        }
    }
}

/// One changed cell, to be staged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CellEdit {
    pub photo: PathBuf,
    pub field_id: String,
    /// The value that the cell showed when it was changed. If the photo holds another one by now
    /// (its staged edits included), nothing is staged for it.
    pub shown: FieldValue,
    pub entry: CellEntry,
}

/// What became of one changed cell.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", content = "reason", rename_all = "snake_case")]
pub enum CellOutcome {
    Staged,
    /// The photo holds this already.
    Unchanged,
    NotStaged(Reason),
}

/// A text that is searched for: without regard to case (FPT: "Search is case insensitive"). In a
/// list, each item is searched with the semicolon that it is shown with, so that `dog;` finds the
/// keyword and not the beginning of a longer one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Needle {
    text: String,
    lower: String,
}

impl Needle {
    pub fn new(text: &str) -> Needle {
        Needle {
            text: text.to_string(),
            lower: text.trim().to_lowercase(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.lower.is_empty()
    }

    /// Whether a text holds it.
    pub fn is_in_text(&self, text: &str) -> bool {
        !self.is_empty() && text.to_lowercase().contains(&self.lower)
    }

    /// Whether a value holds it. What cannot be shown holds nothing.
    pub fn is_in(&self, value: &FieldValue) -> bool {
        match value {
            FieldValue::Missing | FieldValue::Unsupported(_) => false,
            FieldValue::Text(text) => self.is_in_text(text),
            FieldValue::List(items) => items.iter().any(|item| self.is_in_text(&format!("{item};"))),
        }
    }

    /// The list with this text replaced (FPT: "Replace and Replace All are case sensitive"), or
    /// `None` when it is not in it, or nothing changes. It is replaced in each keyword by itself,
    /// so that no two keywords become one; an item that becomes several (`a; b`) is several.
    ///
    /// A keyword with a semicolon inside is left as it is: shown as text, it is not one keyword.
    pub fn replaced(&self, items: &[String], with: &str) -> Option<Vec<String>> {
        let search = self.text.trim();
        if search.is_empty() {
            return None;
        }
        let with = plan::line_breaks_to_spaces(with);
        let with = with.trim();
        let mut after = Vec::new();
        for item in items {
            let shown = format!("{item};");
            if item.contains(';') || !shown.contains(search) {
                after.push(item.clone());
                continue;
            }
            let new = shown.replace(search, with);
            let new = new.split(';').map(str::trim).filter(|new| !new.is_empty());
            after.extend(new.map(str::to_string));
        }
        (after != items).then(|| plan::dedupe(after))
    }
}

/// How often each word is in the values: each item of a list, with its semicolon, and each word of
/// a text (FPT's word frequency table). In alphabetical order, without regard to case.
pub fn word_counts<'a>(values: impl Iterator<Item = &'a FieldValue>) -> Vec<(String, usize)> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut count = |word: String| *counts.entry(word).or_default() += 1;
    for value in values {
        match value {
            FieldValue::Missing | FieldValue::Unsupported(_) => {}
            FieldValue::Text(text) => text.split_whitespace().for_each(|word| count(word.to_string())),
            FieldValue::List(items) => items.iter().for_each(|item| count(format!("{item};"))),
        }
    }
    let mut words: Vec<(String, usize)> = counts.into_iter().collect();
    words.sort_by_cached_key(|(word, _)| (word.to_lowercase(), word.clone()));
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    #[test]
    fn search_minds_no_case_and_replace_does() {
        let value = FieldValue::List(list(&["Wild", "wild boar"]));
        assert!(Needle::new("WILD;").is_in(&value));
        assert!(!Needle::new("oar b").is_in(&value));
        assert!(
            !Needle::new("wild; wild").is_in(&value),
            "keywords are searched one by one"
        );
        assert!(!Needle::new(" ").is_in(&value));
        assert!(!Needle::new("why").is_in(&FieldValue::Unsupported("why not".to_string())));
        let items = list(&["Wild", "wild boar"]);
        assert_eq!(
            Needle::new("wild").replaced(&items, "tame"),
            Some(list(&["Wild", "tame boar"]))
        );
        assert_eq!(Needle::new("wild;").replaced(&items, "tame;"), None);
        assert_eq!(Needle::new("").replaced(&items, "x"), None);
    }

    #[test]
    fn a_replacement_stays_inside_its_keyword() {
        let items = list(&["wild", "seal", "mammal"]);
        let replaced = |search: &str, with: &str| Needle::new(search).replaced(&items, with);
        // Without the semicolon too: "feral seal" would be one keyword out of two.
        assert_eq!(replaced("wild;", "feral"), Some(list(&["feral", "seal", "mammal"])));
        assert_eq!(replaced("wild;", ""), Some(list(&["seal", "mammal"])));
        assert_eq!(
            replaced("wild", "a; b"),
            Some(list(&["a", "b", "seal", "mammal"])),
            "several keywords in place of one"
        );
        assert_eq!(
            replaced("wild", "seal"),
            Some(list(&["seal", "mammal"])),
            "no keyword twice"
        );
        assert_eq!(
            replaced("wild", "two\r\nlines"),
            Some(list(&["two lines", "seal", "mammal"]))
        );
        assert_eq!(replaced("wild", "wild"), None);
        // A repeated keyword elsewhere is not a reason to change a list.
        let twice = list(&["a", "a"]);
        assert_eq!(Needle::new("b").replaced(&twice, "c"), None);
        // A keyword that is several when it is typed stays what it is.
        let odd = list(&["a;b", "b"]);
        assert_eq!(Needle::new("b").replaced(&odd, "c"), Some(list(&["a;b", "c"])));
    }

    #[test]
    fn words_are_counted_as_they_are_shown() {
        let values = [
            FieldValue::List(list(&["zoo", "Ape"])),
            FieldValue::List(list(&["zoo"])),
            FieldValue::Text("two zoo words".to_string()),
            FieldValue::Missing,
            FieldValue::Unsupported("no words".to_string()),
        ];
        let words = word_counts(values.iter());
        let words: Vec<(&str, usize)> = words.iter().map(|(word, count)| (word.as_str(), *count)).collect();
        assert_eq!(words, [("Ape;", 1), ("two", 1), ("words", 1), ("zoo", 1), ("zoo;", 2)]);
    }
}
