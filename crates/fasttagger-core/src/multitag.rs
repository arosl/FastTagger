//! The lists of the MultiTagger (FPT's MultiTagger and its Save Lists, SPEC.md §3.2): a matrix of
//! boxes with one column per list, and the file that holds the lists, as FPT 4.3 writes it:
//!
//! ```text
//! [IPTC:KEYWORDS]
//!  [animal]
//!   dog
//! ```
//!
//! A tag, below it the lists of the fields with that tag, and below each list its values. The file
//! is only ever written by [`save`], when the user says so.

use crate::engine::{LARGEST_LIST, SelectionField};
use crate::fsops;
use crate::keywords::{self, Diagnostic, Kind, Tick};
use crate::model::{EditAction, Error, ErrorKind, FieldValue, Result, new_id};
use crate::plan::TagKind;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};

/// The name of the file, FPT's and ours.
pub const FILE: &str = "multikeywords.txt";

/// One list: a column of the matrix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Column {
    /// The tag of the field that the values go to, as the file names it.
    pub tag: String,
    /// The name of the list. It is a value too: the first box of its column.
    pub category: String,
    pub values: Vec<String>,
}

/// The lists as a file holds them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Lists {
    pub path: PathBuf,
    pub columns: Vec<Column>,
    /// What in the file is no list of this kind. While there is something, the file is not written:
    /// it would be lost.
    pub problems: Vec<Diagnostic>,
    /// The SHA-256 of the file. `None` while there is no file.
    pub sha256: Option<String>,
}

/// One box of the matrix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Cell {
    pub text: String,
    /// `Partial`: some of the photos hold the value.
    pub tick: Tick,
    pub enabled: bool,
    /// The value is in the list. `false` for a value that only the photos hold.
    pub listed: bool,
}

impl Column {
    /// The field that the list is for, among the fields of the panel.
    pub fn field<'a>(&self, fields: &'a [SelectionField]) -> Option<&'a SelectionField> {
        let same = |tag: &String| tag.trim().eq_ignore_ascii_case(self.tag.trim());
        fields.iter().find(|field| field.tags.iter().any(same))
    }

    /// Its values as the matrix shows them: its name first.
    fn shown(&self) -> impl Iterator<Item = &String> {
        std::iter::once(&self.category).chain(&self.values)
    }
}

/// A value as it goes into a list, or why it cannot: a line of the file could not hold it.
pub fn list_value(text: &str) -> std::result::Result<String, String> {
    let text = text.trim();
    let enclosed = |open, close| text.starts_with(open) && text.ends_with(close);
    if text.is_empty() {
        Err("Type a value first.".to_string())
    } else if text.chars().any(char::is_control) {
        Err("A value in a list cannot hold a line break, a tab or another control character.".to_string())
    } else if enclosed('[', ']') || enclosed('{', '}') {
        Err("A value in a list cannot stand in brackets or braces.".to_string())
    } else {
        Ok(text.to_string())
    }
}

/// Parses the bytes of a list file. What is no list of this kind is in the diagnostics, with its
/// place; the rest can be ticked all the same.
pub fn parse(name: &str, bytes: &[u8]) -> (Vec<Column>, Vec<Diagnostic>) {
    let mut columns: Vec<Column> = Vec::new();
    let mut problems = Vec::new();
    if let (_, Some(note)) = keywords::decode(bytes) {
        problems.push(Diagnostic {
            file: name.to_string(),
            line: 1,
            column: 1,
            keyword: String::new(),
            cause: note.to_string(),
            error: true,
        });
    }
    let mut tag: Option<String> = None;
    // The list that values go to.
    let mut open: Option<usize> = None;
    for line in keywords::parse(name, bytes).lines {
        let cause = match (line.indent, line.kind) {
            _ if line.text.is_empty() => Some("the name is empty"),
            _ if line.text.chars().any(char::is_control) => Some("the name contains a control character"),
            (0, Kind::Category) => {
                tag = Some(line.text.clone());
                open = None;
                None
            }
            (1, Kind::Category) => match &tag {
                None => Some("a list belongs under a tag; there is none above it"),
                Some(tag)
                    if columns
                        .iter()
                        .any(|other| other.tag.eq_ignore_ascii_case(tag) && other.category == line.text) =>
                {
                    open = None;
                    Some("this list is there twice")
                }
                Some(tag) => {
                    open = Some(columns.len());
                    columns.push(Column {
                        tag: tag.clone(),
                        category: line.text.clone(),
                        values: Vec::new(),
                    });
                    None
                }
            },
            (2, Kind::Keyword) => match open {
                None => Some("a value belongs under a list; there is none above it"),
                Some(at) if columns[at].values.contains(&line.text) => Some("this value is there twice"),
                Some(at) => {
                    columns[at].values.push(line.text.clone());
                    None
                }
            },
            _ => Some("the line is no [tag], no [list] below a tag and no value below a list"),
        };
        if let Some(cause) = cause {
            problems.push(Diagnostic {
                file: name.to_string(),
                line: line.line,
                column: line.indent + 1,
                keyword: line.text,
                cause: cause.to_string(),
                error: true,
            });
        }
    }
    (columns, problems)
}

