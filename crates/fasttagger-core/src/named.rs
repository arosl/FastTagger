//! Named operations (SPEC.md §3.4): what the users of FastPhotoTagger did with
//! its ExifTool Command Builder, as forms over FastTagger's own functions. There is no command line to
//! a metadata tool (an `INTENTIONAL_DIFFERENCE` from FPT).
//!
//! Only keywords are edited: the keywords of a reference photo
//! are copied to the selected photos, and keywords come from a CSV file. Each of these edits is staged
//! like an entry, shown in Pending Changes and written by the CommitCoordinator
//! ([`Engine::stage_each`]). The other operations write no photo: a CSV file of what the photos hold,
//! new file names from the date taken ([`crate::files::rename_each`]), and a check of each photo.
//!
//! How FPT's examples behave is what the pinned ExifTool does with them, run as a black box.

use crate::commit::{self, Reading};
use crate::engine::{Engine, StageReport};
use crate::files::FilesReport;
use crate::jpeg::Container;
use crate::model::{
    EditAction, Error, ErrorKind, FieldValue, MetadataValue, NOTES, Reason, Refusal, RefusalCode, Result,
};
use crate::plan::{self, DigestState, FieldDefinition, TagKind, Target};
use crate::sort;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

// -------------------------------------------------------------------------------------------------
// CSV files (FPT's examples 8 and 9: ExifTool's `-csv`)

/// The column that names the photo of a row (ExifTool's).
pub const SOURCE_FILE: &str = "SourceFile";

/// The largest CSV file that is read: a line of a few hundred bytes for each of 10,000 photos is a
/// few megabytes.
pub const MOST_CSV_BYTES: u64 = 64 * 1024 * 1024;

/// What separates the cells of a line.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Delimiter {
    /// FPT's example of an export (`-csvDelim \t`).
    #[default]
    Tab,
    /// ExifTool's own.
    Comma,
}

impl Delimiter {
    fn char(self) -> char {
        match self {
            Delimiter::Tab => '\t',
            Delimiter::Comma => ',',
        }
    }
}

/// One cell, as ExifTool writes it (observed with the oracle): in quotation marks
/// where it holds the delimiter, a quotation mark or a line break, or begins or ends with white space,
/// and a quotation mark in it doubled.
pub fn csv_cell(text: &str, delimiter: Delimiter) -> String {
    let edges = |c: Option<char>| c.is_some_and(char::is_whitespace);
    let quoted = text.contains([delimiter.char(), '"', '\n', '\r'])
        || edges(text.chars().next())
        || edges(text.chars().next_back());
    match quoted {
        true => format!("\"{}\"", text.replace('"', "\"\"")),
        false => text.to_string(),
    }
}

/// The lines of a CSV file, each ended by a line feed (as ExifTool ends them).
pub fn csv_text(rows: &[Vec<String>], delimiter: Delimiter) -> String {
    let mut text = String::new();
    let separator = delimiter.char().to_string();
    for row in rows {
        let cells: Vec<String> = row.iter().map(|cell| csv_cell(cell, delimiter)).collect();
        text.push_str(&cells.join(&separator));
        text.push('\n');
    }
    text
}

/// A CSV file as it was read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CsvTable {
    pub delimiter: Delimiter,
    pub header: Vec<String>,
    /// The rows after the header, with the number of the line that each begins on (1 is the header).
    pub rows: Vec<(usize, Vec<String>)>,
}

/// Reads the cells of a CSV file. The delimiter is the one of the header: a tab where the header has
/// one, otherwise a comma. A cell in quotation marks may hold the delimiter, line breaks and doubled
/// quotation marks; a byte order mark at the start is no part of the first cell. Empty lines are no
/// rows.
pub fn parse_csv(text: &str) -> std::result::Result<CsvTable, Refusal> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let first_line = text.lines().next().unwrap_or("");
    let delimiter = match first_line.contains('\t') {
        true => Delimiter::Tab,
        false => Delimiter::Comma,
    };
    let separator = delimiter.char();
    let mut rows: Vec<(usize, Vec<String>)> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut cell = String::new();
    let (mut line, mut row_line) = (1, 1);
    let mut quoted = false;
    // The cell began with a quotation mark, which is not part of it.
    let mut in_quotes = false;
    let mut chars = text.chars().peekable();
    let mut end_row = |row: &mut Vec<String>, cell: &mut String, row_line: usize| {
        row.push(std::mem::take(cell));
        let row = std::mem::take(row);
        // An empty line is no row.
        if !(row.len() == 1 && row[0].is_empty()) {
            rows.push((row_line, row));
        }
    };
    while let Some(c) = chars.next() {
        if in_quotes {
            match c {
                '"' if chars.peek() == Some(&'"') => {
                    chars.next();
                    cell.push('"');
                }
                '"' => in_quotes = false,
                '\n' => {
                    line += 1;
                    cell.push(c);
                }
                _ => cell.push(c),
            }
            continue;
        }
        match c {
            '"' if cell.is_empty() && !quoted => {
                quoted = true;
                in_quotes = true;
            }
            c if c == separator => {
                row.push(std::mem::take(&mut cell));
                quoted = false;
            }
            '\r' | '\n' => {
                if c == '\r' {
                    chars.next_if_eq(&'\n');
                }
                end_row(&mut row, &mut cell, row_line);
                quoted = false;
                line += 1;
                row_line = line;
            }
            _ => cell.push(c),
        }
    }
    if in_quotes {
        return Err(Refusal::new(
            RefusalCode::InvalidValue,
            format!("A quotation mark on line {row_line} is not closed, so the file cannot be read."),
        ));
    }
    if !cell.is_empty() || !row.is_empty() {
        end_row(&mut row, &mut cell, row_line);
    }
    let mut rows = rows.into_iter();
    let Some((_, header)) = rows.next() else {
        return Err(Refusal::new(RefusalCode::InvalidValue, "The file is empty."));
    };
    Ok(CsvTable {
        delimiter,
        header,
        rows: rows.collect(),
    })
}

// -------------------------------------------------------------------------------------------------
// The import of keywords from a CSV file (FPT's example 9)

/// What a column of the file is used for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "use", rename_all = "snake_case")]
pub enum ColumnUse {
    /// It names the photo of each row.
    SourceFile,
    /// Its cells are the keywords of this field.
    Field { field_id: String, label: String },
    /// Not used, for this reason.
    NotUsed { why: String },
}

