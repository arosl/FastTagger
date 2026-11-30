//! The length of the sentences that a user reads (SPEC.md §15, ASD-STE100): an instruction has at
//! most 20 words, a description at most 25. The texts are string literals at the place of their use in
//! both crates, so this test reads the sources: every string literal outside test code is cut into
//! sentences, and none may have more than 25 words. The lines of the list of keys (F1) are held to 20.
//!
//! A sentence ends at `.`, `!` or `?` before a space, at a line break, and at ` · `. A placeholder
//! (`{}`, `{name}`) counts as one word. A word is a run without spaces that holds a letter, a digit or
//! a placeholder; punctuation alone is no word.

use fasttagger::keys::{LIST, Shown};
use std::path::{Path, PathBuf};

const DESCRIPTION: usize = 25;
const INSTRUCTION: usize = 20;

/// A string literal of the code: its first line and its text, escapes resolved.
struct Literal {
    line: usize,
    text: String,
}

fn words(sentence: &str) -> usize {
    sentence
        .split_whitespace()
        .filter(|word| word.chars().any(|c| c.is_alphanumeric() || c == '{'))
        .count()
}

fn sentences(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.split('\n') {
        for part in line.split(" · ") {
            let mut sentence = String::new();
            let mut chars = part.chars().peekable();
            while let Some(c) = chars.next() {
                sentence.push(c);
                if matches!(c, '.' | '!' | '?') && chars.peek().is_some_and(|next| next.is_whitespace()) {
                    out.push(std::mem::take(&mut sentence));
                }
            }
            out.push(sentence);
        }
    }
    out.retain(|sentence| words(sentence) > 0);
    out
}

/// The string literals of a Rust source, without comments and without the items under `#[cfg(test)]`.
fn literals(source: &str) -> Vec<Literal> {
    let mut lexer = Lexer {
        chars: source.chars().collect(),
        at: 0,
        line: 1,
    };
    let mut out = Vec::new();
    lexer.items(&mut out, false);
    out
}

struct Lexer {
    chars: Vec<char>,
    at: usize,
    line: usize,
}

impl Lexer {
    fn peek(&self, ahead: usize) -> Option<char> {
        self.chars.get(self.at + ahead).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek(0)?;
        self.at += 1;
        if c == '\n' {
            self.line += 1;
        }
        Some(c)
    }

    fn starts_with(&self, text: &str) -> bool {
        text.chars().enumerate().all(|(i, c)| self.peek(i) == Some(c))
    }

    /// Reads to the end of the input, or to the `}` that closes the block it is in (`in_block`). The
    /// literals go to `out`, except in an item under `#[cfg(test)]`.
    fn items(&mut self, out: &mut Vec<Literal>, in_block: bool) {
        while let Some(c) = self.peek(0) {
            if self.starts_with("#[cfg(test)]") {
                self.at += "#[cfg(test)]".len();
                self.skip_item();
            } else if c == '{' {
                self.bump();
                self.items(out, true);
            } else if c == '}' {
                self.bump();
                if in_block {
                    return;
                }
            } else if let Some(literal) = self.token() {
                out.extend(literal);
            } else {
                self.bump();
            }
        }
    }

    /// Skips the item after an attribute: to its `;`, or to the end of its first block.
    fn skip_item(&mut self) {
        let mut ignored = Vec::new();
        while let Some(c) = self.peek(0) {
            if c == ';' {
                self.bump();
                return;
            }
            if c == '{' {
                self.bump();
                self.items(&mut ignored, true);
                return;
            }
            if self.token().is_none() {
                self.bump();
            }
        }
    }

    /// A comment, a character, a lifetime or a string at the position: skipped, and a string returned.
    /// `None` when none is there, and nothing was read.
    fn token(&mut self) -> Option<Option<Literal>> {
        if self.starts_with("//") {
            while self.peek(0).is_some_and(|c| c != '\n') {
                self.bump();
            }
            return Some(None);
        }
        if self.starts_with("/*") {
            let mut depth = 0;
            while self.peek(0).is_some() {
                if self.starts_with("/*") {
                    depth += 1;
                    self.at += 2;
                } else if self.starts_with("*/") {
                    depth -= 1;
                    self.at += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    self.bump();
                }
            }
            return Some(None);
        }
        let before = self.at.checked_sub(1).and_then(|i| self.chars.get(i).copied());
        let in_word = before.is_some_and(|c| c.is_alphanumeric() || c == '_');
        if self.peek(0) == Some('\'') {
            self.bump();
            if self.peek(0) == Some('\\') {
                while self.peek(0).is_some_and(|c| c != '\'') {
                    if self.bump() == Some('\\') {
                        self.bump();
                    }
                }
                self.bump();
            } else if self.peek(1) == Some('\'') {
                self.bump();
                self.bump();
            }
            return Some(None);
        }
        if !in_word {
            let prefix = usize::from(self.peek(0) == Some('b'));
            if self.peek(prefix) == Some('r') {
                let mut hashes = 0;
                while self.peek(prefix + 1 + hashes) == Some('#') {
                    hashes += 1;
                }
                if self.peek(prefix + 1 + hashes) == Some('"') {
                    let line = self.line;
                    self.at += prefix + 2 + hashes;
                    let end: String = std::iter::once('"').chain(std::iter::repeat_n('#', hashes)).collect();
                    let mut text = String::new();
                    while self.peek(0).is_some() && !self.starts_with(&end) {
                        text.extend(self.bump());
                    }
                    self.at += end.chars().count();
                    return Some(Some(Literal { line, text }));
                }
            }
            if self.peek(prefix) == Some('"') {
                let line = self.line;
                self.at += prefix + 1;
                return Some(Some(Literal {
                    line,
                    text: self.string(),
                }));
            }
        }
        None
    }

