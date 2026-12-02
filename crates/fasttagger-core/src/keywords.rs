//! The keyword compiler (SPEC.md §7): parse → ordered tree → expand → serialise, and the
//! state of the checkbox chooser. Everything here is pure: no file is opened, nothing is
//! written, and the same input always gives the same output.
//!
//! Keyword list files are read in place and never changed. The grammar is the one FPT documents
//! ("Using Hierarchical Keywords"); every rule beyond the documented ones has its classification
//! (SPEC.md §3.1, §7.1). A line that cannot be trusted is reported with its place
//! and cannot be chosen; nothing is dropped or normalised silently.

use crate::model::{EditAction, FieldValue};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Keyword,
    /// `[name]`: for organising a list; written only with "Include Parent [Categories]".
    Category,
    /// `{name}`: another name for the keyword above it; written with "Include {Synonyms}".
    Synonym,
}

/// A located finding in a keyword file (SPEC.md §7.5: "the file, line, column, keyword and cause").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostic {
    pub file: String,
    /// 1-based.
    pub line: usize,
    /// 1-based, in characters.
    pub column: usize,
    pub keyword: String,
    pub cause: String,
    /// An error makes the line (and what is below it) impossible to choose; a note does not.
    pub error: bool,
}

/// One line of a keyword file that is not blank.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Line {
    pub kind: Kind,
    /// The text as written, without the brackets or braces and without trailing white space.
    pub text: String,
    /// The number of indentation characters.
    pub indent: usize,
    /// 1-based line number.
    pub line: usize,
    /// The index of the line this one is under, if any. Never a synonym.
    pub parent: Option<usize>,
    /// Why this line cannot be chosen, if so.
    pub problem: Option<String>,
}

/// A parsed keyword file: its lines in order, and what was found wrong with it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeywordFile {
    pub name: String,
    pub lines: Vec<Line>,
    pub diagnostics: Vec<Diagnostic>,
    /// The SHA-256 of the file's bytes.
    pub sha256: String,
}

/// Decodes a text file of unknown origin (a keyword list, a settings export): UTF-8 (a
/// byte-order mark is skipped), UTF-16 with a byte-order mark, and otherwise Windows-1252,
/// which is reported.
pub(crate) fn decode(bytes: &[u8]) -> (String, Option<&'static str>) {
    if let Some(rest) = bytes.strip_prefix(&[0xef, 0xbb, 0xbf])
        && let Ok(text) = std::str::from_utf8(rest)
    {
        return (text.to_string(), None);
    }
    for (mark, big_endian) in [([0xff, 0xfe], false), ([0xfe, 0xff], true)] {
        if let Some(rest) = bytes.strip_prefix(&mark) {
            let units: Vec<u16> = rest
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| {
                    if big_endian {
                        u16::from_be_bytes(*pair)
                    } else {
                        u16::from_le_bytes(*pair)
                    }
                })
                .collect();
            return match String::from_utf16(&units) {
                Ok(text) if rest.len() % 2 == 0 => (text, None),
                _ => (
                    String::from_utf16_lossy(&units),
                    Some("the file is marked as UTF-16 but is not valid UTF-16"),
                ),
            };
        }
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => (text.to_string(), None),
        Err(_) => (
            bytes.iter().map(|byte| windows_1252(*byte)).collect(),
            Some("the file is not UTF-8; it was read as Windows-1252"),
        ),
    }
}

fn windows_1252(byte: u8) -> char {
    const HIGH: [char; 32] = [
        '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8d}', 'Ž', '\u{8f}', '\u{90}', '‘',
        '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9d}', 'ž', 'Ÿ',
    ];
    match byte {
        0x80..=0x9f => HIGH[usize::from(byte - 0x80)],
        _ => char::from(byte),
    }
}

/// Parses the bytes of a keyword file. It never fails: what cannot be understood is in the
/// diagnostics, with its place.
pub fn parse(name: &str, bytes: &[u8]) -> KeywordFile {
    let (text, encoding_note) = decode(bytes);
    let mut file = KeywordFile {
        name: name.to_string(),
        lines: Vec::new(),
        diagnostics: Vec::new(),
        sha256: crate::model::hex(&Sha256::digest(bytes)),
    };
    if let Some(note) = encoding_note {
        file.diagnostics.push(Diagnostic {
            file: name.to_string(),
            line: 1,
            column: 1,
            keyword: String::new(),
            cause: note.to_string(),
            error: false,
        });
    }
    // The lines above the current one that can have lines under them: (indentation, index).
    let mut above: Vec<(usize, usize)> = Vec::new();
    // The indentation of the last synonym line, to find lines that are indented under it.
    let mut last_synonym: Option<usize> = None;
    let normalised = text.replace("\r\n", "\n").replace('\r', "\n");
    for (number, raw) in normalised.split('\n').enumerate() {
        let body = raw.trim_start_matches([' ', '\t']);
        let indent = raw.chars().count() - body.chars().count();
        let body = body.trim_end();
        if body.is_empty() {
            continue;
        }
        let enclosed = |open: char, close: char| {
            body.strip_prefix(open)
                .and_then(|rest| rest.strip_suffix(close))
                .map(str::trim)
        };
        let (kind, text) = match (enclosed('[', ']'), enclosed('{', '}')) {
            (Some(inner), _) => (Kind::Category, inner),
            (_, Some(inner)) => (Kind::Synonym, inner),
            _ => (Kind::Keyword, body),
        };
        let mut note = |cause: &str, error: bool| {
            file.diagnostics.push(Diagnostic {
                file: name.to_string(),
                line: number + 1,
                column: indent + 1,
                keyword: text.to_string(),
                cause: cause.to_string(),
                error,
            });
        };

        while above.last().is_some_and(|(depth, _)| *depth >= indent) {
            above.pop();
        }
        let parent = above.last().copied();
        let mut problem: Option<&str> = None;
        if text.is_empty() {
            problem = Some("the name is empty");
        } else if text.contains('|') || text.contains(';') {
            problem = Some("the name contains | or ; and could not be told apart from a path or a list when written");
        } else if text.chars().any(char::is_control) {
            problem = Some("the name contains a control character");
        }
        if last_synonym.is_some_and(|depth| indent > depth) {
            problem = problem.or(Some(
                "the line is indented under a synonym; a synonym has nothing under it",
            ));
        } else {
            last_synonym = None;
        }
        if kind == Kind::Synonym {
            match parent {
                Some((_, index)) if file.lines[index].kind == Kind::Keyword => {}
                _ => problem = problem.or(Some("a synonym belongs under a keyword; there is none above it")),
            }
            last_synonym = Some(indent);
        }
        let expected = parent.map_or(0, |(depth, _)| depth + 1);
        if indent > expected && problem.is_none() {
            note(
                "the line is indented more than one level deeper than the line it is under; it is taken as one level deeper",
                false,
            );
        }
        if body.contains('\t') && problem.is_none() {
            note(
                "the line holds a tab after its first cell; the whole line is the name",
                false,
            );
        }
        if let Some(cause) = problem {
            note(cause, true);
        }
        let index = file.lines.len();
        file.lines.push(Line {
            kind,
            text: text.to_string(),
            indent,
            line: number + 1,
            parent: parent.map(|(_, index)| index),
            problem: problem.map(str::to_string),
        });
        if kind != Kind::Synonym {
            above.push((indent, index));
        }
    }
    file
}