/// What a cell asks of a photo's field (FPT's guide, example 9: "cells containing '' are imported as
/// empty values; empty cells are ignored").
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "cell", content = "keywords", rename_all = "snake_case")]
pub enum CellValue {
    /// An empty cell: the field stays as it is.
    Keep,
    /// `''`: the field's keywords are removed.
    Clear,
    /// The field gets exactly these keywords.
    List(Vec<String>),
}

/// The cell of a keyword column, as the import takes it: keywords are separated by semicolons (FPT's
/// example: `-sep ;`), each without the white space around it, the same keyword once.
pub fn cell_value(cell: &str) -> CellValue {
    let text = plan::line_breaks_to_spaces(cell);
    let text = text.trim();
    if text == "''" {
        return CellValue::Clear;
    }
    let items: Vec<String> = text
        .split(';')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_string)
        .collect();
    match items.is_empty() {
        true => CellValue::Keep,
        false => CellValue::List(plan::dedupe(items)),
    }
}

/// One selected photo that a row names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CsvPhoto {
    pub photo: PathBuf,
    /// The line of its row.
    pub line: usize,
    /// For each field of the columns: what the row asks.
    pub values: Vec<(String, CellValue)>,
}

/// What a CSV file holds for the selected photos, before anything is staged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CsvImport {
    pub file: String,
    /// Each column of the header, with what it is used for.
    pub columns: Vec<(String, ColumnUse)>,
    /// The selected photos that one row names, in the order of the file.
    pub photos: Vec<CsvPhoto>,
    /// The rows that name none of the selected photos: their lines and what they name.
    pub elsewhere: Vec<(usize, String)>,
    /// The selected photos that more than one row names: nothing is staged for them.
    pub twice: Vec<String>,
    /// How many of the selected photos no row names.
    pub unnamed: usize,
}

impl CsvImport {
    /// The fields that the file has keywords for.
    pub fn fields(&self) -> Vec<(&str, &str)> {
        self.columns
            .iter()
            .filter_map(|(_, used)| match used {
                ColumnUse::Field { field_id, label } => Some((field_id.as_str(), label.as_str())),
                _ => None,
            })
            .collect()
    }
}

/// The physical tags that a tag of a field writes to, as `(family 0, group, name)`.
fn written_tags(target: &Target) -> Vec<(&'static str, &'static str, &'static str)> {
    match target {
        Target::Physical(tag) | Target::Family0(tag) => vec![(tag.family0, tag.group, tag.name)],
        // What `MWG:Keywords` expands to (SPEC.md §5.5).
        Target::MwgKeywords => plan::PHYSICAL_TAGS[..3]
            .iter()
            .filter(|tag| tag.name != "HierarchicalSubject")
            .map(|tag| (tag.family0, tag.group, tag.name))
            .collect(),
        Target::Unverified(_) => Vec::new(),
    }
}

/// Whether a column header names a tag that this field writes: `Keywords`, `IPTC:Keywords`,
/// `XMP-dc:Subject`, `XMP:XMP-dc:Subject` and the like, or the field's tag as the settings name it, or
/// its label.
fn names_field(header: &str, field: &FieldDefinition) -> bool {
    let same = |a: &str, b: &str| a.trim().eq_ignore_ascii_case(b.trim());
    if same(header, &field.label) || field.tags.iter().any(|tag| same(header, tag)) {
        return true;
    }
    let parts: Vec<&str> = header.split(':').map(str::trim).collect();
    field.tags.iter().any(|tag| {
        let target = plan::resolve(tag);
        if target == Target::MwgKeywords && same(header, "MWG:Keywords") {
            return true;
        }
        written_tags(&target)
            .into_iter()
            .any(|(family0, group, name)| match parts.as_slice() {
                [tag] => same(tag, name),
                [first, tag] => same(tag, name) && (same(first, group) || same(first, family0)),
                [first, second, tag] => same(tag, name) && same(first, family0) && same(second, group),
                _ => false,
            })
    })
}

/// What each column of the header is used for, with the fields of the settings. Only keyword fields
/// take keywords from a file: every other field is shown and not edited.
pub fn column_uses(header: &[String], fields: &[FieldDefinition]) -> Vec<(String, ColumnUse)> {
    let mut taken: HashSet<String> = HashSet::new();
    header
        .iter()
        .map(|name| {
            let used = if name.trim().eq_ignore_ascii_case(SOURCE_FILE) {
                ColumnUse::SourceFile
            } else {
                let named: Vec<&FieldDefinition> = fields.iter().filter(|field| names_field(name, field)).collect();
                let keyword_fields: Vec<&&FieldDefinition> = named.iter().filter(|f| f.holds_keywords()).collect();
                match (named.as_slice(), keyword_fields.as_slice()) {
                    ([], _) => ColumnUse::NotUsed {
                        why: "no field of the settings has this tag".to_string(),
                    },
                    (_, []) => ColumnUse::NotUsed {
                        why: "only keywords are edited".to_string(),
                    },
                    (_, [field]) if field.writable().is_err() => ColumnUse::NotUsed {
                        why: format!("the field {} cannot be written", field.label),
                    },
                    (_, [field]) if !taken.insert(field.id.clone()) => ColumnUse::NotUsed {
                        why: format!("an earlier column has the keywords of {}", field.label),
                    },
                    (_, [field]) => ColumnUse::Field {
                        field_id: field.id.clone(),
                        label: field.label.clone(),
                    },
                    (_, several) => ColumnUse::NotUsed {
                        why: format!(
                            "the fields {} all have this tag",
                            several
                                .iter()
                                .map(|f| f.label.as_str())
                                .collect::<Vec<_>>()
                                .join(" and ")
                        ),
                    },
                }
            };
            (name.clone(), used)
        })
        .collect()
}

/// How a path is compared with the SourceFile of a row: as ExifTool compares them, without regard to
/// the case of letters (observed with the oracle), and with either slash on Windows.
fn folded(path: &str) -> String {
    let path = match cfg!(windows) {
        true => path.replace('\\', "/"),
        false => path.to_string(),
    };
    path.to_lowercase()
}