/// The lists in the order of the file: those of one tag together, as FPT has them.
fn in_file_order(columns: &[Column]) -> Vec<Column> {
    let mut ordered: Vec<Column> = Vec::with_capacity(columns.len());
    for column in columns {
        let of_tag = |other: &Column| other.tag.eq_ignore_ascii_case(&column.tag);
        let at = ordered.iter().rposition(of_tag).map_or(ordered.len(), |last| last + 1);
        // One spelling of the tag: the first.
        let tag = ordered
            .iter()
            .find(|other| of_tag(other))
            .map_or(&column.tag, |other| &other.tag);
        let column = Column {
            tag: tag.clone(),
            ..column.clone()
        };
        ordered.insert(at, column);
    }
    ordered
}

fn serialise(columns: &[Column]) -> String {
    let mut text = String::new();
    let mut tag: Option<&str> = None;
    for column in columns {
        if tag != Some(column.tag.as_str()) {
            if tag.is_some() {
                text.push('\n');
            }
            text.push_str(&format!("[{}]\n", column.tag));
            tag = Some(&column.tag);
        }
        text.push_str(&format!(" [{}]\n", column.category));
        for value in &column.values {
            text.push_str(&format!("  {value}\n"));
        }
    }
    if tag.is_some() {
        text.push('\n');
    }
    text
}

/// Reads the lists of a file. A file that is not there holds no list.
pub fn read(path: &Path) -> Result<Lists> {
    let failed = |e: std::io::Error| Error::io("The lists cannot be read", path, &e);
    let mut lists = Lists {
        path: path.to_path_buf(),
        columns: Vec::new(),
        problems: Vec::new(),
        sha256: None,
    };
    let found = match std::fs::metadata(path) {
        Ok(found) => found,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(lists),
        Err(e) => return Err(failed(e)),
    };
    if !found.is_file() || found.len() > LARGEST_LIST {
        return Err(Error::invalid("This is not a list file of a usable size").at(path));
    }
    let bytes = std::fs::read(path).map_err(failed)?;
    (lists.columns, lists.problems) = parse(&path.to_string_lossy(), &bytes);
    lists.sha256 = Some(crate::model::hex(&Sha256::digest(&bytes)));
    Ok(lists)
}

/// Where the file that a save replaces is kept: beside it.
pub fn previous(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".previous");
    path.with_file_name(name)
}

