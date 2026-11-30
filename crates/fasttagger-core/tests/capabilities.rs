//! `docs/CAPABILITIES.md`, the capability matrix of the native backend (SPEC.md §10.10),
//! against the code: every writable tag, every refusal and error class, and every reason
//! of the JpegInspector has its row; what the rows cite exists.

mod common;

use common::heic::HEIC_RULES;
use common::png::PNG_RULES;
use common::shadow::RULES;
use fasttagger_core::plan::PHYSICAL_TAGS;
use std::collections::BTreeSet;
use std::path::PathBuf;

const COLUMNS: [&str; 6] = [
    "Operation",
    "File profile",
    "Native",
    "Evidence",
    "Comparison",
    "First release",
];

fn source(path: &str) -> String {
    let path: PathBuf = common::repository_root().join(path);
    std::fs::read_to_string(&path).unwrap_or_else(|e| unreachable!("{}: {e}", path.display()))
}

/// The rows of every table of the matrix that has the matrix's columns.
fn rows() -> Vec<Vec<String>> {
    let text = source("docs/CAPABILITIES.md");
    let mut rows = Vec::new();
    let mut inside = false;
    for line in text.lines() {
        if !line.starts_with('|') {
            inside = false;
            continue;
        }
        let cells: Vec<String> = line
            .trim_matches('|')
            .split('|')
            .map(|cell| cell.trim().to_string())
            .collect();
        if cells == COLUMNS {
            inside = true;
        } else if inside && !cells.iter().all(|cell| cell.bytes().all(|b| b == b'-')) {
            rows.push(cells);
        }
    }
    rows
}

/// The texts between backticks.
fn quoted(text: &str) -> BTreeSet<String> {
    text.split('`').skip(1).step_by(2).map(str::to_string).collect()
}

#[test]
fn every_row_of_the_matrix_is_complete_and_what_it_cites_exists() {
    let rows = rows();
    assert!(rows.len() > 80, "only {} rows were found", rows.len());
    let mut cited_rules = BTreeSet::new();
    for row in &rows {
        let [operation, profile, native, evidence, comparison, release] = row.as_slice() else {
            unreachable!("not six columns: {row:?}");
        };
        assert!(
            [operation, profile, native, evidence, comparison, release]
                .iter()
                .all(|cell| !cell.is_empty()),
            "an empty cell: {row:?}"
        );
        let starts = |cell: &str, words: &[&str]| words.iter().any(|word| cell.starts_with(word));
        assert!(starts(native, &["none", "partial", "full"]), "{operation}: {native}");
        assert!(starts(release, &["yes", "no", "later"]), "{operation}: {release}");
        // The evidence names tests (`file.rs::test`), or says that there is none.
        let tests: Vec<String> = quoted(evidence).into_iter().filter(|q| q.contains("::")).collect();
        assert!(
            !tests.is_empty() || evidence.starts_with("none"),
            "{operation}: no evidence and not said so"
        );
        for test in tests {
            let (file, name) = test.split_once("::").expect("a file and a test");
            let found = [
                "crates/fasttagger-core/tests",
                "crates/fasttagger-core/src",
                "crates/fasttagger/tests",
                "crates/fasttagger/src",
            ]
            .iter()
            .map(|folder| common::repository_root().join(folder).join(file))
            .any(|path| std::fs::read_to_string(path).is_ok_and(|text| text.contains(&format!("fn {name}("))));
            assert!(found, "{operation}: the test {test} does not exist");
        }
        cited_rules.extend(
            quoted(comparison)
                .into_iter()
                .filter_map(|q| q.strip_prefix("rule:").map(str::to_string)),
        );
    }
    // The list of allowed differences and the matrix name the same rules (SPEC.md §17.2).
    let rules = RULES.iter().chain(PNG_RULES).chain(HEIC_RULES);
    let rules: BTreeSet<String> = rules.map(|rule| rule.name.to_string()).collect();
    assert_eq!(
        cited_rules, rules,
        "the rules that the matrix cites, and those there are"
    );
}