/// Matches the rows of a CSV file with the selected photos by their full paths, and reads the keyword
/// columns. Nothing is read of the photos, and nothing is staged.
pub fn csv_import(file: &Path, table: &CsvTable, photos: &[PathBuf], fields: &[FieldDefinition]) -> Result<CsvImport> {
    let columns = column_uses(&table.header, fields);
    let Some(source) = columns.iter().position(|(_, used)| *used == ColumnUse::SourceFile) else {
        return Err(Error::invalid(
            "The file has no column SourceFile, which names the photo of each row. An export writes it.",
        )
        .at(file));
    };
    let used: Vec<(usize, &str)> = columns
        .iter()
        .enumerate()
        .filter_map(|(at, (_, used))| match used {
            ColumnUse::Field { field_id, .. } => Some((at, field_id.as_str())),
            _ => None,
        })
        .collect();
    let mut exact: HashMap<String, usize> = HashMap::new();
    let mut loose: HashMap<String, Vec<usize>> = HashMap::new();
    for (at, photo) in photos.iter().enumerate() {
        let path = photo.to_string_lossy();
        exact.insert(path.to_string(), at);
        loose.entry(folded(&path)).or_default().push(at);
    }
    let mut named: Vec<Vec<(usize, &Vec<String>)>> = vec![Vec::new(); photos.len()];
    let mut elsewhere = Vec::new();
    for (line, row) in &table.rows {
        let name = row.get(source).map_or("", |cell| cell.trim());
        let found = exact
            .get(name)
            .copied()
            .or_else(|| match loose.get(&folded(name)).map(Vec::as_slice) {
                Some([one]) => Some(*one),
                _ => None,
            });
        match found {
            Some(at) if !name.is_empty() => named[at].push((*line, row)),
            _ => elsewhere.push((*line, name.to_string())),
        }
    }
    let mut twice = Vec::new();
    let mut unnamed = 0;
    let mut matched = Vec::new();
    for (at, rows) in named.into_iter().enumerate() {
        match rows.as_slice() {
            [] => unnamed += 1,
            [(line, row)] => {
                let values = used
                    .iter()
                    .map(|(column, field_id)| {
                        let cell = row.get(*column).map_or("", String::as_str);
                        (field_id.to_string(), cell_value(cell))
                    })
                    .collect();
                matched.push(CsvPhoto {
                    photo: photos[at].clone(),
                    line: *line,
                    values,
                });
            }
            _ => twice.push(photos[at].to_string_lossy().into_owned()),
        }
    }
    matched.sort_by_key(|photo| photo.line);
    Ok(CsvImport {
        file: file.to_string_lossy().into_owned(),
        columns,
        photos: matched,
        elsewhere,
        twice,
        unnamed,
    })
}

/// Reads a CSV file that the user chose, up to [`MOST_CSV_BYTES`]. It must be UTF-8.
pub fn read_csv(file: &Path) -> Result<CsvTable> {
    let found = std::fs::metadata(file).map_err(|e| Error::io("opening the file", file, &e))?;
    if !found.is_file() {
        return Err(Error::invalid("This is not a file.").at(file));
    }
    if found.len() > MOST_CSV_BYTES {
        return Err(Error::invalid(format!(
            "The file is larger than {} MB, so it is not read.",
            MOST_CSV_BYTES / 1024 / 1024
        ))
        .at(file));
    }
    let bytes = std::fs::read(file).map_err(|e| Error::io("reading the file", file, &e))?;
    let text = String::from_utf8(bytes).map_err(|_| {
        Error::invalid("The file is not in UTF-8. Save it from the spreadsheet as \"CSV UTF-8\".").at(file)
    })?;
    parse_csv(&text).map_err(|refusal| Error::invalid(refusal.message).at(file))
}

// -------------------------------------------------------------------------------------------------
// The export to a CSV file (FPT's example 8)

/// The extensions that an exported file may have. The file is replaced if it is there, so it can be
/// no photo.
const TEXT_EXTENSIONS: [&str; 3] = ["csv", "tsv", "txt"];

/// The file that an export writes: the chosen one, with `.csv` where the name has no extension. A name
/// with another extension is refused: a photo is never written over by an export.
pub fn export_file(chosen: &Path) -> Result<PathBuf> {
    match chosen.extension().map(|e| e.to_string_lossy().to_lowercase()) {
        None => Ok(chosen.with_extension("csv")),
        Some(extension) if TEXT_EXTENSIONS.contains(&extension.as_str()) => Ok(chosen.to_path_buf()),
        Some(_) => Err(Error::invalid("A CSV file is saved with the extension .csv, .tsv or .txt.").at(chosen)),
    }
}

/// A field's value in a cell: a list as its items with semicolons between them (FPT's example:
/// `-sep ;`), nothing for a value that is missing or cannot be shown.
pub fn csv_value(value: &FieldValue) -> String {
    match value {
        FieldValue::Missing | FieldValue::Unsupported(_) => String::new(),
        FieldValue::Text(text) => text.clone(),
        FieldValue::List(items) => items.join("; "),
    }
}

/// What an export did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExportReport {
    pub file: String,
    /// The photos that have a row.
    pub rows: usize,
    /// The photos that could not be read, with the reason: they have no row.
    pub not_read: Vec<(String, Reason)>,
    /// How many values could not be shown: their cells are empty.
    pub not_shown: usize,
}

// -------------------------------------------------------------------------------------------------
// Copying keywords from a reference photo (FPT's example 1)

/// How the keywords of the reference come to the photos.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Copying {
    /// Each photo gets exactly the keywords of the reference, as ExifTool's `-tagsFromFile` gives them.
    #[default]
    Replace,
    /// They are added to each photo's own (`+++`).
    Add,
}

/// One keyword field of a reference photo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReferenceField {
    pub field_id: String,
    pub label: String,
    pub keywords: Vec<String>,
    /// Why nothing is copied from it, if so.
    pub why_not: Option<String>,
}

/// The keyword fields of a reference photo, as it is on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reference {
    pub path: String,
    pub fields: Vec<ReferenceField>,
}

/// What was staged for each field, by its label.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct StagedEach {
    pub fields: Vec<(String, StageReport)>,
}

impl StagedEach {
    /// The operations that are now pending.
    pub fn staged(&self) -> usize {
        self.fields.iter().map(|(_, report)| report.staged.len()).sum()
    }

    /// The photos that something was staged for.
    pub fn photos(&self) -> usize {
        let mut photos = HashSet::new();
        for (_, report) in &self.fields {
            photos.extend(report.staged.iter().map(|op| op.path.as_str()));
        }
        photos.len()
    }