/// A keyword or a category of the library.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Node {
    pub kind: Kind,
    pub text: String,
    pub parent: Option<usize>,
    pub children: Vec<usize>,
    /// The other names of a keyword, in the order they were found.
    pub synonyms: Vec<String>,
    /// 0 for a top-level node.
    pub depth: usize,
    /// Where it is defined: the index of the file and the line. The first is its place.
    pub sources: Vec<(usize, usize)>,
    /// Why neither this node nor anything under it can be chosen, if so.
    pub problem: Option<String>,
}

/// The keywords of all active files, merged into one ordered tree (SPEC.md §7.2). A node is
/// identified by its position (its index here), never by its text: two keywords with the same
/// name under different parents are two nodes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Library {
    /// The names of the files, in the order of the settings list.
    pub files: Vec<String>,
    pub nodes: Vec<Node>,
    /// The top-level nodes, in order.
    pub roots: Vec<usize>,
    pub diagnostics: Vec<Diagnostic>,
    /// A hash of the files' contents and order: the version of the library.
    pub fingerprint: String,
}

impl Library {
    /// Merges parsed files in the given order. The same path defined twice is one node at the
    /// place of its first definition; the synonyms of both are kept, and the second place is
    /// noted.
    pub fn build(files: &[KeywordFile]) -> Library {
        let mut library = Library {
            files: files.iter().map(|file| file.name.clone()).collect(),
            nodes: Vec::new(),
            roots: Vec::new(),
            diagnostics: Vec::new(),
            fingerprint: String::new(),
        };
        let mut hasher = Sha256::new();
        for (file_index, file) in files.iter().enumerate() {
            hasher.update(file.name.as_bytes());
            hasher.update([0]);
            hasher.update(file.sha256.as_bytes());
            hasher.update([0]);
            library.diagnostics.extend(file.diagnostics.iter().cloned());
            // The node of each line of this file (a synonym has the node of its keyword).
            let mut node_of: Vec<Option<usize>> = Vec::with_capacity(file.lines.len());
            for line in &file.lines {
                let parent = line.parent.and_then(|index| node_of.get(index).copied().flatten());
                if line.kind == Kind::Synonym {
                    if let (Some(keyword), None) = (parent, &line.problem)
                        && !library.nodes[keyword].synonyms.contains(&line.text)
                    {
                        library.nodes[keyword].synonyms.push(line.text.clone());
                    }
                    node_of.push(parent);
                    continue;
                }
                let siblings = match parent {
                    Some(parent) => &library.nodes[parent].children,
                    None => &library.roots,
                };
                let existing = siblings.iter().copied().find(|sibling| {
                    library.nodes[*sibling].kind == line.kind && library.nodes[*sibling].text == line.text
                });
                let node = match existing {
                    Some(node) => {
                        let (first_file, first_line) = library.nodes[node].sources[0];
                        library.diagnostics.push(Diagnostic {
                            file: file.name.clone(),
                            line: line.line,
                            column: line.indent + 1,
                            keyword: line.text.clone(),
                            cause: format!(
                                "the same entry is already defined in {} at line {first_line}; they are one entry",
                                library.files[first_file]
                            ),
                            error: false,
                        });
                        library.nodes[node].sources.push((file_index, line.line));
                        if library.nodes[node].problem.is_none() {
                            library.nodes[node].problem = line.problem.clone();
                        }
                        node
                    }
                    None => {
                        // The same name as a keyword in one place and as a category in another
                        // is two entries. It is said, because the user may have meant one.
                        let other_kind = siblings
                            .iter()
                            .copied()
                            .find(|sibling| library.nodes[*sibling].text == line.text);
                        if let Some(other) = other_kind {
                            let (first_file, first_line) = library.nodes[other].sources[0];
                            let what = |kind: Kind| {
                                if kind == Kind::Category {
                                    "a category"
                                } else {
                                    "a keyword"
                                }
                            };
                            library.diagnostics.push(Diagnostic {
                                file: file.name.clone(),
                                line: line.line,
                                column: line.indent + 1,
                                keyword: line.text.clone(),
                                cause: format!(
                                    "this name is {} here and {} in {} at line {first_line}; they are two entries",
                                    what(line.kind),
                                    what(library.nodes[other].kind),
                                    library.files[first_file]
                                ),
                                error: false,
                            });
                        }
                        let node = library.nodes.len();
                        library.nodes.push(Node {
                            kind: line.kind,
                            text: line.text.clone(),
                            parent,
                            children: Vec::new(),
                            synonyms: Vec::new(),
                            depth: parent.map_or(0, |parent| library.nodes[parent].depth + 1),
                            sources: vec![(file_index, line.line)],
                            problem: line.problem.clone(),
                        });
                        match parent {
                            Some(parent) => library.nodes[parent].children.push(node),
                            None => library.roots.push(node),
                        }
                        node
                    }
                };
                node_of.push(Some(node));
            }
        }
        library.fingerprint = crate::model::hex(&hasher.finalize());
        library
    }

    /// The nodes from the top down to `node`, the node itself last.
    pub fn chain(&self, node: usize) -> Vec<usize> {
        let mut chain = vec![node];
        let mut at = node;
        while let Some(parent) = self.nodes.get(at).and_then(|n| n.parent) {
            chain.push(parent);
            at = parent;
        }
        chain.reverse();
        chain
    }

    /// Whether a keyword can be ticked: it is a keyword, and neither it nor anything above it
    /// has a problem (its written path could not be trusted otherwise).
    pub fn can_choose(&self, node: usize) -> bool {
        self.nodes.get(node).is_some_and(|n| n.kind == Kind::Keyword)
            && self.chain(node).iter().all(|n| self.nodes[*n].problem.is_none())
    }

    /// Whether a category, or a keyword or one of its synonyms, contains `query`, which is in lower
    /// case, without regard to case.
    pub fn contains(&self, node: usize, query: &str) -> bool {
        self.nodes.get(node).is_some_and(|entry| {
            let mut names = std::iter::once(&entry.text).chain(&entry.synonyms);
            names.any(|name| name.to_lowercase().contains(query))
        })
    }

    /// Every node in the order of the list (a parent before what is under it).
    pub fn in_order(&self) -> Vec<usize> {
        let mut order = Vec::with_capacity(self.nodes.len());
        let mut stack: Vec<usize> = self.roots.iter().rev().copied().collect();
        while let Some(node) = stack.pop() {
            order.push(node);
            stack.extend(self.nodes[node].children.iter().rev());
        }
        order
    }

    /// The full path of a node: the keywords from the top down, and the categories among them only
    /// when they are included.
    fn components(&self, node: usize, categories: bool) -> Vec<usize> {
        self.chain(node)
            .into_iter()
            .filter(|n| categories || self.nodes[*n].kind == Kind::Keyword)
            .collect()
    }

    /// The path of a node as a tick writes it (SPEC.md §7.3; FPT's chooser): the keywords above it
    /// that are ticked, the categories above it when they are included, and the node itself.
    fn written_path(&self, node: usize, ticked: &dyn Fn(usize) -> bool, categories: bool) -> Vec<usize> {
        self.chain(node)
            .into_iter()
            .filter(|n| {
                *n == node
                    || match self.nodes[*n].kind {
                        Kind::Category => categories,
                        _ => ticked(*n),
                    }
            })
            .collect()
    }