/// Save Lists: writes the lists into a new file, reads that again, keeps the file that is there as
/// [`previous`], and puts the new one in its place. `based_on` is the [`Lists::sha256`] that the
/// lists were read with: when the file is another one by now, nothing is written. `lock_dir` is
/// where FastTagger locks the files it replaces.
pub fn save(lock_dir: &Path, path: &Path, based_on: Option<&str>, columns: &[Column]) -> Result<Lists> {
    let columns = in_file_order(columns);
    let text = serialise(&columns);
    let (again, problems) = parse(&path.to_string_lossy(), text.as_bytes());
    if let Some(problem) = problems.first() {
        return Err(Error::invalid(format!(
            "\"{}\" cannot be saved in a list: {}.",
            problem.keyword, problem.cause
        )));
    }
    if again != columns {
        return Err(Error::invalid(
            "The lists cannot be saved: they would not be read again as they are.",
        ));
    }
    let failed = |what: &'static str| move |e: std::io::Error| Error::io(what, path, &e);
    // A file that is reached through a link is written where it is.
    let target = match std::fs::canonicalize(path) {
        Ok(target) => target,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => path.to_path_buf(),
        Err(e) => return Err(failed("The lists were not saved")(e)),
    };
    let Some(_lock) = fsops::lock_writer(lock_dir, &target)? else {
        return Err(Error::new(
            ErrorKind::Conflict,
            "Another FastTagger is saving these lists right now. Nothing was saved.",
        ));
    };
    let there = read(&target)?;
    if there.sha256.as_deref() != based_on {
        return Err(Error::new(
            ErrorKind::Conflict,
            "The list file was changed by something else after it was read here. Nothing was saved. \
             Read the lists again to see what it holds now.",
        ));
    }
    if !there.problems.is_empty() {
        return Err(Error::invalid(
            "The list file holds lines that FastTagger would lose. Nothing was saved.",
        ));
    }
    if std::fs::metadata(&target).is_ok_and(|found| found.permissions().readonly()) {
        return Err(Error::invalid("The list file is write-protected. Nothing was saved."));
    }
    let id = new_id()?;
    let beside = |end: &str| {
        let mut name = std::ffi::OsString::from(".");
        name.push(target.file_name().unwrap_or_default());
        name.push(format!(".{id}.{end}"));
        target.with_file_name(name)
    };
    let (new, kept) = (beside("new"), beside("previous"));
    let saved = put_in_place(&target, &new, &kept, text.as_bytes(), there.sha256.is_some());
    if saved.is_err() {
        // What was made here and did not get its name.
        let _ = std::fs::remove_file(&new);
        let _ = std::fs::remove_file(&kept);
    }
    saved?;
    let mut lists = read(&target)?;
    lists.path = path.to_path_buf();
    if lists.columns != columns || !lists.problems.is_empty() {
        return Err(Error::internal("the list file does not hold what was saved").at(path));
    }
    Ok(lists)
}

fn put_in_place(target: &Path, new: &Path, kept: &Path, bytes: &[u8], replaces: bool) -> Result<()> {
    let failed = |e: std::io::Error| Error::io("The lists were not saved", target, &e);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(new)
        .map_err(failed)?;
    file.write_all(bytes).map_err(failed)?;
    fsops::flush(&file).map_err(failed)?;
    drop(file);
    if std::fs::read(new).map_err(failed)? != bytes {
        return Err(Error::internal("the new list file does not hold what was written").at(new));
    }
    if replaces {
        fsops::copy_new_flushed(target, kept)?;
        std::fs::rename(kept, previous(target)).map_err(failed)?;
        if let Ok(found) = std::fs::metadata(target) {
            // The file keeps its access rights where the file system has them.
            let _ = std::fs::set_permissions(new, found.permissions());
        }
        std::fs::rename(new, target).map_err(failed)?;
    } else {
        // A file that came there meanwhile is not replaced.
        fsops::publish_new(new, target)?;
    }
    if let Some(folder) = target.parent() {
        fsops::sync_dir(folder);
    }
    Ok(())
}

/// The text of a text field as the values it is made of: each of `known`, with a space between
/// them (FPT appends to a text with a space). `None` when it is made of anything else.
fn parts<'a>(text: &str, known: &[&'a str]) -> Option<Vec<&'a str>> {
    // Where a part can start (the length of the text and one more: the end) → the part before it.
    let mut reached: Vec<Option<(usize, &str)>> = vec![None; text.len() + 2];
    let mut start = 0;
    while start < text.len() {
        if start == 0 || reached[start].is_some() {
            for part in known.iter().filter(|part| !part.is_empty()) {
                let end = start + part.len();
                if text[start..].starts_with(part)
                    && (end == text.len() || text[end..].starts_with(' '))
                    && reached[end + 1].is_none()
                {
                    reached[end + 1] = Some((start, part));
                }
            }
        }
        start += 1;
    }
    let mut found = Vec::new();
    let mut at = text.len() + 1;
    while let Some((before, part)) = reached[at] {
        found.push(part);
        at = before;
        if at == 0 {
            found.reverse();
            return Some(found);
        }
    }
    None
}

/// What a text field holds after the staged edits.
fn text_of(field: &SelectionField) -> &str {
    field.staged_text.as_deref().unwrap_or(&field.text)
}

/// Every value that the lists have for a field.
fn known<'a>(columns: &'a [Column], fields: &[SelectionField], field: &SelectionField) -> Vec<&'a str> {
    let of_field = |column: &&Column| {
        column
            .field(fields)
            .is_some_and(|other| other.field_id == field.field_id)
    };
    let values = columns.iter().filter(of_field).flat_map(Column::shown);
    values.map(String::as_str).collect()
}