    /// Each photo and field that nothing was staged for, with the reason.
    pub fn not_staged(&self) -> Vec<(&str, &str, &Reason)> {
        let mut all = Vec::new();
        for (label, report) in &self.fields {
            all.extend(
                report
                    .not_staged
                    .iter()
                    .map(|(photo, why)| (photo.as_str(), label.as_str(), why)),
            );
        }
        all
    }
}

// -------------------------------------------------------------------------------------------------
// New names from the date taken (FPT's example 4)

/// The part of a new name before the copy number: the date taken as ExifTool's
/// `-d %Y%m%d_%H%M%S` writes it (FPT's example), for example `20190623_152738`.
pub fn date_stem(moment: &sort::Moment) -> String {
    format!(
        "{:04}{:02}{:02}_{:02}{:02}{:02}",
        moment.year, moment.month, moment.day, moment.hour, moment.minute, moment.second
    )
}

/// What becomes of one photo's name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "becomes", rename_all = "snake_case")]
pub enum NewName {
    /// It gets this name (with its own extension).
    To { name: String },
    /// Its name is the one that it would get already.
    Same,
    /// It keeps its name, for this reason.
    Kept { why: String },
}

/// The new names of photos, in their order, as ExifTool gives them one after the other with
/// `%-c` (observed with the oracle): the stem and the photo's own extension; where
/// a file of that name is there, `-1`, `-2` and so on behind the stem; where that is the photo's own
/// name, the photo keeps it. Names are compared without regard to the case of letters, because photos
/// travel to systems that do not tell `a.jpg` from `A.JPG`. A name that a photo gives up is free for a
/// later one. `names_in` lists the names of a folder.
pub fn new_names(
    photos: &[(PathBuf, std::result::Result<String, String>)],
    names_in: &mut dyn FnMut(&Path) -> std::io::Result<Vec<String>>,
) -> Vec<NewName> {
    // The names in each folder that are taken, in lower case, and where each stem is to be tried from.
    let mut taken: HashMap<PathBuf, Option<HashSet<String>>> = HashMap::new();
    let mut next: HashMap<(PathBuf, String), u64> = HashMap::new();
    let mut names = Vec::with_capacity(photos.len());
    for (photo, stem) in photos {
        let kept = |why: &str| NewName::Kept { why: why.to_string() };
        let stem = match stem {
            Ok(stem) => stem,
            Err(why) => {
                names.push(kept(why));
                continue;
            }
        };
        let (Some(folder), Some(own)) = (photo.parent(), photo.file_name().and_then(|n| n.to_str())) else {
            names.push(kept(
                "The name of this photo is not valid Unicode, so FastTagger does not change it.",
            ));
            continue;
        };
        let extension = own.rfind('.').filter(|at| *at > 0).map_or("", |at| &own[at..]);
        let names_here = taken.entry(folder.to_path_buf()).or_insert_with(|| {
            names_in(folder)
                .ok()
                .map(|names| names.iter().map(|name| name.to_lowercase()).collect())
        });
        let Some(names_here) = names_here else {
            names.push(kept("The folder of this photo cannot be listed."));
            continue;
        };
        let own_lower = own.to_lowercase();
        let from = next.entry((folder.to_path_buf(), stem.to_lowercase())).or_insert(0);
        let mut number = *from;
        let chosen = loop {
            let candidate = match number {
                0 => format!("{stem}{extension}"),
                n => format!("{stem}-{n}{extension}"),
            };
            let lower = candidate.to_lowercase();
            if lower == own_lower {
                break None;
            }
            if !names_here.contains(&lower) {
                break Some(candidate);
            }
            number += 1;
        };
        match chosen {
            None => names.push(NewName::Same),
            Some(name) => {
                *from = number + 1;
                names_here.remove(&own_lower);
                names_here.insert(name.to_lowercase());
                // The name that this photo gives up may be one that a later photo of its stem wants.
                if let Some((stem_of_own, number_of_own)) = stem_and_number(own) {
                    let at = next.entry((folder.to_path_buf(), stem_of_own)).or_insert(0);
                    *at = (*at).min(number_of_own);
                }
                names.push(NewName::To { name });
            }
        }
    }
    names
}

/// The stem (in lower case) and the copy number of a name of the form that [`new_names`] gives.
fn stem_and_number(name: &str) -> Option<(String, u64)> {
    let stem = name.rfind('.').filter(|at| *at > 0).map_or(name, |at| &name[..at]);
    let (base, number) = match stem.rsplit_once('-') {
        Some((base, digits)) if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) => {
            (base, digits.parse().ok()?)
        }
        _ => (stem, 0),
    };
    Some((base.to_lowercase(), number))
}

/// One line of the rename: a photo, its date taken, and what becomes of its name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenameLine {
    pub photo: PathBuf,
    /// The date taken, as it is shown, if the photo has one.
    pub taken: Option<String>,
    pub name: NewName,
}

// -------------------------------------------------------------------------------------------------
// The check of a photo (FPT's example 11, "-validate")

/// How a photo came through the check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Read whole, editable, and nothing to say.
    Good,
    /// Read and editable, with something to know.
    Notes,
    /// Read, and not editable: the first line says why.
    ReadOnly,
    /// It cannot be read: the line says why.
    Unreadable,
}

/// What the check found in one photo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Validation {
    pub photo: String,
    pub verdict: Verdict,
    pub lines: Vec<String>,
}

/// The containers that a keyword edit writes (`MWG:Keywords`: XMP, and IPTC).
const KEYWORD_CONTAINERS: [Container; 2] = [Container::Iptc, Container::Xmp];

/// What the check says of a photo that was read whole.
fn verdict_of(facts: &plan::FileFacts) -> (Verdict, Vec<String>) {
    let mut lines = Vec::new();
    let read_only = plan::read_only_reason(facts);
    if let Some(refusal) = &read_only {
        lines.push(refusal.message.clone());
    }
    for occurrence in &facts.snapshot.occurrences {
        if occurrence.family0 == NOTES
            && occurrence.tag.name == "Warning"
            && let MetadataValue::Scalar(text) = &occurrence.value
            && !lines.contains(text)
        {
            lines.push(text.clone());
        }
    }
    if facts.profile.digest == DigestState::Stale {
        lines.push(
            "The IPTC digest is not the one of the IPTC data: another program changed the IPTC data, and its XMP may say something else."
                .to_string(),
        );
    }
    if read_only.is_none() {
        for risk in facts.structure.risks_for(&KEYWORD_CONTAINERS) {
            let said = format!("A keyword edit: {}", risk.sentence());
            if !lines.contains(&said) {
                lines.push(said);
            }
        }
    }
    let verdict = match (read_only, lines.is_empty()) {
        (Some(_), _) => Verdict::ReadOnly,
        (None, true) => Verdict::Good,
        (None, false) => Verdict::Notes,
    };
    (verdict, lines)
}

