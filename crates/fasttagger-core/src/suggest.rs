//! Suggestions while a keyword is typed (FPT's suggestions from used keywords, SPEC.md §3.2): the keywords
//! that were used before, in a text file that the user may edit, and which of them fit what is
//! being typed. Nothing here changes a photo or an edit: a suggestion that is taken only changes
//! the text in an entry box.

use crate::keywords;
use crate::model::{Error, Result};
use crate::sort;
use serde::Serialize;
use std::collections::HashSet;
use std::io::Write;
use std::path::Path;

/// The name of the file, in the folder of FastTagger's data: one keyword per line.
pub const FILE: &str = "suggestions.txt";

/// The largest file that is read, and the most and the longest keywords that are suggested.
const LARGEST: u64 = 16 * 1024 * 1024;
const MOST: usize = 100_000;
const LONGEST: usize = 500;

/// One keyword that is suggested, and its words as they are compared.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Known {
    keyword: String,
    words: Vec<String>,
}

/// The keywords that are suggested, in order and each once.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Suggestions {
    known: Vec<Known>,
}

/// An entry in which a suggestion was taken: its text, and where the typing goes on (in bytes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Completed {
    pub text: String,
    pub cursor: usize,
}

/// A text as it is compared: without regard to case and accents, as FPT does (`arg` finds `ärger`),
/// with the letters that the order of the grid knows without their accents.
fn folded(text: &str) -> String {
    let lower = text.to_lowercase();
    let mut folded = String::with_capacity(lower.len());
    for letter in lower.chars() {
        match sort::plain(letter) {
            Some(plain) => folded.push_str(plain),
            None => folded.push(letter),
        }
    }
    folded
}

/// Whether a keyword can be suggested: it can be a line, and typed into an entry it is the keyword
/// and nothing else (a semicolon ends a keyword there, and three signs at the start are a prefix).
fn usable(keyword: &str) -> bool {
    !keyword.is_empty()
        && keyword.len() <= LONGEST
        && !keyword.contains(';')
        && !keyword.contains(char::is_control)
        && !keyword.starts_with("+++")
        && !keyword.starts_with("---")
}