/// The boxes of every column, for photos whose fields are `fields`: the name of the list, its
/// values, and, in the first column of a field, the values that the photos hold and no list of the
/// field has (FPT adds those to the list). For photos that are not known yet, `fields` is empty.
pub fn cells(columns: &[Column], fields: &[SelectionField]) -> Vec<Vec<Cell>> {
    let mut seen: Vec<&str> = Vec::new();
    let mut all = Vec::with_capacity(columns.len());
    for column in columns {
        let field = column.field(fields);
        let known = field.map_or_else(Vec::new, |field| known(columns, fields, field));
        let parts = match field {
            Some(field) if field.kind == TagKind::Text => parts(text_of(field), &known).unwrap_or_default(),
            _ => Vec::new(),
        };
        let set = |list: fn(&SelectionField) -> &Vec<String>| -> HashSet<&str> {
            field.map_or_else(HashSet::new, |field| list(field).iter().map(String::as_str).collect())
        };
        let (common, held) = (set(|field| &field.common), set(|field| &field.held));
        let cell = |text: &str, listed: bool| {
            let tick = match field {
                Some(field) if field.kind == TagKind::List && common.contains(text) => Tick::Checked,
                Some(field) if field.kind == TagKind::List && held.contains(text) => Tick::Partial,
                Some(field) if field.kind == TagKind::Text && !field.mixed && parts.contains(&text) => Tick::Checked,
                _ => Tick::Unchecked,
            };
            // What cannot be told from several values or from a path when it is written again is
            // not ticked; it can be taken out.
            let fits = |field: &SelectionField| {
                field.kind == TagKind::Text || !text.contains(';') && (field.hierarchical || !text.contains('|'))
            };
            Cell {
                text: text.to_string(),
                tick,
                enabled: field
                    .is_some_and(|field| field.read_only.is_none() && (tick != Tick::Unchecked || fits(field))),
                listed,
            }
        };
        let mut cells: Vec<Cell> = column.shown().map(|text| cell(text, true)).collect();
        if let Some(field) = field.filter(|field| !seen.contains(&field.field_id.as_str())) {
            seen.push(&field.field_id);
            match field.kind {
                TagKind::List => {
                    let known: HashSet<&str> = known.iter().copied().collect();
                    let others = field.held.iter().filter(|value| !known.contains(value.as_str()));
                    cells.extend(others.map(|value| cell(value, false)));
                }
                TagKind::Text if !field.mixed && parts.is_empty() && !text_of(field).is_empty() => {
                    cells.push(Cell {
                        tick: Tick::Checked,
                        enabled: field.read_only.is_none(),
                        ..cell(text_of(field), false)
                    });
                }
                TagKind::Text => {}
            }
        }
        all.push(cells);
    }
    all
}

/// What a click on a box stages: the value comes into the photos, or it goes when all of them hold
/// it. In a field that holds one text, a value is added to the text with a space between, as FPT
/// does. `None` where nothing can be staged.
pub fn toggle(columns: &[Column], column: usize, value: &str, fields: &[SelectionField]) -> Option<EditAction> {
    let field = columns.get(column)?.field(fields)?;
    let cells = cells(columns, fields);
    let cell = cells.get(column)?.iter().find(|cell| cell.text == value)?;
    if !cell.enabled {
        return None;
    }
    let value = value.to_string();
    Some(match (field.kind, cell.tick) {
        (TagKind::List, Tick::Checked) => EditAction::Remove(vec![value]),
        (TagKind::Text, Tick::Checked) => {
            let known = known(columns, fields, field);
            let mut left = parts(text_of(field), &known).unwrap_or_default();
            // A text that the lists do not have goes as a whole.
            left.retain(|part| *part != value);
            match left.join(" ") {
                text if text.is_empty() => EditAction::Clear,
                text => EditAction::Set(FieldValue::Text(text)),
            }
        }
        _ => EditAction::Append(vec![value]),
    })
}