// -------------------------------------------------------------------------------------------------
// The engine's functions for them

impl Engine {
    /// Whether a hierarchical field's keywords go to the field with this ID.
    fn is_flat_field(&self, field_id: &str) -> bool {
        self.fields()
            .iter()
            .any(|field| field.flat_field.as_deref() == Some(field_id))
    }

    /// Writes what the photos hold on disk of these fields (by ID) into a CSV file: a header with
    /// [`SOURCE_FILE`] and each field's first tag, then a row for each photo that can be read
    /// (FPT's example 8). Pending changes are not in it. `stop` is looked at between photos; a stopped
    /// export writes no file. The file is replaced if it is there ([`export_file`]).
    pub fn export_csv(
        &self,
        photos: &[PathBuf],
        field_ids: &[String],
        delimiter: Delimiter,
        file: &Path,
        stop: &dyn Fn() -> bool,
        progress: &mut dyn FnMut(usize),
    ) -> Result<Option<ExportReport>> {
        let file = export_file(file)?;
        let chosen: Vec<usize> = field_ids
            .iter()
            .map(|id| self.fields().iter().position(|field| field.id == *id))
            .collect::<Option<_>>()
            .ok_or_else(|| Error::invalid("there is no such field"))?;
        let mut header = vec![SOURCE_FILE.to_string()];
        header.extend(
            chosen
                .iter()
                .map(|at| self.fields()[*at].tags.first().cloned().unwrap_or_default()),
        );
        let mut rows = vec![header];
        let mut report = ExportReport {
            file: file.to_string_lossy().into_owned(),
            rows: 0,
            not_read: Vec::new(),
            not_shown: 0,
        };
        for (done, photo) in photos.iter().enumerate() {
            if stop() {
                return Ok(None);
            }
            match self.field_values(photo, &[]) {
                Ok(values) => {
                    let mut row = vec![photo.to_string_lossy().into_owned()];
                    for at in &chosen {
                        let value = &values[*at];
                        report.not_shown += usize::from(matches!(value, FieldValue::Unsupported(_)));
                        row.push(csv_value(value));
                    }
                    rows.push(row);
                    report.rows += 1;
                }
                Err(e) => report.not_read.push((photo.to_string_lossy().into_owned(), e.into())),
            }
            progress(done + 1);
        }
        let text = csv_text(&rows, delimiter);
        std::fs::write(&file, text).map_err(|e| Error::io("saving the CSV file", &file, &e))?;
        Ok(Some(report))
    }

    /// Reads a CSV file and says what it holds for the selected photos ([`csv_import`]). Nothing is
    /// staged.
    pub fn csv_import(&self, file: &Path, photos: &[PathBuf]) -> Result<CsvImport> {
        csv_import(file, &read_csv(file)?, photos, self.fields())
    }

    /// Stages what a CSV file holds for the photos that it names: per keyword column, each photo gets
    /// the keywords of its cell, an empty cell changes nothing, and `''` removes the field's keywords.
    /// A hierarchical field is staged before the field that its keywords go to, so that the photo
    /// holds exactly what the file says in both.
    pub fn stage_csv(&self, import: &CsvImport) -> Result<StagedEach> {
        let mut fields: Vec<(&str, &str)> = import.fields();
        fields.sort_by_key(|(id, _)| self.is_flat_field(id));
        let mut staged = StagedEach::default();
        for (field_id, label) in fields {
            let mut each: Vec<(PathBuf, EditAction)> = Vec::new();
            for photo in &import.photos {
                let cell = photo.values.iter().find(|(id, _)| id == field_id).map(|(_, cell)| cell);
                let action = match cell {
                    None | Some(CellValue::Keep) => continue,
                    Some(CellValue::Clear) => EditAction::Clear,
                    Some(CellValue::List(items)) => EditAction::Set(FieldValue::List(items.clone())),
                };
                each.push((photo.photo.clone(), action));
            }
            if !each.is_empty() {
                staged
                    .fields
                    .push((label.to_string(), self.stage_each(field_id, &each)?));
            }
        }
        Ok(staged)
    }

    /// The keyword fields of a photo as it is on disk, for copying them to others.
    pub fn reference(&self, photo: &Path) -> Result<Reference> {
        let view = self.view(photo)?;
        let fields = self
            .fields()
            .iter()
            .filter(|field| field.holds_keywords() && field.kind() == TagKind::List)
            .map(|field| {
                let shown = view.field(&field.id);
                let (keywords, why_not) = match shown.map(|shown| &shown.value) {
                    Some(FieldValue::List(items)) if !items.is_empty() => (items.clone(), None),
                    Some(FieldValue::Unsupported(what)) => (Vec::new(), Some(format!("it cannot be read: {what}"))),
                    _ => (Vec::new(), Some("the photo holds no keywords in it".to_string())),
                };
                let why_not = why_not.or_else(|| field.writable().err().map(|refusal| refusal.message));
                ReferenceField {
                    field_id: field.id.clone(),
                    label: field.label.clone(),
                    keywords,
                    why_not,
                }
            })
            .collect();
        Ok(Reference {
            path: view.path,
            fields,
        })
    }

    /// Stages the keywords of a reference photo's fields (by ID) for the photos: each photo gets
    /// exactly them, or they are added to its own (FPT's example 1). A field that the reference holds
    /// no keywords in is left as it is, as with ExifTool's `-tagsFromFile`. With [`Copying::Replace`]
    /// a hierarchical field is staged before the field that its keywords go to, so that the photos hold
    /// exactly what the reference holds in both.
    pub fn copy_keywords(
        &self,
        reference: &Reference,
        field_ids: &[String],
        copying: Copying,
        photos: &[PathBuf],
    ) -> Result<StagedEach> {
        let mut chosen: Vec<&ReferenceField> = reference
            .fields
            .iter()
            .filter(|field| field_ids.contains(&field.field_id) && field.why_not.is_none())
            .collect();
        chosen.sort_by_key(|field| self.is_flat_field(&field.field_id));
        let mut staged = StagedEach::default();
        for field in chosen {
            let action = match copying {
                Copying::Replace => EditAction::Set(FieldValue::List(field.keywords.clone())),
                Copying::Add => EditAction::Append(field.keywords.clone()),
            };
            let each: Vec<(PathBuf, EditAction)> = photos.iter().map(|photo| (photo.clone(), action.clone())).collect();
            staged
                .fields
                .push((field.label.clone(), self.stage_each(&field.field_id, &each)?));
        }
        Ok(staged)
    }