    /// The keywords that a value of a field belongs to. In a flat field, the keywords of that name.
    /// In a hierarchical field, the keywords whose full path the value is, with or without the
    /// category names; or, where there is none, the keywords that the value ends with, behind some
    /// of the names above them in their order, as a keyword ticked below unticked ones is written.
    pub fn nodes_of(&self, value: &str, hierarchical: bool) -> Vec<usize> {
        let choosable = || (0..self.nodes.len()).filter(|node| self.can_choose(*node));
        if !hierarchical {
            return choosable().filter(|node| self.nodes[*node].text == value).collect();
        }
        let parts: Vec<&str> = value.split('|').collect();
        let names = |nodes: Vec<usize>| -> Vec<&str> { nodes.iter().map(|n| self.nodes[*n].text.as_str()).collect() };
        let full = |node: &usize| {
            [false, true]
                .iter()
                .any(|with| names(self.components(*node, *with)) == parts)
        };
        let exact: Vec<usize> = choosable().filter(full).collect();
        if !exact.is_empty() {
            return exact;
        }
        let Some((last, above)) = parts.split_last() else {
            return Vec::new();
        };
        let ends_with = |node: &usize| {
            let chain = self.chain(*node);
            let mut higher = chain[..chain.len() - 1].iter();
            self.nodes[*node].text == *last && above.iter().all(|name| higher.any(|n| self.nodes[*n].text == *name))
        };
        choosable().filter(ends_with).collect()
    }
}

/// The three boxes of the chooser (FPT: "Include Parent [Categories]", "Include Parent
/// Keywords", "Include {Synonyms}").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct Options {
    pub parents: bool,
    pub categories: bool,
    pub synonyms: bool,
}

/// What a selection writes.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Expansion {
    /// For a hierarchical field: paths with `|` between their parts.
    pub hierarchical: Vec<String>,
    /// For a flat field: single keywords.
    pub flat: Vec<String>,
}

fn push_unique(list: &mut Vec<String>, value: String) {
    if !list.contains(&value) {
        list.push(value);
    }
}

/// Expands the chosen keywords (SPEC.md §7.3). The result depends only on the
/// library, the chosen nodes and the options; the chosen nodes are taken in list order, whatever
/// order they are given in. Nodes that cannot be chosen are skipped.
///
/// - A chosen keyword is written as its path, of the chosen keywords above it and itself
///   (hierarchical), and as its own name (flat). A keyword below keywords that are not chosen is
///   written alone, as in FPT.
/// - With `parents`, each keyword above it is chosen too: all partial paths, left to right.
/// - With `categories`, the category names above a keyword are parts of its path, and each
///   category above a chosen keyword is written like a parent.
/// - With `synonyms`, every written path is written once more for each synonym of one of its
///   keywords, with the synonym in the keyword's place, and the flat list gets the synonyms of
///   the keywords it holds.
pub fn expand(library: &Library, chosen: &[usize], options: Options) -> Expansion {
    expand_ticked(
        library,
        chosen,
        &|node| options.parents || chosen.contains(&node),
        options,
    )
}

/// [`expand`], with the boxes that are ticked: a keyword above a chosen one is a part of its path
/// when its box is ticked, also when it is not chosen now.
fn expand_ticked(library: &Library, chosen: &[usize], ticked: &dyn Fn(usize) -> bool, options: Options) -> Expansion {
    let mut expansion = Expansion::default();
    for node in library.in_order() {
        if !chosen.contains(&node) || !library.can_choose(node) {
            continue;
        }
        for written in library.chain(node) {
            let kind = library.nodes[written].kind;
            let included = written == node
                || (kind == Kind::Keyword && options.parents)
                || (kind == Kind::Category && options.categories);
            if !included {
                continue;
            }
            let parts = library.written_path(written, ticked, options.categories);
            let names: Vec<&str> = parts.iter().map(|part| library.nodes[*part].text.as_str()).collect();
            push_unique(&mut expansion.hierarchical, names.join("|"));
            push_unique(&mut expansion.flat, library.nodes[written].text.clone());
            if options.synonyms {
                for (position, part) in parts.iter().enumerate() {
                    for synonym in &library.nodes[*part].synonyms {
                        let mut with_synonym = names.clone();
                        with_synonym[position] = synonym;
                        push_unique(&mut expansion.hierarchical, with_synonym.join("|"));
                    }
                }
                for synonym in &library.nodes[written].synonyms {
                    push_unique(&mut expansion.flat, synonym.clone());
                }
            }
        }
    }
    expansion
}

/// The single keywords of hierarchical values, in order, each once: `USA|California` gives
/// `USA` and `California` (FPT: "the flattened version").
pub fn flatten(paths: &[String]) -> Vec<String> {
    let mut flat = Vec::new();
    for path in paths {
        for part in path.split('|').map(str::trim).filter(|part| !part.is_empty()) {
            push_unique(&mut flat, part.to_string());
        }
    }
    flat
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tick {
    Unchecked,
    /// Not ticked itself, but something under it is.
    Partial,
    Checked,
}

/// One visible row of the chooser: the tree is shown as a flat list of the rows that are not
/// folded away (SPEC.md §11.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Row {
    pub node: usize,
    pub depth: usize,
    pub kind: Kind,
    /// The name as the list shows it: `[category]`, or the keyword with its `{synonyms}`.
    pub label: String,
    pub has_children: bool,
    pub expanded: bool,
    pub tick: Tick,
    /// Whether the box can be ticked.
    pub enabled: bool,
    /// The search found this row.
    pub found: bool,
}

/// The state of the checkbox chooser for one field: which boxes are ticked, which branches are
/// open, the three options, and the `+` field. It belongs to a view; the core needs none of it.
///
/// The chooser changes only what the user touches. A value that the field already holds stays
/// exactly as it is while its keyword stays ticked; it goes when its keyword is unticked. A
/// keyword that is ticked now is written as the options say. A value that is in no list is in
/// the `+` field, where it can be edited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chooser {
    /// The version of the library the ticks belong to.
    pub fingerprint: String,
    pub checked: Vec<bool>,
    pub expanded: Vec<bool>,
    pub options: Options,
    /// The `+` field: keywords that are in no list, each ended by a semicolon.
    pub extra: String,
    /// Whether the field takes paths (a hierarchical field) or single keywords.
    pub hierarchical: bool,
    /// The row that the search found last.
    pub found: Option<usize>,
    /// The values the field held when the chooser was opened that belong to keywords of the
    /// list, each with the nodes it ticked.
    held: Vec<(String, Vec<usize>)>,
    /// The values the field held when the chooser was opened that are in no list: they are in the
    /// `+` field, and they stay as they are, also a flat value that holds a `|`.
    held_extra: Vec<String>,
    /// The `+` field as `open` made it. While `extra` is still this text, the user has not edited
    /// the field, and `values` returns `held_extra` as it is: white space at the ends of a value
    /// and a `;` inside it are the file's own: only what the user touches changes (SPEC.md §7.3, §7.4).
    opened_extra: String,
}