impl Suggestions {
    /// What can be suggested of these keywords.
    pub fn new<'a>(keywords: impl IntoIterator<Item = &'a str>) -> Suggestions {
        let mut seen = HashSet::new();
        let mut known: Vec<(String, Known)> = Vec::new();
        for keyword in keywords {
            let keyword = keyword.trim();
            if known.len() < MOST && usable(keyword) && seen.insert(keyword) {
                let words: Vec<String> = keyword.split_whitespace().map(folded).collect();
                // FPT's order does not count the blanks between words either.
                let key = words.concat();
                let keyword = keyword.to_string();
                known.push((key, Known { keyword, words }));
            }
        }
        known.sort_by(|(a, x), (b, y)| a.cmp(b).then_with(|| x.keyword.cmp(&y.keyword)));
        Suggestions {
            known: known.into_iter().map(|(_, known)| known).collect(),
        }
    }

    /// The suggestions of a file as it is now, read in place; none where there is no file.
    pub fn read(path: &Path) -> Result<Suggestions> {
        let (text, _) = decoded(&bytes_of(path)?);
        Ok(Suggestions::new(text.split(['\r', '\n'])))
    }

    /// Adds keywords to the file, each as a line at its end, and returns what is suggested then.
    /// Nothing that is in the file is changed, and a file that holds them all is not written.
    pub fn add(path: &Path, keywords: &[String]) -> Result<Suggestions> {
        let bytes = bytes_of(path)?;
        let (text, is_utf8) = decoded(&bytes);
        let before = Suggestions::new(text.split(['\r', '\n']));
        let mut after = Suggestions::new(text.split(['\r', '\n']).chain(keywords.iter().map(String::as_str)));
        if after == before {
            return Ok(before);
        }
        if !is_utf8 {
            return Err(Error::invalid("Keywords are added only to a file in UTF-8, and this one is not").at(path));
        }
        let known: HashSet<&str> = before.known.iter().map(|known| known.keyword.as_str()).collect();
        let mut lines = String::new();
        if !bytes.is_empty() && !bytes.ends_with(b"\n") {
            lines.push('\n');
        }
        for known in after.known.iter().filter(|new| !known.contains(new.keyword.as_str())) {
            lines.push_str(&known.keyword);
            lines.push('\n');
        }
        if (bytes.len() + lines.len()) as u64 > LARGEST {
            // A file that is full gets no more lines.
            after = before.clone();
        } else {
            let failed = |e: std::io::Error| Error::io("The suggestions cannot be kept", path, &e);
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .map_err(failed)?;
            file.write_all(lines.as_bytes()).map_err(failed)?;
        }
        Ok(after)
    }

    /// The keywords, in order.
    pub fn keywords(&self) -> impl Iterator<Item = &str> {
        self.known.iter().map(|known| known.keyword.as_str())
    }

    pub fn len(&self) -> usize {
        self.known.len()
    }

    pub fn is_empty(&self) -> bool {
        self.known.is_empty()
    }

    /// The keywords to suggest while `entry` is typed and the cursor is at `cursor` (in bytes):
    /// those with a word that starts with the word in front of the cursor. A path (a keyword with
    /// `|`) is suggested only where `paths` says that the field takes paths.
    pub fn matching(&self, entry: &str, cursor: usize, paths: bool) -> Vec<&str> {
        let Some(Typed { word, .. }) = typed(entry, cursor) else {
            return Vec::new();
        };
        let start = folded(&entry[word..cursor]);
        self.known
            .iter()
            .filter(|known| paths || !known.keyword.contains('|'))
            .filter(|known| known.words.iter().any(|word| word.starts_with(&start)))
            .map(|known| known.keyword.as_str())
            .collect()
    }
}

/// The content of the file; nothing where there is no file.
fn bytes_of(path: &Path) -> Result<Vec<u8>> {
    let failed = |e: std::io::Error| Error::io("The suggestions cannot be read", path, &e);
    let found = match std::fs::metadata(path) {
        Ok(found) => found,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(failed(e)),
    };
    if !found.is_file() || found.len() > LARGEST {
        return Err(Error::invalid("This is not a file of suggestions of a usable size").at(path));
    }
    std::fs::read(path).map_err(failed)
}

/// The text of the file, and whether it is UTF-8. As with a keyword list, another encoding is read.
fn decoded(bytes: &[u8]) -> (String, bool) {
    (keywords::decode(bytes).0, std::str::from_utf8(bytes).is_ok())
}

/// The places (in bytes) in an entry at which what is being typed starts.
struct Typed {
    /// The keyword that the cursor is in.
    keyword: usize,
    /// The word of it that the cursor is behind.
    word: usize,
}

/// What is being typed in front of the cursor; `None` where that is no word.
fn typed(entry: &str, cursor: usize) -> Option<Typed> {
    let before = entry.get(..cursor)?;
    let prefix = ["+++", "---"]
        .iter()
        .any(|prefix| entry.trim_start().starts_with(prefix));
    let behind_prefix = if prefix {
        entry.len() - entry.trim_start().len() + 3
    } else {
        0
    };
    let separator = before.rfind([';', '\r', '\n']).map_or(0, |at| at + 1);
    let from = separator.max(behind_prefix);
    let keyword = from + before.get(from..)?.find(|letter: char| !letter.is_whitespace())?;
    let blank = before[keyword..]
        .char_indices()
        .rfind(|(_, letter)| letter.is_whitespace());
    let word = keyword + blank.map_or(0, |(at, blank)| at + blank.len_utf8());
    (word < cursor).then_some(Typed { keyword, word })
}