    /// The new name of each photo from its date taken ([`sort::date_taken`], [`new_names`]). Nothing
    /// is renamed. `None` when it was stopped.
    pub fn rename_plan(
        &self,
        photos: &[PathBuf],
        stop: &dyn Fn() -> bool,
        progress: &mut dyn FnMut(usize),
    ) -> Result<Option<Vec<RenameLine>>> {
        let mut stems = Vec::with_capacity(photos.len());
        let mut taken = Vec::with_capacity(photos.len());
        for (done, photo) in photos.iter().enumerate() {
            if stop() {
                return Ok(None);
            }
            let moment = Reading::of_head(photo)
                .and_then(|reading| self.backend().read(&reading))
                .map(|snapshot| sort::date_taken(&snapshot));
            let stem = match &moment {
                Ok(Some(moment)) => Ok(date_stem(moment)),
                Ok(None) => Err("The photo has no date taken.".to_string()),
                Err(e) => Err(format!("The photo cannot be read: {}", e.message)),
            };
            taken.push(moment.ok().flatten().map(|moment| moment.to_string()));
            stems.push((photo.clone(), stem));
            progress(done + 1);
        }
        let mut names_in = |folder: &Path| -> std::io::Result<Vec<String>> {
            std::fs::read_dir(folder)?
                .map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
                .collect()
        };
        let names = new_names(&stems, &mut names_in);
        let lines = photos
            .iter()
            .zip(taken)
            .zip(names)
            .map(|((photo, taken), name)| RenameLine {
                photo: photo.clone(),
                taken,
                name,
            })
            .collect();
        Ok(Some(lines))
    }

    /// Gives the photos of the lines the names that they say, one after the other, as a file
    /// operation: nothing is overwritten, and what FastTagger keeps of a photo goes with it
    /// ([`files::rename_each`]). The other lines are not in the report.
    pub fn rename_by_date(
        &self,
        lines: &[RenameLine],
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(usize),
    ) -> Result<FilesReport> {
        let renames: Vec<(PathBuf, String)> = lines
            .iter()
            .filter_map(|line| match &line.name {
                NewName::To { name } => {
                    let stem = name
                        .rfind('.')
                        .filter(|at| *at > 0)
                        .map_or(name.as_str(), |at| &name[..at]);
                    Some((line.photo.clone(), stem.to_string()))
                }
                NewName::Same | NewName::Kept { .. } => None,
            })
            .collect();
        self.rename_each(&renames, cancel, progress)
    }