/// SPEC.md §10.1, §10.10: every row of the matrix that the first release requires is native. The
/// product has no other backend, and no row has an approved scope reduction.
#[test]
fn every_row_that_the_first_release_needs_is_native() {
    let rows = rows();
    let needed: Vec<&Vec<String>> = rows.iter().filter(|row| row[5].starts_with("yes")).collect();
    assert!(needed.len() > 150, "{} rows", needed.len());
    for row in &needed {
        assert!(row[2].starts_with("full"), "{}: {}", row[0], row[2]);
    }
    // What is not needed and what comes later says why, or names what decides it.
    let later = rows.iter().filter(|row| row[5].starts_with("later"));
    assert!(later.clone().count() >= 3);
    for row in later {
        assert!(row[5].len() > "later".len(), "{}: {}", row[0], row[5]);
    }
    common::report(&format!(
        "CAPABILITY MATRIX: {} rows, {} that the first release needs, all native",
        rows.len(),
        needed.len()
    ));
}

#[test]
fn every_writable_tag_has_its_row() {
    let rows = rows();
    for tag in PHYSICAL_TAGS {
        let wanted = format!("Edit `{}`", tag.id());
        let found: Vec<&Vec<String>> = rows.iter().filter(|row| row[0].starts_with(&wanted)).collect();
        assert_eq!(found.len(), 1, "{wanted}: one row");
        // No tag that the prototype wrote becomes read-only (SPEC.md §10.10).
        assert!(found[0][5].starts_with("yes"), "{wanted}");
    }
    let composite = rows.iter().filter(|row| row[0].starts_with("Edit `MWG:Keywords`"));
    assert_eq!(composite.count(), 1);
}

/// The variants of an enum of `model.rs`.
fn variants(of: &str) -> Vec<String> {
    let text = source("crates/fasttagger-core/src/model.rs");
    let (_, body) = text.split_once(&format!("pub enum {of} {{")).expect("the enum");
    let (body, _) = body.split_once("\n}").expect("the end of the enum");
    let names = body.lines().map(str::trim).filter(|line| !line.starts_with("//"));
    names
        .filter_map(|line| line.strip_suffix(','))
        .map(str::to_string)
        .collect()
}

#[test]
fn every_class_of_refusal_conflict_and_error_has_its_row() {
    let rows = rows();
    let mut missing = Vec::new();
    for of in ["RefusalCode", "ConflictCode", "ErrorKind"] {
        let variants = variants(of);
        assert!(variants.len() >= 5, "{of}: {variants:?}");
        for variant in variants {
            let wanted = format!("{of}::{variant}");
            if !rows.iter().any(|row| quoted(&row[0]).contains(&wanted)) {
                missing.push(wanted);
            }
        }
    }
    assert_eq!(missing, Vec::<String>::new(), "no row in docs/CAPABILITIES.md");
}

// ---------------------------------------------------------------------------------------------
// The reasons of the JpegInspector

/// The string literals of a Rust source, without comments and byte strings. Enough Rust for
/// `jpeg.rs`: no raw strings (the caller checks that).
fn literals(source: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut chars = source.chars().peekable();
    let mut before = ' ';
    while let Some(c) = chars.next() {
        match c {
            '/' if chars.peek() == Some(&'/') => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        break;
                    }
                }
            }
            // A character, or a lifetime: a character has its closing mark after one character
            // or after an escape.
            '\'' => {
                let mut ahead = chars.clone();
                match ahead.next() {
                    Some('\\') => {
                        chars.next();
                        chars.next();
                        while chars.next().is_some_and(|c| c != '\'') {}
                    }
                    Some(_) if ahead.next() == Some('\'') => {
                        chars.next();
                        chars.next();
                    }
                    _ => {}
                }
            }
            '"' => {
                let mut text = String::new();
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => match chars.next() {
                            // A line that is continued.
                            Some('\n') => while chars.next_if(|c| c.is_whitespace()).is_some() {},
                            Some(escaped @ ('"' | '\\')) => text.push(escaped),
                            Some(other) => text.extend(['\\', other]),
                            None => break,
                        },
                        c => text.push(c),
                    }
                }
                if before != 'b' {
                    found.push(text);
                }
            }
            _ => {}
        }
        before = c;
    }
    found
}