    /// The rest of a string after its opening quote, with its escapes resolved.
    fn string(&mut self) -> String {
        let mut text = String::new();
        while let Some(c) = self.bump() {
            match c {
                '"' => break,
                '\\' => match self.bump() {
                    Some('n') => text.push('\n'),
                    Some('t') => text.push('\t'),
                    Some('\n') => {
                        while self.peek(0).is_some_and(char::is_whitespace) {
                            self.bump();
                        }
                    }
                    Some('u') => {
                        while self.peek(0).is_some_and(|c| c != '}') {
                            self.bump();
                        }
                        self.bump();
                        text.push('?');
                    }
                    Some(other) => text.push(other),
                    None => break,
                },
                other => text.push(other),
            }
        }
        text
    }
}

fn sources(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "rs"))
        .collect();
    files.sort();
    files
}

/// Every source file of the two crates' libraries and the binary. Cargo tells a test where its package is
/// when it runs it, and so does `tools/wintest.sh` for a program that was built on another machine.
fn all_sources() -> Vec<PathBuf> {
    let app = std::env::var_os("CARGO_MANIFEST_DIR")
        .filter(|dir| !dir.is_empty())
        .map_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")), PathBuf::from);
    let mut files = sources(&app.join("src"));
    files.extend(sources(&app.join("../fasttagger-core/src")));
    assert!(files.len() > 40, "the sources were not found: {files:?}");
    files
}

#[test]
fn no_sentence_of_a_text_is_longer_than_a_description() {
    let mut long = Vec::new();
    let mut count = 0;
    for file in all_sources() {
        let source = std::fs::read_to_string(&file).unwrap();
        for literal in literals(&source) {
            count += 1;
            for sentence in sentences(&literal.text) {
                let n = words(&sentence);
                if n > DESCRIPTION {
                    long.push(format!(
                        "{}:{}: {n} words: {}",
                        file.display(),
                        literal.line,
                        sentence.trim()
                    ));
                }
            }
        }
    }
    assert!(count > 2000, "only {count} string literals were found");
    assert!(
        long.is_empty(),
        "sentences over {DESCRIPTION} words (SPEC.md §15; split them):\n{}",
        long.join("\n")
    );
}

#[test]
fn a_line_of_the_list_of_keys_is_an_instruction_in_length() {
    for (group, lines) in LIST {
        assert!(words(group) <= INSTRUCTION, "{group}");
        for (shown, what) in *lines {
            let keys = match shown {
                Shown::Words(words) => words.to_string(),
                Shown::Keys(_) => String::new(),
            };
            for sentence in sentences(what).iter().chain(sentences(&keys).iter()) {
                assert!(words(sentence) <= INSTRUCTION, "{group}: {sentence}");
            }
        }
    }
}

/// The parts of the check itself: a sentence over the limit is found, in all the forms of a literal, and
/// test code and comments are left out.
#[test]
fn the_check_finds_a_long_sentence_and_only_outside_tests() {
    let long = "one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen \
                sixteen seventeen eighteen nineteen twenty {} twenty-two 23 twenty-four twenty-five 26.";
    assert_eq!(words(long), 26);
    assert_eq!(sentences(long).len(), 1);
    assert_eq!(sentences("Short. Also short! And this? Yes · no\nmore").len(), 6);
    assert_eq!(words("a — b: {name} 3 · ."), 4);
    let source = format!(
        "// \"{long}\"\n/* \"{long}\" */\nfn a() {{ let c = '\"'; let s = \"one\"; let r = r#\"two \"x\"\"#; }}\n\
         #[cfg(test)]\nmod tests {{ fn b() {{ let t = \"{long}\"; }} }}\nfn c<'a>(x: &'a str) {{ let u = \"\\\n    three\"; }}\n"
    );
    let found: Vec<String> = literals(&source).into_iter().map(|l| l.text).collect();
    assert_eq!(found, ["one", "two \"x\"", "three"]);
    assert_eq!(literals(&format!("fn a() {{ f(\"{long}\") }}"))[0].line, 1);
}