fn split_list(text: &str) -> Vec<String> {
    let mut items = Vec::new();
    for item in text.split(';').map(str::trim).filter(|item| !item.is_empty()) {
        push_unique(&mut items, item.to_string());
    }
    items
}

impl Chooser {
    /// Opens the chooser on a field that holds `values`: the keywords that the field already
    /// holds are ticked, and the values that are in no list go into the `+` field.
    pub fn open(library: &Library, values: &[String], hierarchical: bool, options: Options) -> Chooser {
        let mut chooser = Chooser {
            fingerprint: library.fingerprint.clone(),
            checked: vec![false; library.nodes.len()],
            expanded: vec![false; library.nodes.len()],
            options,
            extra: String::new(),
            hierarchical,
            found: None,
            held: Vec::new(),
            held_extra: Vec::new(),
            opened_extra: String::new(),
        };
        for value in values {
            let nodes = library.nodes_of(value, hierarchical);
            if nodes.is_empty() {
                chooser.extra.push_str(&format!("{value}; "));
                chooser.held_extra.push(value.clone());
                continue;
            }
            for node in &nodes {
                chooser.checked[*node] = true;
                for above in library.chain(*node) {
                    if above != *node {
                        chooser.expanded[above] = true;
                    }
                }
            }
            chooser.held.push((value.clone(), nodes));
        }
        chooser.extra.truncate(chooser.extra.trim_end().len());
        chooser.opened_extra = chooser.extra.clone();
        chooser
    }

    /// Ticks or unticks a keyword. With "Include Parent Keywords", ticking a keyword also ticks
    /// the keywords above it (FPT: "checking 'geyser' automatically checks 'nature'").
    pub fn toggle(&mut self, library: &Library, node: usize) {
        if self.fingerprint != library.fingerprint || !library.can_choose(node) {
            return;
        }
        let ticked = !self.checked[node];
        self.checked[node] = ticked;
        if ticked && self.options.parents {
            for above in library.chain(node) {
                if library.nodes[above].kind == Kind::Keyword {
                    self.checked[above] = true;
                }
            }
        }
    }

    pub fn set_expanded(&mut self, node: usize, expanded: bool) {
        if let Some(state) = self.expanded.get_mut(node) {
            *state = expanded;
        }
    }

    /// The rows to show: every node whose branch is open, in list order.
    pub fn rows(&self, library: &Library) -> Vec<Row> {
        if self.fingerprint != library.fingerprint {
            return Vec::new();
        }
        // Whether something under a node is ticked, from the bottom up.
        let mut below = vec![false; library.nodes.len()];
        for node in library.in_order().into_iter().rev() {
            if let Some(parent) = library.nodes[node].parent
                && (self.checked[node] || below[node])
            {
                below[parent] = true;
            }
        }
        let mut rows = Vec::new();
        let mut stack: Vec<usize> = library.roots.iter().rev().copied().collect();
        while let Some(node) = stack.pop() {
            let entry = &library.nodes[node];
            let label = match entry.kind {
                Kind::Category => format!("[{}]", entry.text),
                _ if entry.synonyms.is_empty() => entry.text.clone(),
                _ => format!("{} {{{}}}", entry.text, entry.synonyms.join("} {")),
            };
            rows.push(Row {
                node,
                depth: entry.depth,
                kind: entry.kind,
                label,
                has_children: !entry.children.is_empty(),
                expanded: self.expanded[node],
                tick: if self.checked[node] {
                    Tick::Checked
                } else if below[node] {
                    Tick::Partial
                } else {
                    Tick::Unchecked
                },
                enabled: library.can_choose(node),
                found: self.found == Some(node),
            });
            if self.expanded[node] {
                stack.extend(entry.children.iter().rev());
            }
        }
        rows
    }

    /// Finds the next category, keyword or synonym that contains `query`, without regard to
    /// case, starting after the last match and wrapping around. The branch of the match is
    /// opened. Returns the node, or `None` when nothing matches.
    pub fn search(&mut self, library: &Library, query: &str) -> Option<usize> {
        let query = query.trim().to_lowercase();
        if query.is_empty() || self.fingerprint != library.fingerprint {
            self.found = None;
            return None;
        }
        let order = library.in_order();
        let start = self
            .found
            .and_then(|found| order.iter().position(|node| *node == found))
            .map_or(0, |position| position + 1);
        let found = (0..order.len())
            .map(|step| order[(start + step) % order.len()])
            .find(|node| library.contains(*node, &query));
        if let Some(node) = found {
            for above in library.chain(node) {
                if above != node {
                    self.expanded[above] = true;
                }
            }
        }
        self.found = found;
        found
    }

    /// What "Change" stages, each value once: the values the field held whose keywords are still
    /// ticked, in their old order; then what the newly ticked keywords write, in list order;
    /// then the keywords of the `+` field (in a flat field, a path that was newly typed there
    /// gives its components, in order).
    ///
    /// A ticked box is exactly one written keyword: the keywords above a new tick are written
    /// because "Include Parent Keywords" ticked them, and unticking one of them takes it out
    /// again. The path of a new tick holds the keywords above it whose boxes are ticked, so a
    /// keyword below unticked ones is written alone, as in FPT. Categories have no box, so their
    /// option applies to every new tick.
    pub fn values(&self, library: &Library) -> Vec<String> {
        if self.fingerprint != library.fingerprint {
            return Vec::new();
        }
        let mut values = Vec::new();
        let mut held_nodes = Vec::new();
        for (value, nodes) in &self.held {
            if nodes.iter().any(|node| self.checked[*node]) {
                push_unique(&mut values, value.clone());
            }
            held_nodes.extend(nodes.iter().copied());
        }
        let new: Vec<usize> = (0..self.checked.len())
            .filter(|node| self.checked[*node] && !held_nodes.contains(node))
            .collect();
        let options = Options {
            parents: false,
            ..self.options
        };
        // A keyword above a new tick is a part of its path while its box is ticked.
        let ticked = |node: usize| self.checked.get(node) == Some(&true);
        let expansion = expand_ticked(library, &new, &ticked, options);
        for value in if self.hierarchical {
            expansion.hierarchical
        } else {
            expansion.flat
        } {
            push_unique(&mut values, value);
        }
        // An untouched field gives back what the file held; an edited one is read as typed.
        let extras = if self.extra == self.opened_extra {
            self.held_extra.clone()
        } else {
            split_list(&self.extra)
        };
        for extra in extras {
            // In the chooser of a flat field, FPT 4.3 turns a path that was typed into its
            // single keywords (seen in the reference build). A value that the field held stays as it was.
            if !self.hierarchical && extra.contains('|') && !self.held_extra.contains(&extra) {
                for part in extra.split('|').map(str::trim).filter(|part| !part.is_empty()) {
                    push_unique(&mut values, part.to_string());
                }
            } else {
                push_unique(&mut values, extra);
            }
        }
        values
    }