/// The sentences in `jpeg.rs` that are not a reason by themselves: the words around a reason.
const NOT_A_REASON: [&str; 2] = [
    "This photo is read-only: {reason}.",
    "This photo is read-only for this edit: {reason}.",
];

/// Whatever the inspector says is a reason that needs its row: the refusals, the problems behind
/// them, and the violations that its comparison finds. So every text of several words in the
/// file's code counts, and a new one fails here until the matrix has it.
#[test]
fn every_reason_of_the_inspectors_has_its_row() {
    // The tests of `jpeg.rs` are at the end of the file; `png.rs` and `heic.rs` have none of their own.
    let jpeg = source("crates/fasttagger-core/src/jpeg.rs");
    let (jpeg, _) = jpeg
        .split_once("#[cfg(test)]\nmod tests {")
        .expect("the tests are at the end of the file");
    let png = source("crates/fasttagger-core/src/png.rs");
    let heic = source("crates/fasttagger-core/src/heic.rs");
    let raw = ["r#\"", " r\"", "(r\""];
    let mut sentences: BTreeSet<String> = BTreeSet::new();
    for code in [jpeg, &png, &heic] {
        assert!(raw.iter().all(|start| !code.contains(start)), "a raw string");
        let several = |literal: &String| literal.split_whitespace().count() >= 3;
        sentences.extend(literals(code).into_iter().filter(several));
    }
    // The lexer sees what a reader of the file sees.
    assert!(sentences.contains("the file has more than one XMP segment"));
    assert!(sentences.contains("the picture data or a decoding table changed"));
    assert!(sentences.contains("the file has more than one XMP packet"));
    let quoted: BTreeSet<String> = rows().iter().flat_map(|row| quoted(&row[0])).collect();
    let missing: Vec<&String> = sentences
        .iter()
        .filter(|sentence| !quoted.contains(*sentence) && !NOT_A_REASON.contains(&sentence.as_str()))
        .collect();
    assert!(
        missing.is_empty(),
        "no row in docs/CAPABILITIES.md quotes these texts of jpeg.rs, png.rs or heic.rs: {missing:#?}"
    );
    for text in NOT_A_REASON {
        assert!(sentences.contains(text), "{text:?} is not in jpeg.rs any more");
    }
    // The other direction: a row does not go on quoting a reason that is gone. Rows that quote
    // the inspector say so in their first words.
    let gone: Vec<String> = rows()
        .iter()
        .filter(|row| row[0].starts_with("Inspector"))
        .flat_map(|row| quoted_sentences(&row[0]))
        .filter(|text| !sentences.contains(text))
        .collect();
    assert!(gone.is_empty(), "not in jpeg.rs any more: {gone:#?}");
}

fn quoted_sentences(cell: &str) -> Vec<String> {
    let quoted = quoted(cell).into_iter();
    quoted.filter(|text| text.split_whitespace().count() >= 3).collect()
}

#[test]
fn the_lexer_finds_the_texts_of_the_code_and_only_those() {
    let code = "// \"a comment here\"\nlet a: &'static str = \"one two three\"; let q = '\"'; let e = '\\'';\n\
                let b = b\"not this one\"; let c = \"with \\\"marks\\\" inside\"; let n = '\\n';\n\
                let d = \"continued \\\n        on two lines\"; fn f<'a>(x: &'a str) {}";
    assert_eq!(
        literals(code),
        ["one two three", "with \"marks\" inside", "continued on two lines"]
    );
}