    /// Checks each photo (FPT's example 11): whether FastTagger reads it whole, whether its keywords
    /// can be edited and why not, what its reader noted, and what a keyword edit would announce. It is
    /// read to its end; nothing is written. `None` when it was stopped.
    pub fn validate(
        &self,
        photos: &[PathBuf],
        stop: &dyn Fn() -> bool,
        progress: &mut dyn FnMut(usize),
    ) -> Result<Option<Vec<Validation>>> {
        let mut found = Vec::with_capacity(photos.len());
        for (done, photo) in photos.iter().enumerate() {
            if stop() {
                return Ok(None);
            }
            let (verdict, lines) = match commit::examine(self.backend(), photo) {
                Ok(facts) => verdict_of(&facts),
                Err(e) if e.kind == ErrorKind::Internal => return Err(e),
                Err(e) => (Verdict::Unreadable, vec![e.message]),
            };
            found.push(Validation {
                photo: photo.to_string_lossy().into_owned(),
                verdict,
                lines,
            });
            progress(done + 1);
        }
        Ok(Some(found))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(text: &str) -> CsvTable {
        parse_csv(text).unwrap()
    }

    fn row(cells: &[&str]) -> Vec<String> {
        cells.iter().map(|cell| (*cell).to_string()).collect()
    }

    #[test]
    fn cells_are_quoted_where_exiftool_quotes_them() {
        // As the oracle wrote them.
        assert_eq!(csv_cell("plain", Delimiter::Comma), "plain");
        assert_eq!(csv_cell("a,b", Delimiter::Comma), "\"a,b\"");
        assert_eq!(csv_cell("a,b", Delimiter::Tab), "a,b");
        assert_eq!(csv_cell("tab\tin", Delimiter::Comma), "tab\tin");
        assert_eq!(csv_cell("tab\tin", Delimiter::Tab), "\"tab\tin\"");
        assert_eq!(csv_cell(" lead", Delimiter::Tab), "\" lead\"");
        assert_eq!(csv_cell("line\nbreak", Delimiter::Comma), "\"line\nbreak\"");
        assert_eq!(csv_cell("three \"quoted\"", Delimiter::Tab), "\"three \"\"quoted\"\"\"");
        assert_eq!(csv_cell("", Delimiter::Tab), "");
    }

    #[test]
    fn what_is_written_is_read_back_cell_for_cell_with_either_delimiter() {
        let rows = vec![
            row(&["SourceFile", "Keywords", "Title"]),
            row(&["/p/a.jpg", "one; two, with comma; three \"quoted\"", " lead"]),
            row(&["/p/b.jpg", "", "line\r\nbreak\tand tab"]),
            row(&["/p/c.jpg", "''", "end space "]),
        ];
        for delimiter in [Delimiter::Tab, Delimiter::Comma] {
            let read = table(&csv_text(&rows, delimiter));
            assert_eq!(read.delimiter, delimiter);
            assert_eq!(read.header, rows[0]);
            let cells: Vec<Vec<String>> = read.rows.iter().map(|(_, cells)| cells.clone()).collect();
            assert_eq!(cells, rows[1..]);
            assert_eq!(read.rows.iter().map(|(line, _)| *line).collect::<Vec<_>>(), [2, 3, 5]);
        }
    }

    #[test]
    fn a_file_of_a_spreadsheet_is_read_with_its_mark_crlf_and_empty_lines() {
        let read = table("\u{feff}SourceFile,Keywords\r\n/p/a.jpg,x\r\n\r\n/p/b.jpg,\"y,z\"\r\n");
        assert_eq!(read.header, ["SourceFile", "Keywords"]);
        assert_eq!(
            read.rows,
            [(2, row(&["/p/a.jpg", "x"])), (4, row(&["/p/b.jpg", "y,z"]))]
        );
        // The last line without its end.
        let read = table("SourceFile\tKeywords\n/p/a.jpg\tx");
        assert_eq!(read.rows, [(2, row(&["/p/a.jpg", "x"]))]);
        let open = parse_csv("SourceFile,Keywords\n/p/a.jpg,\"x\n").unwrap_err();
        assert!(open.message.contains("line 2"), "{}", open.message);
        assert!(parse_csv("").is_err());
    }

    #[test]
    fn a_cell_is_kept_cleared_or_a_list_of_keywords() {
        assert_eq!(cell_value(""), CellValue::Keep);
        assert_eq!(cell_value("  "), CellValue::Keep);
        assert_eq!(cell_value(";;"), CellValue::Keep);
        assert_eq!(cell_value("''"), CellValue::Clear);
        assert_eq!(cell_value(" '' "), CellValue::Clear);
        assert_eq!(
            cell_value("x1;x2 ; x3;x1"),
            CellValue::List(row(&["x1", "x2", "x3"])),
            "split at semicolons, trimmed, each once"
        );
        assert_eq!(cell_value("a\r\nb"), CellValue::List(row(&["a b"])));
        assert_eq!(
            cell_value("+++x"),
            CellValue::List(row(&["+++x"])),
            "a cell is no entry"
        );
    }

    fn field(id: &str, label: &str, tags: &[&str]) -> FieldDefinition {
        FieldDefinition {
            id: id.to_string(),
            label: label.to_string(),
            tags: tags.iter().map(|tag| (*tag).to_string()).collect(),
            multiline: false,
            legacy_size: None,
            legacy_db: None,
            flat_field: None,
            provenance: "user".to_string(),
        }
    }

    fn used(header: &[&str], fields: &[FieldDefinition]) -> Vec<ColumnUse> {
        column_uses(&row(header), fields)
            .into_iter()
            .map(|(_, used)| used)
            .collect()
    }

    fn of(id: &str, label: &str) -> ColumnUse {
        ColumnUse::Field {
            field_id: id.to_string(),
            label: label.to_string(),
        }
    }

    #[test]
    fn columns_go_to_the_keyword_field_that_writes_their_tag_and_others_are_named_with_the_reason() {
        let defaults = plan::default_fields();
        for name in [
            "Keywords",
            "keywords",
            "IPTC:Keywords",
            "Subject",
            "XMP-dc:Subject",
            "XMP:Subject",
            "XMP:XMP-dc:Subject",
            "MWG:Keywords",
        ] {
            assert_eq!(used(&[name], &defaults), [of("keywords", "Keywords")], "{name}");
        }
        for name in [
            "HierarchicalSubject",
            "XMP-lr:HierarchicalSubject",
            "Hierarchical Keywords",
        ] {
            assert_eq!(
                used(&[name], &defaults),
                [of("hierarchical-keywords", "Hierarchical Keywords")],
                "{name}"
            );
        }
        let not = |why: &str| ColumnUse::NotUsed { why: why.to_string() };
        assert_eq!(
            used(&["sourcefile", "Title", "ImageSize", "Keywords", "Subject"], &defaults),
            [
                ColumnUse::SourceFile,
                not("only keywords are edited"),
                not("no field of the settings has this tag"),
                of("keywords", "Keywords"),
                not("an earlier column has the keywords of Keywords"),
            ]
        );
        // FPT's own default: one field for IPTC:Keywords and one for XMP-dc:Subject.
        let fpt = [
            field("k", "Keywords", &["IPTC:Keywords"]),
            field("s", "Subject", &["XMP-dc:Subject"]),
        ];
        assert_eq!(
            used(&["IPTC:Keywords", "XMP-dc:Subject", "Keywords"], &fpt),
            [
                of("k", "Keywords"),
                of("s", "Subject"),
                not("an earlier column has the keywords of Keywords")
            ]
        );
        let both = [field("a", "A", &["MWG:Keywords"]), field("b", "B", &["IPTC:Keywords"])];
        assert_eq!(
            used(&["IPTC:Keywords"], &both),
            [not("the fields A and B all have this tag")]
        );
    }

    #[test]
    fn rows_go_to_the_selected_photo_of_their_full_path_in_any_case_of_letters() {
        let fields = plan::default_fields();
        let photos: Vec<PathBuf> = ["/p/a.jpg", "/p/B.jpg", "/p/c.jpg", "/p/d.jpg"]
            .iter()
            .map(PathBuf::from)
            .collect();
        let text = "Keywords\tSourceFile\n\
                    x;y\t/p/a.jpg\n\
                    z\t/p/b.JPG\n\
                    \t/p/c.jpg\n\
                    w\tc.jpg\n\
                    v\t/q/a.jpg\n\
                    1\t/p/d.jpg\n\
                    2\t/P/D.JPG\n";
        let found = csv_import(Path::new("/f.csv"), &table(text), &photos, &fields).unwrap();
        let values = |items: &[&str]| vec![("keywords".to_string(), CellValue::List(row(items)))];
        assert_eq!(
            found.photos,
            [
                CsvPhoto {
                    photo: photos[0].clone(),
                    line: 2,
                    values: values(&["x", "y"])
                },
                CsvPhoto {
                    photo: photos[1].clone(),
                    line: 3,
                    values: values(&["z"])
                },
                CsvPhoto {
                    photo: photos[2].clone(),
                    line: 4,
                    values: vec![("keywords".to_string(), CellValue::Keep)]
                },
            ]
        );
        assert_eq!(found.elsewhere, [(5, "c.jpg".to_string()), (6, "/q/a.jpg".to_string())]);
        assert_eq!(found.twice, ["/p/d.jpg"]);
        assert_eq!(found.unnamed, 0);
        let none = csv_import(Path::new("/f.csv"), &table("Keywords\nx\n"), &photos, &fields).unwrap_err();
        assert!(none.message.contains("SourceFile"));
    }

    #[test]
    fn rows_of_10000_photos_are_matched_in_linear_time() {
        let fields = plan::default_fields();
        let photos: Vec<PathBuf> = (0..10_000)
            .map(|i| PathBuf::from(format!("/p/IMG_{i:05}.jpg")))
            .collect();
        let mut rows = vec![row(&["SourceFile", "Keywords"])];
        rows.extend(
            (0..10_000)
                .rev()
                .map(|i| vec![format!("/p/img_{i:05}.JPG"), format!("k{i}; all")]),
        );
        let read = table(&csv_text(&rows, Delimiter::Comma));
        let found = csv_import(Path::new("/f.csv"), &read, &photos, &fields).unwrap();
        assert_eq!(found.photos.len(), 10_000);
        assert!(found.elsewhere.is_empty() && found.twice.is_empty() && found.unnamed == 0);
        // In the order of the file.
        assert_eq!(found.photos[0].photo, photos[9_999]);
        assert_eq!(found.photos[0].values[0].1, CellValue::List(row(&["k9999", "all"])));
    }

    fn names(photos: &[(&str, Option<&str>)], folder: &[&str]) -> Vec<NewName> {
        let photos: Vec<(PathBuf, std::result::Result<String, String>)> = photos
            .iter()
            .map(|(name, stem)| {
                let stem = stem.map(str::to_string).ok_or_else(|| "no date".to_string());
                (PathBuf::from("/p").join(name), stem)
            })
            .collect();
        let listed: Vec<String> = folder.iter().map(|name| (*name).to_string()).collect();
        new_names(&photos, &mut |_| Ok(listed.clone()))
    }

    fn to(name: &str) -> NewName {
        NewName::To { name: name.to_string() }
    }

    #[test]
    fn new_names_get_copy_numbers_as_exiftool_gives_them() {
        const DAY: &str = "20190623_152738";
        // The oracle's run: one photo has the name already, three get -1 to -3, one
        // without a date keeps its name.
        let folder = ["20190623_152738.jpg", "p1.jpg", "p2.jpg", "p3.jpg", "p4b.jpg"];
        let photos = [
            ("20190623_152738.jpg", Some(DAY)),
            ("p1.jpg", Some(DAY)),
            ("p2.jpg", Some(DAY)),
            ("p3.jpg", Some(DAY)),
            ("p4b.jpg", None),
        ];
        assert_eq!(
            names(&photos, &folder),
            [
                NewName::Same,
                to("20190623_152738-1.jpg"),
                to("20190623_152738-2.jpg"),
                to("20190623_152738-3.jpg"),
                NewName::Kept {
                    why: "no date".to_string()
                },
            ]
        );
        // Named so already, with a copy number: it stays.
        let folder = ["20190623_152738.jpg", "20190623_152738-1.jpg"];
        assert_eq!(names(&[("20190623_152738-1.jpg", Some(DAY))], &folder), [NewName::Same]);
        // The extension stays as it is, and letters of another case are the same name.
        let folder = ["20190623_152738.jpg", "x.JPG"];
        assert_eq!(names(&[("x.JPG", Some(DAY))], &folder), [to("20190623_152738-1.JPG")]);
        // A photo takes the lowest free number, and gives its own name up.
        let folder = ["20190623_152738.jpg", "20190623_152738-3.jpg", "q.jpg"];
        assert_eq!(
            names(&[("20190623_152738-3.jpg", Some(DAY)), ("q.jpg", Some(DAY))], &folder),
            [to("20190623_152738-1.jpg"), to("20190623_152738-2.jpg")]
        );
        // A name that a photo gives up is free for a later one of that stem, below the numbers given out.
        let folder = ["20190623_152738.jpg", "p1.jpg", "p2.jpg"];
        let photos = [
            ("p1.jpg", Some(DAY)),
            ("20190623_152738.jpg", Some("20200101_000000")),
            ("p2.jpg", Some(DAY)),
        ];
        assert_eq!(
            names(&photos, &folder),
            [
                to("20190623_152738-1.jpg"),
                to("20200101_000000.jpg"),
                to("20190623_152738.jpg")
            ]
        );
        // A photo of another date gives up the name that a later photo wants.
        let folder = ["20190623_152738.jpg", "q.jpg"];
        assert_eq!(
            names(
                &[("20190623_152738.jpg", Some("20200101_000000")), ("q.jpg", Some(DAY))],
                &folder
            ),
            [to("20200101_000000.jpg"), to("20190623_152738.jpg")]
        );
    }

    #[test]
    fn ten_thousand_photos_of_one_second_get_their_names_in_linear_time() {
        let photos: Vec<(PathBuf, std::result::Result<String, String>)> = (0..10_000)
            .map(|i| {
                (
                    PathBuf::from(format!("/p/IMG_{i:05}.jpg")),
                    Ok("20200101_000000".to_string()),
                )
            })
            .collect();
        let listed: Vec<String> = (0..10_000).map(|i| format!("IMG_{i:05}.jpg")).collect();
        let started = std::time::Instant::now();
        let found = new_names(&photos, &mut |_| Ok(listed.clone()));
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(found[0], to("20200101_000000.jpg"));
        assert_eq!(found[9_999], to("20200101_000000-9999.jpg"));
        let distinct: HashSet<String> = found
            .iter()
            .map(|name| match name {
                NewName::To { name } => name.clone(),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(distinct.len(), 10_000);
    }

    #[test]
    fn an_export_is_written_only_into_a_text_file() {
        assert_eq!(export_file(Path::new("/p/out")).unwrap(), Path::new("/p/out.csv"));
        assert_eq!(export_file(Path::new("/p/out.CSV")).unwrap(), Path::new("/p/out.CSV"));
        assert_eq!(export_file(Path::new("/p/out.tsv")).unwrap(), Path::new("/p/out.tsv"));
        assert!(export_file(Path::new("/p/IMG_1.jpg")).is_err());
        assert!(export_file(Path::new("/p/IMG_1.heic")).is_err());
    }

    #[test]
    fn values_go_into_cells_as_lists_with_semicolons_and_nothing_for_what_is_not_shown() {
        assert_eq!(csv_value(&FieldValue::List(row(&["a", "b c"]))), "a; b c");
        assert_eq!(csv_value(&FieldValue::Text("t".to_string())), "t");
        assert_eq!(csv_value(&FieldValue::Missing), "");
        assert_eq!(csv_value(&FieldValue::Unsupported("binary".to_string())), "");
        assert_eq!(
            cell_value(&csv_value(&FieldValue::List(row(&["a", "b c"])))),
            CellValue::List(row(&["a", "b c"]))
        );
    }
}