/// Takes a suggestion: it stands in the place of what was typed of it, with a semicolon behind it.
/// That is the word in front of the cursor, and the words in front of that one as far as the
/// suggestion starts with them ("green ap" is all typed of "green apple"). What is behind the
/// cursor stays.
pub fn complete(entry: &str, cursor: usize, keyword: &str) -> Completed {
    let (from, behind) = match typed(entry, cursor) {
        Some(typed) => {
            let words = |text: &str| text.split_whitespace().map(folded).collect::<Vec<_>>().join(" ");
            let whole = words(keyword);
            let in_keyword = entry[typed.keyword..cursor].char_indices();
            let starts = in_keyword.scan(true, |behind_blank, (at, letter)| {
                let starts = *behind_blank && !letter.is_whitespace();
                *behind_blank = letter.is_whitespace();
                Some(starts.then_some(typed.keyword + at))
            });
            let from = starts
                .flatten()
                .find(|at| whole.starts_with(&words(&entry[*at..cursor])));
            (from.unwrap_or(typed.word), cursor)
        }
        // Another text than the one that was matched: nothing of it is replaced.
        None => (entry.len(), entry.len()),
    };
    let mut text = format!("{}{keyword}; ", &entry[..from]);
    let cursor = text.len();
    text.push_str(entry[behind..].trim_start_matches(' '));
    Completed { text, cursor }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEYWORDS: [&str; 9] = [
        "Zebra",
        "apple pie",
        "Apple",
        "green apple",
        "pineapple",
        "apricot",
        "APPLE",
        "fruit|apple",
        "T-rex",
    ];

    fn at_end(entry: &str) -> Vec<String> {
        let suggestions = Suggestions::new(KEYWORDS);
        let matching = suggestions.matching(entry, entry.len(), false);
        matching.into_iter().map(str::to_string).collect()
    }

    #[test]
    fn the_start_of_each_word_is_matched_without_regard_to_case_in_order() {
        // As FPT 4.3 does it.
        assert_eq!(at_end("a"), ["APPLE", "Apple", "apple pie", "apricot", "green apple"]);
        assert_eq!(at_end("pi"), ["apple pie", "pineapple"]);
        assert_eq!(at_end("x; zeb"), ["Zebra"]);
        assert_eq!(at_end("x;zeb"), ["Zebra"]);
        assert_eq!(at_end("+++gre"), ["green apple"]);
        assert_eq!(at_end(" --- apr"), ["apricot"]);
        assert_eq!(at_end("green apr"), ["apricot"], "the last word counts");
        for nothing in ["", "+++", "---", "Zebra;", "Zebra; ", "apple ", "+", "qq", "apple,pi"] {
            assert_eq!(at_end(nothing), [""; 0], "{nothing:?}");
        }
        // Only what is in front of the cursor counts.
        let suggestions = Suggestions::new(KEYWORDS);
        assert_eq!(suggestions.matching("zez;x", 2, false), ["Zebra"]);
        assert_eq!(suggestions.matching("é", 1, false), [""; 0], "inside a letter");
        assert_eq!(suggestions.matching("a", 9, false), [""; 0], "behind the end");
        assert_eq!(suggestions.matching("+++z", 2, false), [""; 0], "inside the prefix");
        // A keyword with a hyphen is one word, unlike in FPT.
        assert_eq!(at_end("t-r"), ["T-rex"]);
    }

    #[test]
    fn accents_do_not_count_as_in_fpt() {
        // FPT's `arg` finds `ärger`.
        let suggestions = Suggestions::new(["ärger", "Straße", "Ørsted", "cafe\u{301} noir", "arm"]);
        let at_end = |entry: &str| suggestions.matching(entry, entry.len(), false);
        assert_eq!(at_end("arg"), ["ärger"]);
        assert_eq!(at_end("ÄR"), ["ärger", "arm"]);
        assert_eq!(at_end("strass"), ["Straße"]);
        assert_eq!(at_end("ors"), ["Ørsted"]);
        assert_eq!(at_end("café n"), ["cafe\u{301} noir"], "accents apart or in the letter");
        assert_eq!(complete("x; ärg", 7, "ärger").text, "x; ärger; ");
        assert_eq!(complete("cafe no", 7, "cafe\u{301} noir").text, "cafe\u{301} noir; ");
    }

    #[test]
    fn a_path_is_suggested_only_where_the_field_takes_paths() {
        let suggestions = Suggestions::new(KEYWORDS);
        assert_eq!(suggestions.matching("fr", 2, true), ["fruit|apple"]);
        assert_eq!(suggestions.matching("fr", 2, false), [""; 0]);
    }

    #[test]
    fn a_suggestion_takes_the_place_of_what_was_typed_of_it() {
        let taken = |entry: &str, keyword: &str| complete(entry, entry.len(), keyword).text;
        assert_eq!(taken("app", "apple pie"), "apple pie; ");
        assert_eq!(taken("x; zeb", "Zebra"), "x; Zebra; ");
        assert_eq!(taken("+++gre", "green apple"), "+++green apple; ");
        assert_eq!(taken("--- app", "Apple"), "--- Apple; ");
        assert_eq!(taken("pi", "apple pie"), "apple pie; ");
        // FPT leaves "green green apple;".
        assert_eq!(taken("x;Green  ap", "green apple"), "x;green apple; ");
        assert_eq!(taken("a b a b c", "a b cd"), "a b a b cd; ");
        // What is typed in front of it and is not of it stays.
        assert_eq!(taken("x;big green appl", "Apple"), "x;big green Apple; ");
        // What is behind the cursor stays.
        let middle = complete("grzz;zebra;", 2, "green apple");
        assert_eq!((middle.text.as_str(), middle.cursor), ("green apple; zz;zebra;", 13));
        // Nothing is replaced where nothing was typed.
        assert_eq!(complete("Zebra; ", 7, "Apple").text, "Zebra; Apple; ");
        assert_eq!(complete("é", 1, "Apple").text, "éApple; ");
    }

    #[test]
    fn what_cannot_be_typed_as_one_keyword_is_not_suggested() {
        let long = "x".repeat(LONGEST + 1);
        let kept = Suggestions::new(["  a  ", "", "b;c", "+++d", "---e", "f\tg", &long, "a", "-h"]);
        let words: Vec<&str> = kept.known.iter().map(|known| known.keyword.as_str()).collect();
        assert_eq!(words, ["-h", "a"]);
    }

    #[test]
    fn keywords_are_added_at_the_end_of_a_file_that_keeps_everything_else() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        let add = |keywords: &[&str]| {
            let keywords: Vec<String> = keywords.iter().map(|keyword| keyword.to_string()).collect();
            Suggestions::add(&path, &keywords)
        };
        assert!(Suggestions::read(&path).unwrap().is_empty());
        assert!(add(&[]).unwrap().is_empty());
        assert!(!path.exists(), "nothing to add makes no file");
        assert_eq!(add(&["Zebra", "ähre", "Zebra", "no;no"]).unwrap().len(), 2);
        // In the order of the suggestions, where an accent does not count.
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "ähre\nZebra\n");
        // The user's own lines stay as they are, also those that are not suggested.
        let mine = "\u{feff}otter\r\n\r\n  with; semicolon\r\nZebra";
        std::fs::write(&path, mine).unwrap();
        assert_eq!(add(&["otter", "Zebra"]).unwrap().len(), 2);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), mine, "nothing is new");
        let added = add(&["otter", "lynx"]).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), format!("{mine}\nlynx\n"));
        assert_eq!(added, Suggestions::read(&path).unwrap());
        assert_eq!(added.len(), 3);
        // A file in another encoding is read, and not written to.
        std::fs::write(&path, b"caf\xe9\n").unwrap();
        assert_eq!(Suggestions::read(&path).unwrap(), Suggestions::new(["café"]));
        assert_eq!(add(&["café"]).unwrap().len(), 1);
        assert!(add(&["lynx"]).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"caf\xe9\n");
        // A folder of that name is no file of suggestions.
        assert!(Suggestions::read(dir.path()).is_err());
    }
}