    /// What "Change" stages for photos of which all hold the values `common` in the field. Photos
    /// that agree get exactly what the chooser shows. For photos that differ (`mixed`), only the
    /// difference is staged: what was ticked in addition, and what was unticked. The actions go to
    /// [`crate::engine::Engine::stage_actions`], with the chooser's fingerprint. Of another version
    /// of the lists there is nothing to stage.
    pub fn actions(&self, library: &Library, common: &[String], mixed: bool) -> Vec<EditAction> {
        if self.fingerprint != library.fingerprint {
            return Vec::new();
        }
        let values = self.values(library);
        if !mixed {
            return vec![if values.is_empty() {
                EditAction::Clear
            } else {
                EditAction::Set(FieldValue::List(values))
            }];
        }
        let only_in = |these: &[String], those: &[String]| -> Vec<String> {
            these.iter().filter(|value| !those.contains(value)).cloned().collect()
        };
        let added = only_in(&values, common);
        let removed = only_in(common, &values);
        let mut actions = Vec::new();
        if !added.is_empty() {
            actions.push(EditAction::Append(added));
        }
        if !removed.is_empty() {
            actions.push(EditAction::Remove(removed));
        }
        actions
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn library(sources: &[(&str, &str)]) -> Library {
        let files: Vec<KeywordFile> = sources
            .iter()
            .map(|(name, text)| parse(name, text.as_bytes()))
            .collect();
        Library::build(&files)
    }

    fn node(library: &Library, path: &str) -> usize {
        let found = (0..library.nodes.len()).find(|node| {
            let names: Vec<&str> = library
                .chain(*node)
                .iter()
                .map(|part| library.nodes[*part].text.as_str())
                .collect();
            names.join("/") == path
        });
        found.unwrap_or_else(|| unreachable!("no node {path}"))
    }

    const FRUIT: &str =
        "[Stuff To Eat]\n fruit\n  apple\n   {Malus pumila}\n   cortland\n   delicious\n    golden\n    red\n";

    #[test]
    fn the_documented_examples_parse_as_documented() {
        // "Using Hierarchical Keywords": a flat list, one level, several levels.
        let flat = library(&[("flat.txt", "apple\nbanana\ncherry\n")]);
        assert_eq!(flat.roots.len(), 3);
        assert!(flat.nodes.iter().all(|n| n.kind == Kind::Keyword && n.depth == 0));
        assert!(flat.diagnostics.is_empty());

        let deep = library(&[(
            "deep.txt",
            "fruit\n apple\n  cortland\n  delicious\n   golden\n   red\n",
        )]);
        assert_eq!(deep.nodes[node(&deep, "fruit/apple/delicious/red")].depth, 3);
        assert_eq!(deep.roots.len(), 1);
        // A tab works like a space, and a spreadsheet saved with tabs is the same list.
        let tabs = library(&[(
            "deep.csv",
            "fruit\n\tapple\n\t\tcortland\n\t\tdelicious\n\t\t\tgolden\n\t\t\tred\n",
        )]);
        assert_eq!(tabs.nodes, deep.nodes);

        // Synonyms and categories: the brackets and braces are not part of the names.
        let full = library(&[("full.txt", FRUIT)]);
        assert!(full.diagnostics.is_empty(), "{:?}", full.diagnostics);
        let category = &full.nodes[full.roots[0]];
        assert_eq!(
            (category.kind, category.text.as_str()),
            (Kind::Category, "Stuff To Eat")
        );
        let apple = &full.nodes[node(&full, "Stuff To Eat/fruit/apple")];
        assert_eq!(apple.synonyms, ["Malus pumila"]);
        assert_eq!(apple.children.len(), 2, "a synonym is not a child");
    }

    #[test]
    fn all_eight_option_combinations_expand_as_specified() {
        let lib = library(&[("full.txt", FRUIT)]);
        let cortland = node(&lib, "Stuff To Eat/fruit/apple/cortland");
        let expect = |parents, categories, synonyms, hierarchical: &[&str], flat: &[&str]| {
            let options = Options {
                parents,
                categories,
                synonyms,
            };
            let got = expand(&lib, &[cortland], options);
            assert_eq!(got.hierarchical, hierarchical, "hierarchical with {options:?}");
            assert_eq!(got.flat, flat, "flat with {options:?}");
            // The flat field that the paths fill gets the same: what the boxes give.
            assert_eq!(flatten(&got.hierarchical), flat, "flattened with {options:?}");
        };
        // Nothing included: the keyword alone, as FPT writes a keyword below unticked ones.
        expect(false, false, false, &["cortland"], &["cortland"]);
        // Keywords above that are chosen too are parts of the path, with their synonyms: FPT's
        // documented synonym case, the path once more with the synonym in apple's place.
        let ticked = [
            node(&lib, "Stuff To Eat/fruit"),
            node(&lib, "Stuff To Eat/fruit/apple"),
            cortland,
        ];
        let synonyms = Options {
            synonyms: true,
            ..Options::default()
        };
        let parents = Options {
            parents: true,
            ..synonyms
        };
        assert_eq!(expand(&lib, &ticked, synonyms), expand(&lib, &[cortland], parents));
        let only_apple = expand(&lib, &[ticked[1], cortland], synonyms).hierarchical;
        assert_eq!(
            only_apple,
            ["apple", "Malus pumila", "apple|cortland", "Malus pumila|cortland"]
        );
        // FPT's documented case: all partial paths, left to right.
        expect(
            true,
            false,
            false,
            &["fruit", "fruit|apple", "fruit|apple|cortland"],
            &["fruit", "apple", "cortland"],
        );
        // The category is written like a parent and is a part of the paths; the keywords between
        // are not chosen, and are not (FPT).
        expect(
            false,
            true,
            false,
            &["Stuff To Eat", "Stuff To Eat|cortland"],
            &["Stuff To Eat", "cortland"],
        );
        // The synonym of a keyword that is not chosen is not written.
        expect(false, false, true, &["cortland"], &["cortland"]);
        expect(
            true,
            true,
            false,
            &[
                "Stuff To Eat",
                "Stuff To Eat|fruit",
                "Stuff To Eat|fruit|apple",
                "Stuff To Eat|fruit|apple|cortland",
            ],
            &["Stuff To Eat", "fruit", "apple", "cortland"],
        );
        expect(
            true,
            false,
            true,
            &[
                "fruit",
                "fruit|apple",
                "fruit|Malus pumila",
                "fruit|apple|cortland",
                "fruit|Malus pumila|cortland",
            ],
            &["fruit", "apple", "Malus pumila", "cortland"],
        );
        expect(
            false,
            true,
            true,
            &["Stuff To Eat", "Stuff To Eat|cortland"],
            &["Stuff To Eat", "cortland"],
        );
        expect(
            true,
            true,
            true,
            &[
                "Stuff To Eat",
                "Stuff To Eat|fruit",
                "Stuff To Eat|fruit|apple",
                "Stuff To Eat|fruit|Malus pumila",
                "Stuff To Eat|fruit|apple|cortland",
                "Stuff To Eat|fruit|Malus pumila|cortland",
            ],
            &["Stuff To Eat", "fruit", "apple", "Malus pumila", "cortland"],
        );
    }

    #[test]
    fn the_documented_place_example_and_its_flattened_version() {
        let lib = library(&[("places.txt", "USA\n California\n  La Jolla\n")]);
        let options = Options {
            parents: true,
            ..Options::default()
        };
        let got = expand(&lib, &[node(&lib, "USA/California/La Jolla")], options);
        assert_eq!(got.hierarchical, ["USA", "USA|California", "USA|California|La Jolla"]);
        assert_eq!(got.flat, ["USA", "California", "La Jolla"]);
        assert_eq!(flatten(&got.hierarchical), got.flat);
        assert_eq!(flatten(&["Fruit|Orange".to_string()]), ["Fruit", "Orange"]);
    }

    #[test]
    fn a_value_is_found_by_its_full_path_or_as_a_tick_below_unticked_keywords_writes_it() {
        // Plain keywords at the top that only group the list, indented by one space, and a keyword
        // under two of them.
        let text = "PLACE\n Mexico\n Belize\nTHING\n Car\nTOOL\n Car\n[region]\n north\n  Yukon\n";
        let lib = library(&[("groups.txt", text)]);
        let mexico = node(&lib, "PLACE/Mexico");
        let (thing_car, tool_car) = (node(&lib, "THING/Car"), node(&lib, "TOOL/Car"));
        let yukon = node(&lib, "region/north/Yukon");
        let paths = |value: &str| lib.nodes_of(value, true);
        assert_eq!(paths("PLACE|Mexico"), [mexico]);
        assert_eq!(paths("Mexico"), [mexico]);
        assert_eq!(paths("Car"), [thing_car, tool_car]);
        assert_eq!(paths("TOOL|Car"), [tool_car]);
        assert_eq!(paths("north|Yukon"), [yukon]);
        assert_eq!(paths("region|north|Yukon"), [yukon]);
        assert_eq!(
            paths("region|Yukon"),
            [yukon],
            "a category without the keywords between"
        );
        assert!(paths("Mexico|PLACE").is_empty(), "the names above are in their order");
        assert!(paths("PLACE|Belize|Mexico").is_empty());
        assert_eq!(paths("PLACE"), [node(&lib, "PLACE")]);
        assert!(paths("region").is_empty(), "a category is no keyword");
        assert_eq!(lib.nodes_of("Yukon", false), [yukon]);
        assert!(lib.nodes_of("PLACE|Mexico", false).is_empty());
        // A keyword whose full path the value is comes first.
        let top = library(&[("top.txt", "Mexico\nPLACE\n Mexico\n")]);
        assert_eq!(top.nodes_of("Mexico", true), [node(&top, "Mexico")]);
        assert_eq!(top.nodes_of("PLACE|Mexico", true), [node(&top, "PLACE/Mexico")]);

        // What a tick wrote is ticked again when the chooser opens, and stays as it is.
        let none = Options::default();
        let mut chooser = Chooser::open(&lib, &[], true, none);
        chooser.toggle(&lib, mexico);
        chooser.toggle(&lib, tool_car);
        let written = chooser.values(&lib);
        assert_eq!(written, ["Mexico", "Car"]);
        let again = Chooser::open(&lib, &written, true, none);
        assert!(again.checked[mexico] && again.checked[tool_car] && again.checked[thing_car]);
        assert_eq!((again.values(&lib), again.extra.as_str()), (written, ""));
        // A keyword above whose box is ticked is a part of the path: ticked now, or held.
        let mut chooser = Chooser::open(&lib, &[], true, none);
        chooser.toggle(&lib, node(&lib, "PLACE"));
        chooser.toggle(&lib, mexico);
        assert_eq!(chooser.values(&lib), ["PLACE", "PLACE|Mexico"]);
        let mut held = Chooser::open(&lib, &["PLACE".to_string()], true, none);
        held.toggle(&lib, node(&lib, "PLACE/Belize"));
        assert_eq!(held.values(&lib), ["PLACE", "PLACE|Belize"]);
    }

    #[test]
    fn expansion_is_deterministic_and_in_list_order() {
        let lib = library(&[("a.txt", "Color\n Red\n Orange\nFruit\n Apple\n Orange\n")]);
        let (fruit_orange, red) = (node(&lib, "Fruit/Orange"), node(&lib, "Color/Red"));
        let options = Options {
            parents: true,
            ..Options::default()
        };
        // The order of the chosen nodes does not matter; the list's order does.
        let one = expand(&lib, &[fruit_orange, red], options);
        let two = expand(&lib, &[red, fruit_orange, red], options);
        assert_eq!(one, two);
        assert_eq!(one.hierarchical, ["Color", "Color|Red", "Fruit", "Fruit|Orange"]);
        // The same name under two parents is two keywords with two paths and one flat value; each
        // written alone, they are one value.
        let oranges = [fruit_orange, node(&lib, "Color/Orange")];
        let both = expand(&lib, &oranges, options);
        assert_eq!(both.hierarchical, ["Color", "Color|Orange", "Fruit", "Fruit|Orange"]);
        assert_eq!(both.flat, ["Color", "Orange", "Fruit"]);
        let alone = expand(&lib, &oranges, Options::default());
        assert_eq!(
            (alone.hierarchical, alone.flat),
            (vec!["Orange".to_string()], vec!["Orange".to_string()])
        );
        // A second library built from the same bytes is the same library.
        assert_eq!(
            lib,
            library(&[("a.txt", "Color\n Red\n Orange\nFruit\n Apple\n Orange\n")])
        );
    }

    #[test]
    fn white_space_encodings_and_line_ends_are_read_without_changing_names() {
        let texts = |lib: &Library| -> Vec<String> { lib.nodes.iter().map(|n| n.text.clone()).collect() };
        let source = "Blåbær  \r\n\r\n   \r\n inner  space kept\t\r\nÆrlig";
        let utf8 = library(&[("u.txt", source)]);
        assert_eq!(texts(&utf8), ["Blåbær", "inner  space kept", "Ærlig"]);
        // A byte-order mark is not part of the first keyword.
        let mut with_mark = vec![0xef, 0xbb, 0xbf];
        with_mark.extend_from_slice(source.as_bytes());
        assert_eq!(texts(&Library::build(&[parse("u.txt", &with_mark)])), texts(&utf8));
        // Old Mac line ends, and UTF-16 as Windows editors write it.
        let old_mac = source.replace("\r\n", "\r");
        assert_eq!(texts(&library(&[("u.txt", old_mac.as_str())])), texts(&utf8));
        let mut utf16 = vec![0xff, 0xfe];
        utf16.extend(source.encode_utf16().flat_map(u16::to_le_bytes));
        let from_utf16 = Library::build(&[parse("u.txt", &utf16)]);
        assert_eq!(texts(&from_utf16), texts(&utf8));
        assert!(from_utf16.diagnostics.is_empty());
        // Bytes that are not UTF-8 are read as Windows-1252, and that is said.
        let latin = parse("l.txt", b"Bl\xe5b\xe6r\n\x80uro\n");
        assert_eq!(latin.lines[0].text, "Blåbær");
        assert_eq!(latin.lines[1].text, "€uro");
        assert!(latin.diagnostics[0].cause.contains("Windows-1252") && !latin.diagnostics[0].error);
        // Case and composition are kept as written: these are four different keywords.
        let cases = library(&[("c.txt", "apple\nApple\nAPPLE\ne\u{301}\n\u{e9}\n")]);
        assert_eq!(cases.roots.len(), 5);
    }

    #[test]
    fn malformed_lines_are_located_and_cannot_be_chosen() {
        let source = "{orphan}\n\
                      good\n\
                      \x20{syn}\n\
                      \x20\x20under synonym\n\
                      a|b\n\
                      \x20child of bad\n\
                      semi;colon\n\
                      []\n\
                      top\n\
                      \x20\x20\x20too deep\n\
                      [Category]\n\
                      \x20{category synonym}\n";
        let file = parse("bad.txt", source.as_bytes());
        let found: Vec<(usize, &str, bool)> = file
            .diagnostics
            .iter()
            .map(|d| (d.line, d.keyword.as_str(), d.error))
            .collect();
        assert_eq!(
            found,
            [
                (1, "orphan", true),
                (4, "under synonym", true),
                (5, "a|b", true),
                (7, "semi;colon", true),
                (8, "", true),
                (10, "too deep", false),
                (12, "category synonym", true),
            ]
        );
        assert!(file.diagnostics.iter().all(|d| d.file == "bad.txt" && d.column >= 1));
        assert_eq!(file.diagnostics[5].column, 4);

        let lib = Library::build(&[file]);
        let can = |path: &str| lib.can_choose(node(&lib, path));
        assert!(can("good") && can("top") && can("top/too deep"));
        assert!(!can("a|b") && !can("a|b/child of bad") && !can("semi;colon"));
        assert!(
            !can("good/under synonym"),
            "attached to the keyword, but not to be trusted"
        );
        assert!(!can("Category"), "a category is not ticked");
        assert_eq!(lib.nodes[node(&lib, "good")].synonyms, ["syn"]);
        // Nothing that cannot be chosen is ever written.
        let everything: Vec<usize> = (0..lib.nodes.len()).collect();
        let all = Options {
            parents: true,
            categories: true,
            synonyms: true,
        };
        let written = expand(&lib, &everything, all);
        assert_eq!(written.hierarchical, ["good", "syn", "top", "top|too deep"]);
        assert!(
            written
                .flat
                .iter()
                .all(|value| !value.contains('|') && !value.contains(';'))
        );
    }

    #[test]
    fn several_files_are_merged_in_order_and_duplicates_are_one_entry() {
        let lib = library(&[
            ("one.txt", "animal\n dog\n  {Canis}\n cat\nplant\n"),
            ("two.txt", "plant\n tree\nanimal\n dog\n  {hound}\n bird\n"),
        ]);
        let names: Vec<&str> = lib.roots.iter().map(|n| lib.nodes[*n].text.as_str()).collect();
        assert_eq!(names, ["animal", "plant"], "the first definition gives the place");
        let animal = &lib.nodes[node(&lib, "animal")];
        let under: Vec<&str> = animal.children.iter().map(|n| lib.nodes[*n].text.as_str()).collect();
        assert_eq!(under, ["dog", "cat", "bird"]);
        assert_eq!(lib.nodes[node(&lib, "animal/dog")].synonyms, ["Canis", "hound"]);
        assert_eq!(animal.sources, [(0, 1), (1, 3)]);
        let notes: Vec<(&str, usize)> = lib.diagnostics.iter().map(|d| (d.file.as_str(), d.line)).collect();
        assert_eq!(notes, [("two.txt", 1), ("two.txt", 3), ("two.txt", 4)]);
        assert!(lib.diagnostics.iter().all(|d| !d.error && d.cause.contains("one.txt")));
        // The order of the files is part of the version of the library; so is their content.
        let swapped = library(&[
            ("two.txt", "plant\n tree\nanimal\n dog\n  {hound}\n bird\n"),
            ("one.txt", "animal\n dog\n  {Canis}\n cat\nplant\n"),
        ]);
        assert_ne!(lib.fingerprint, swapped.fingerprint);
        assert_eq!(lib.fingerprint, lib.clone().fingerprint);
    }

    #[test]
    fn definitions_that_disagree_stay_apart_and_are_noted() {
        // One file has "Europe" as a keyword, the other as a category; and the same keyword
        // stands under two different parents.
        let lib = library(&[
            ("one.txt", "Europe\n Norway\npets\n dog\n"),
            ("two.txt", "[Europe]\n Sweden\nanimal\n dog\n"),
        ]);
        let tops: Vec<(Kind, &str)> = lib
            .roots
            .iter()
            .map(|n| (lib.nodes[*n].kind, lib.nodes[*n].text.as_str()))
            .collect();
        assert_eq!(
            tops,
            [
                (Kind::Keyword, "Europe"),
                (Kind::Keyword, "pets"),
                (Kind::Category, "Europe"),
                (Kind::Keyword, "animal")
            ]
        );
        // Nothing is merged across the two kinds: each keeps its own entries below it.
        let keyword = lib.roots[0];
        let category = lib.roots[2];
        let below = |node: usize| -> Vec<&str> {
            lib.nodes[node]
                .children
                .iter()
                .map(|n| lib.nodes[*n].text.as_str())
                .collect()
        };
        assert_eq!((below(keyword), below(category)), (vec!["Norway"], vec!["Sweden"]));
        assert_eq!(lib.diagnostics.len(), 1, "{:?}", lib.diagnostics);
        let note = &lib.diagnostics[0];
        assert_eq!((note.file.as_str(), note.line, note.error), ("two.txt", 1, false));
        assert_eq!(
            note.cause,
            "this name is a category here and a keyword in one.txt at line 1; they are two entries"
        );
        // Both can be used, and each writes its own paths.
        let all = Options {
            parents: true,
            categories: true,
            synonyms: false,
        };
        let sweden = lib.nodes[category].children[0];
        let norway = lib.nodes[keyword].children[0];
        assert_eq!(expand(&lib, &[norway], all).hierarchical, ["Europe", "Europe|Norway"]);
        assert_eq!(expand(&lib, &[sweden], all).hierarchical, ["Europe", "Europe|Sweden"]);
        assert_eq!(expand(&lib, &[sweden], Options::default()).hierarchical, ["Sweden"]);
        // "dog" under "pets" and "dog" under "animal" are two keywords with two paths.
        let dogs: Vec<String> = lib
            .in_order()
            .into_iter()
            .filter(|n| lib.nodes[*n].text == "dog")
            .map(|n| expand(&lib, &[n], all).hierarchical.last().cloned().unwrap())
            .collect();
        assert_eq!(dogs, ["pets|dog", "animal|dog"]);
    }

    #[test]
    fn the_chooser_changes_only_what_the_user_touches() {
        let lib = library(&[("n.txt", "nature\n geyser\n lake\ncity\n")]);
        let parents = Options {
            parents: true,
            ..Options::default()
        };
        // A flat field that holds a listed keyword and one that is in no list.
        let values = ["my own".to_string(), "lake".to_string()];
        let mut chooser = Chooser::open(&lib, &values, false, parents);
        assert_eq!(chooser.extra, "my own;");
        let rows = chooser.rows(&lib);
        let shown: Vec<(&str, Tick, bool)> = rows.iter().map(|r| (r.label.as_str(), r.tick, r.expanded)).collect();
        assert_eq!(
            shown,
            [
                ("nature", Tick::Partial, true),
                ("geyser", Tick::Unchecked, false),
                ("lake", Tick::Checked, false),
                ("city", Tick::Unchecked, false),
            ]
        );
        // Opening the chooser and pressing Change changes nothing but the order of the unlisted
        // value: "nature" is not written just because the option is on.
        assert_eq!(chooser.values(&lib), ["lake", "my own"]);

        // FPT's example: checking "geyser" automatically checks "nature".
        let geyser = node(&lib, "nature/geyser");
        chooser.toggle(&lib, geyser);
        assert_eq!(chooser.rows(&lib)[0].tick, Tick::Checked);
        chooser.extra = "active; my own;".to_string();
        assert_eq!(chooser.values(&lib), ["lake", "nature", "geyser", "active", "my own"]);
        // That is what choosing "geyser" with its parents writes.
        assert_eq!(expand(&lib, &[geyser], parents).flat, ["nature", "geyser"]);
        // A ticked box is one written keyword: unticking "nature" takes it out, "geyser" stays.
        chooser.toggle(&lib, node(&lib, "nature"));
        assert_eq!(chooser.values(&lib), ["lake", "geyser", "active", "my own"]);
        // Unticking a keyword that the field held removes its value.
        chooser.toggle(&lib, node(&lib, "nature/lake"));
        assert_eq!(chooser.values(&lib), ["geyser", "active", "my own"]);

        // A hierarchical field: paths are ticked, with or without category names, and a value
        // that was written in another form stays in that form.
        let places = library(&[("p.txt", "[Country]\n USA\n  California\n   {CA}\n  Texas\n")]);
        let held = [
            "Country|USA".to_string(),
            "USA|California".to_string(),
            "Mars|Olympus".to_string(),
        ];
        let all = Options {
            parents: true,
            categories: true,
            synonyms: true,
        };
        let mut chooser = Chooser::open(&places, &held, true, all);
        assert!(chooser.checked[node(&places, "Country/USA")]);
        assert!(chooser.checked[node(&places, "Country/USA/California")]);
        assert_eq!(chooser.extra, "Mars|Olympus;");
        assert_eq!(
            chooser.values(&places),
            ["Country|USA", "USA|California", "Mars|Olympus"]
        );
        // A new tick is written as the options say now.
        chooser.toggle(&places, node(&places, "Country/USA/Texas"));
        assert_eq!(
            chooser.values(&places),
            [
                "Country|USA",
                "USA|California",
                "Country",
                "Country|USA|Texas",
                "Mars|Olympus"
            ]
        );
    }

    #[test]
    fn a_path_typed_in_the_plus_field_of_a_flat_chooser_becomes_its_single_keywords() {
        let lib = library(&[("n.txt", "nature\n lake\n")]);
        // The flat field held a value with a `|` that is in no list: it is in the + field.
        let held = ["a|b".to_string(), "lake".to_string()];
        let mut chooser = Chooser::open(&lib, &held, false, Options::default());
        assert_eq!(chooser.extra, "a|b;");
        // Untouched, the held value stays as it is.
        assert_eq!(chooser.values(&lib), ["lake", "a|b"]);
        // A path typed newly gives its components in order, each once; the held one stays.
        chooser.extra = "a|b; Mars|Olympus|Mars; lake|b;".to_string();
        assert_eq!(chooser.values(&lib), ["lake", "a|b", "Mars", "Olympus", "b"]);

        // A hierarchical field keeps a typed path as it was typed.
        let mut chooser = Chooser::open(&lib, &[], true, Options::default());
        chooser.extra = "Mars|Olympus;".to_string();
        assert_eq!(chooser.values(&lib), ["Mars|Olympus"]);
    }

    #[test]
    fn an_untouched_plus_field_gives_back_held_values_byte_for_byte() {
        let lib = library(&[("n.txt", "nature\n lake\n")]);
        let extras = ["  padded value\t", "one;two", " a|b "];
        for hierarchical in [true, false] {
            // A value of the list, and values that are in no list.
            let keyword = if hierarchical { "nature|lake" } else { "lake" };
            let mut held = vec![extras[0].to_string(), keyword.to_string()];
            held.extend(extras[1..].iter().map(|value| value.to_string()));
            let mut chooser = Chooser::open(&lib, &held, hierarchical, Options::default());
            // The keyword of the list comes first, then the `+` field, as it was held.
            let untouched: Vec<&str> = std::iter::once(keyword).chain(extras).collect();
            assert_eq!(
                chooser.values(&lib),
                untouched,
                "untouched, hierarchical={hierarchical}"
            );
            // Ticking a keyword changes only what was ticked; the held values stay as they are.
            let tick = node(&lib, "nature");
            chooser.toggle(&lib, tick);
            let values = chooser.values(&lib);
            assert!(values.len() > untouched.len(), "hierarchical={hierarchical}");
            assert_eq!(values[0], keyword);
            assert_eq!(
                values[values.len() - 3..],
                extras,
                "a keyword ticked, hierarchical={hierarchical}"
            );
            // Unticking it again leaves the field as it was.
            chooser.toggle(&lib, tick);
            assert_eq!(chooser.values(&lib), untouched);
        }
    }

    #[test]
    fn an_edited_plus_field_is_read_as_typed() {
        let lib = library(&[("n.txt", "nature\n lake\n")]);
        let held = ["  padded value\t".to_string()];
        let mut chooser = Chooser::open(&lib, &held, true, Options::default());
        chooser.extra.push_str("; new one ; a;b");
        assert_eq!(chooser.values(&lib), ["padded value", "new one", "a", "b"]);
    }

    #[test]
    fn folding_search_and_a_changed_library() {
        let lib = library(&[(
            "s.txt",
            "[Places]\n Europe\n  Norway\n   {Norge}\n  Sweden\nAnimals\n Reindeer\n",
        )]);
        let mut chooser = Chooser::open(&lib, &[], false, Options::default());
        assert_eq!(chooser.rows(&lib).len(), 2, "only the top level is open at first");
        chooser.set_expanded(lib.roots[0], true);
        assert_eq!(chooser.rows(&lib).len(), 3);
        // The search ignores case, finds synonyms and categories, opens the branch and wraps.
        let norway = node(&lib, "Places/Europe/Norway");
        assert_eq!(chooser.search(&lib, "NORGE"), Some(norway));
        let rows = chooser.rows(&lib);
        assert!(
            rows.iter()
                .any(|r| r.node == norway && r.found && r.label == "Norway {Norge}")
        );
        assert_eq!(chooser.search(&lib, "e"), Some(node(&lib, "Places/Europe/Sweden")));
        assert_eq!(chooser.search(&lib, "places"), Some(lib.roots[0]));
        assert_eq!(chooser.search(&lib, "rein"), Some(node(&lib, "Animals/Reindeer")));
        assert_eq!(
            chooser.search(&lib, "rein"),
            Some(node(&lib, "Animals/Reindeer")),
            "it wraps around"
        );
        assert_eq!(chooser.search(&lib, "nothing like this"), None);
        // A category row has no box to tick.
        assert!(!chooser.rows(&lib)[0].enabled);
        chooser.toggle(&lib, lib.roots[0]);
        assert!(chooser.values(&lib).is_empty());
        // When the file changes, the old ticks belong to nothing: no rows, no ticking.
        let changed = library(&[("s.txt", "Animals\n Reindeer\n")]);
        assert!(chooser.rows(&changed).is_empty());
        chooser.toggle(&changed, 0);
        assert!(chooser.values(&lib).is_empty());
    }
}