/// The field as it will be shown when the action is staged: the matrix does not wait for it.
pub fn project(field: &mut SelectionField, action: &EditAction) {
    match (field.kind, action) {
        (TagKind::List, EditAction::Append(values)) => {
            for value in values {
                for list in [&mut field.common, &mut field.held] {
                    if !list.contains(value) {
                        list.push(value.clone());
                    }
                }
            }
        }
        (TagKind::List, EditAction::Remove(values)) => {
            field.common.retain(|item| !values.contains(item));
            field.held.retain(|item| !values.contains(item));
        }
        (TagKind::Text, EditAction::Append(values)) if !field.mixed => {
            let old = text_of(field);
            let added = values.join(" ");
            let text = if old.is_empty() {
                added
            } else {
                format!("{old} {added}")
            };
            field.staged_text = Some(text);
        }
        (TagKind::Text, EditAction::Set(FieldValue::Text(text))) => field.staged_text = Some(text.clone()),
        (TagKind::Text, EditAction::Clear) => field.staged_text = Some(String::new()),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What FPT 4.3 wrote, with its blank lines.
    const FPT: &str = "[IPTC:KEYWORDS]\n [animal]\n  dog\n  bird\n\n[IPTC:COPYRIGHTNOTICE]\n [owner]\n  me\n  you\n\n";

    fn field(id: &str, tag: &str, kind: TagKind) -> SelectionField {
        SelectionField {
            field_id: id.to_string(),
            label: id.to_string(),
            tags: vec![tag.to_string()],
            kind,
            multiline: false,
            hierarchical: false,
            keywords: true,
            paths: false,
            text: String::new(),
            staged_text: None,
            mixed: false,
            common: Vec::new(),
            held: Vec::new(),
            read_only: None,
        }
    }

    fn keywords(common: &[&str], held: &[&str]) -> SelectionField {
        let all = |items: &[&str]| items.iter().map(|item| item.to_string()).collect();
        SelectionField {
            common: all(common),
            held: all(held),
            ..field("kw", "IPTC:Keywords", TagKind::List)
        }
    }

    fn owner(text: &str) -> SelectionField {
        SelectionField {
            text: text.to_string(),
            ..field("owner", "IPTC:CopyrightNotice", TagKind::Text)
        }
    }

    fn columns() -> Vec<Column> {
        let (columns, problems) = parse("f", FPT.as_bytes());
        assert_eq!(problems, []);
        columns
    }

    #[test]
    fn the_file_of_fpt_is_read_and_written_byte_for_byte() {
        let columns = columns();
        assert_eq!(columns.len(), 2);
        assert_eq!(
            (columns[0].tag.as_str(), columns[0].category.as_str()),
            ("IPTC:KEYWORDS", "animal")
        );
        assert_eq!(columns[0].values, ["dog", "bird"]);
        assert_eq!(serialise(&columns), FPT);
        // Two lists of one tag are below one another, also when another list was made between them.
        let mut more = columns.clone();
        more.push(Column {
            tag: "iptc:keywords".to_string(),
            category: "nature".to_string(),
            values: vec!["tree".to_string()],
        });
        let ordered = in_file_order(&more);
        assert_eq!(ordered[1].category, "nature");
        assert!(
            serialise(&ordered).starts_with("[IPTC:KEYWORDS]\n [animal]\n  dog\n  bird\n [nature]\n  tree\n\n[IPTC:C")
        );
        assert_eq!(parse("f", serialise(&ordered).as_bytes()), (ordered, Vec::new()));
        assert_eq!(parse("f", b""), (Vec::new(), Vec::new()));
    }

    #[test]
    fn what_is_no_such_list_is_reported_with_its_place() {
        for (text, line, cause) in [
            ("fruit\n apple\n", 1, "no [tag]"),
            (" [a]\n", 1, "under a tag"),
            ("[T]\n  x\n", 2, "under a list"),
            ("[T]\n [a]\n  x\n   y\n", 4, "no [tag]"),
            ("[T]\n [a]\n  {x}\n", 3, "no [tag]"),
            ("[T]\n [a]\n  x\n  x\n", 4, "twice"),
            ("[T]\n [a]\n [a]\n", 3, "twice"),
            ("[T]\n [a]\n  x\ty\n", 3, "control character"),
        ] {
            let (_, problems) = parse("f", text.as_bytes());
            let found = problems.iter().find(|found| found.line == line);
            assert!(
                found.is_some_and(|found| found.cause.contains(cause) && found.error),
                "{text:?}: {problems:?}"
            );
        }
        // A file in another encoding is not written: what it holds is a guess.
        assert_eq!(parse("f", b"[T]\n [a]\n  caf\xe9\n").1.len(), 1);
        // The lists that can be read are there.
        let (columns, problems) = parse("f", b"[T]\n [a]\n  x\n   y\n  z\n");
        assert_eq!(
            (columns[0].values.as_slice(), problems.len()),
            (&["x".to_string(), "z".to_string()][..], 1)
        );
    }

    #[test]
    fn values_that_no_line_can_hold_are_refused() {
        assert_eq!(list_value("  La Jolla "), Ok("La Jolla".to_string()));
        for bad in ["", "  ", "a\tb", "a\nb", "[a]", "{a}"] {
            assert!(list_value(bad).is_err(), "{bad:?}");
        }
        assert!(list_value("[a] b").is_ok());
    }

    #[test]
    fn list_boxes_show_all_some_or_none() {
        let columns = columns();
        let fields = [keywords(&["dog"], &["dog", "animal", "zebra"]), owner("")];
        let cells = cells(&columns, &fields);
        let seen: Vec<_> = cells[0].iter().map(|c| (c.text.as_str(), c.tick, c.listed)).collect();
        assert_eq!(
            seen,
            [
                ("animal", Tick::Partial, true),
                ("dog", Tick::Checked, true),
                ("bird", Tick::Unchecked, true),
                ("zebra", Tick::Partial, false),
            ]
        );
        let staged = |value| toggle(&columns, 0, value, &fields);
        assert_eq!(staged("dog"), Some(EditAction::Remove(vec!["dog".to_string()])));
        assert_eq!(staged("animal"), Some(EditAction::Append(vec!["animal".to_string()])));
        assert_eq!(staged("bird"), Some(EditAction::Append(vec!["bird".to_string()])));
        assert_eq!(staged("nothing"), None);
        assert_eq!(toggle(&columns, 7, "dog", &fields), None);
    }

    #[test]
    fn a_text_field_gets_its_values_with_a_space_between_as_in_fpt() {
        let columns = columns();
        let of = |text: &str, value: &str| toggle(&columns, 1, value, &[keywords(&[], &[]), owner(text)]);
        assert_eq!(of("", "me"), Some(EditAction::Append(vec!["me".to_string()])));
        assert_eq!(of("me", "you"), Some(EditAction::Append(vec!["you".to_string()])));
        assert_eq!(
            of("me you", "me"),
            Some(EditAction::Set(FieldValue::Text("you".to_string())))
        );
        assert_eq!(of("me", "me"), Some(EditAction::Clear));
        // A text of something else is one box of its own, and goes as a whole.
        let fields = [keywords(&[], &[]), owner("home of me")];
        let last = cells(&columns, &fields)[1].last().cloned();
        assert!(last.is_some_and(|c| c.text == "home of me" && c.tick == Tick::Checked && !c.listed));
        assert_eq!(toggle(&columns, 1, "home of me", &fields), Some(EditAction::Clear));
        // Photos that differ: nothing is ticked, and a tick appends to each.
        let mixed = SelectionField {
            mixed: true,
            ..owner("***multiple_values***")
        };
        let fields = [mixed];
        assert_eq!(cells(&columns, &fields)[1].len(), 3);
        assert_eq!(
            toggle(&columns, 1, "me", &fields),
            Some(EditAction::Append(vec!["me".to_string()]))
        );
    }

    #[test]
    fn boxes_that_cannot_be_written_are_off() {
        let (columns, _) = parse(
            "f",
            b"[IPTC:KEYWORDS]\n [a]\n  x;y\n  p|q\n  ok\n[NO:FIELD]\n [b]\n  z\n",
        );
        let enabled = |fields: &[SelectionField]| -> Vec<Vec<bool>> {
            cells(&columns, fields)
                .iter()
                .map(|column| column.iter().map(|cell| cell.enabled).collect())
                .collect()
        };
        assert_eq!(
            enabled(&[keywords(&[], &[])]),
            [vec![true, false, false, true], vec![false, false]]
        );
        let paths = SelectionField {
            hierarchical: true,
            ..keywords(&[], &[])
        };
        assert_eq!(enabled(&[paths])[0], [true, false, true, true]);
        // While the photos are read, nothing is ticked.
        assert_eq!(enabled(&[]), [vec![false; 4], vec![false; 2]]);
    }

    #[test]
    fn the_matrix_shows_a_tick_before_it_is_staged() {
        let columns = columns();
        let mut fields = vec![keywords(&["dog"], &["dog"]), owner("me")];
        for (column, value, expected) in [
            (0, "bird", Tick::Checked),
            (0, "dog", Tick::Unchecked),
            (1, "you", Tick::Checked),
            (1, "me", Tick::Unchecked),
        ] {
            let action = toggle(&columns, column, value, &fields);
            let Some(action) = action else {
                unreachable!("{value} can be ticked")
            };
            project(&mut fields[column], &action);
            let after = cells(&columns, &fields);
            let cell = after[column].iter().find(|cell| cell.text == value);
            assert_eq!(cell.map(|cell| cell.tick), Some(expected), "{value}");
        }
        assert_eq!(text_of(&fields[1]), "you");
    }

    #[test]
    fn a_long_text_is_taken_apart_quickly() {
        let known = ["a", "a a", "a a a", "b"];
        let long = "a ".repeat(5000);
        assert_eq!(parts(&format!("{long}c"), &known), None);
        assert_eq!(
            parts(&format!("{long}b"), &known).map(|parts| parts.concat().replace(' ', "").len()),
            Some(5001)
        );
        assert_eq!(parts("", &known), None);
        assert_eq!(parts("öä öä", &["öä"]), Some(vec!["öä", "öä"]));
    }

    #[test]
    fn saving_keeps_the_previous_file_and_refuses_a_changed_one() {
        let Ok(folder) = tempfile::tempdir() else {
            unreachable!("a temp folder")
        };
        let (locks, path) = (folder.path().join("locks"), folder.path().join(FILE));
        assert!(std::fs::create_dir(&locks).is_ok());
        let there = || std::fs::read_to_string(&path).unwrap_or_default();
        let before = std::fs::read_to_string(previous(&path)).ok();
        assert_eq!(before, None);
        let first = save(&locks, &path, None, &columns());
        let Ok(first) = first else { unreachable!("{first:?}") };
        assert_eq!(there(), FPT);
        assert!(!previous(&path).exists());
        // A file that is there now and was not when the lists were read is not replaced.
        assert!(save(&locks, &path, None, &[]).is_err_and(|e| e.kind == ErrorKind::Conflict));
        let mut changed = first.columns.clone();
        changed[0].values.push("cat".to_string());
        let second = save(&locks, &path, first.sha256.as_deref(), &changed);
        assert_eq!(second.map(|lists| lists.columns), Ok(changed.clone()));
        assert_eq!(std::fs::read_to_string(previous(&path)).ok().as_deref(), Some(FPT));
        // The lists of the first reading are out of date.
        let late = save(&locks, &path, first.sha256.as_deref(), &first.columns);
        assert!(late.is_err_and(|e| e.kind == ErrorKind::Conflict));
        assert!(there().contains("  cat\n"));
        // What would not be read again is not written, and neither is a file with other lines.
        changed[0].values.push("[x]".to_string());
        let now = read(&path).ok().and_then(|lists| lists.sha256);
        assert!(
            save(&locks, &path, now.as_deref(), &changed).is_err_and(|e| e.message.contains("\"x\" cannot be saved"))
        );
        assert!(std::fs::write(&path, "fruit\n apple\n").is_ok());
        let other = read(&path).ok().and_then(|lists| lists.sha256);
        assert!(save(&locks, &path, other.as_deref(), &first.columns).is_err());
        assert_eq!(there(), "fruit\n apple\n");
        // A write-protected file is not replaced.
        assert!(std::fs::write(&path, FPT).is_ok());
        let protect = |on: bool| {
            let Ok(found) = std::fs::metadata(&path) else {
                unreachable!("the file is there")
            };
            let mut permissions = found.permissions();
            permissions.set_readonly(on);
            assert!(std::fs::set_permissions(&path, permissions).is_ok());
        };
        protect(true);
        let now = read(&path).ok().and_then(|lists| lists.sha256);
        let refused = save(&locks, &path, now.as_deref(), &changed[1..]);
        assert!(refused.is_err_and(|e| e.message.contains("write-protected")));
        assert_eq!(there(), FPT);
        protect(false);
        // Nothing is left beside the two files.
        let names = std::fs::read_dir(folder.path()).map_or(0, Iterator::count);
        assert_eq!(names, 3);
    }
}
