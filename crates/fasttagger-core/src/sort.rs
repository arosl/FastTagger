//! How the photos of a folder are arranged in the grid (FPT's thumbnail size and labels, sort and
//! Promote, SPEC.md §3.2): the size of the thumbnails, the fields that are shown under them, and the
//! order, by the file name, by the value of a field, by the date the photo was taken or by the date
//! of its file, in two levels, with terms that bring photos to the top.
//!
//! Everything here works on values that were read before. Nothing reads or changes a photo.

use crate::keywords::{Kind, Library};
use crate::model::{MetadataValue, Snapshot, TagId};
use serde::{Deserialize, Serialize};
use std::cmp::{Ordering, Reverse};
use std::collections::HashSet;
use std::fmt;
use std::path::Path;

/// The sizes of a thumbnail that can be chosen: FPT's.
pub const THUMBNAIL_SIZES: [u32; 14] = [64, 96, 128, 160, 192, 224, 256, 288, 320, 384, 448, 512, 576, 640];

/// What a level of the sorting goes by.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortBy {
    #[default]
    FileName,
    /// The field with this ID.
    Field(String),
    /// When the photo was taken, as its metadata says ([`date_taken`]).
    DateTaken,
    /// When the file was changed last, as the file system says.
    FileDate,
}

impl SortBy {
    /// What is sorted by is a date: a photo without one comes last in both directions, and no term
    /// promotes anything.
    pub fn is_date(&self) -> bool {
        matches!(self, SortBy::DateTaken | SortBy::FileDate)
    }
}

/// One level of the sorting.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Level {
    pub by: SortBy,
    /// The terms that bring photos to the top, as they are typed ([`Promotion`]).
    #[serde(default)]
    pub promote: String,
}

/// How the photos are shown: what the user chose on the page "Sort and Thumbnails".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Arrangement {
    /// The least width that a thumbnail is shown in (a row is filled): one of [`THUMBNAIL_SIZES`].
    pub thumbnail_size: u32,
    /// The IDs of the fields that are shown under the file name.
    pub labels: Vec<String>,
    /// The date the photo was taken is shown under the fields.
    pub date_label: bool,
    pub ascending: bool,
    pub first: Level,
    pub second: Option<Level>,
}

impl Default for Arrangement {
    fn default() -> Arrangement {
        Arrangement {
            thumbnail_size: 192,
            labels: Vec::new(),
            date_label: false,
            ascending: true,
            first: Level::default(),
            second: None,
        }
    }
}

impl Arrangement {
    /// The levels, the first one first.
    pub fn levels(&self) -> impl Iterator<Item = &Level> {
        std::iter::once(&self.first).chain(&self.second)
    }

    /// Whether the labels or the order need what the head of a photo holds: its fields or the date
    /// it was taken.
    pub fn reads_photos(&self) -> bool {
        self.has_labels()
            || self
                .levels()
                .any(|level| matches!(level.by, SortBy::Field(_) | SortBy::DateTaken))
    }

    /// Whether anything is shown under the file names.
    pub fn has_labels(&self) -> bool {
        !self.labels.is_empty() || self.date_label
    }

    /// Whether the order needs the date of the files.
    pub fn reads_file_dates(&self) -> bool {
        self.levels().any(|level| level.by == SortBy::FileDate)
    }

    /// The photos stay in the order of the folder: there is nothing to sort by.
    pub fn keeps_order(&self) -> bool {
        self.ascending
            && self
                .levels()
                .all(|level| level.by == SortBy::FileName && level.promote.trim().is_empty())
    }

    /// The same, as far as it is possible with these fields: a field that is gone is no label and
    /// nothing to sort by, and a size that is none of the sizes is the next one there is.
    pub fn with_fields(mut self, ids: &[&str]) -> Arrangement {
        let there = |id: &str| ids.contains(&id);
        self.labels.retain(|id| there(id));
        let usable = |level: &Level| match &level.by {
            SortBy::FileName | SortBy::DateTaken | SortBy::FileDate => true,
            SortBy::Field(id) => there(id),
        };
        self.second = self.second.filter(usable);
        if !usable(&self.first) {
            self.first = self.second.take().unwrap_or_default();
        }
        // A date has no terms.
        for level in std::iter::once(&mut self.first).chain(&mut self.second) {
            if level.by.is_date() {
                level.promote.clear();
            }
        }
        let wanted = self.thumbnail_size;
        self.thumbnail_size = THUMBNAIL_SIZES
            .into_iter()
            .find(|size| *size >= wanted)
            .unwrap_or(THUMBNAIL_SIZES[THUMBNAIL_SIZES.len() - 1]);
        self
    }
}

/// A date and a time as a photo has them written, to the nanosecond. A time zone that the value
/// gives is not applied: the time on the camera's clock counts, as it is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Moment {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    pub nanosecond: u32,
}

/// Reads digits at a place of a text.
struct Digits<'a> {
    text: &'a [u8],
    at: usize,
}

impl Digits<'_> {
    /// So many digits, as a number.
    fn number(&mut self, width: usize) -> Option<u32> {
        let part = self.text.get(self.at..self.at + width)?;
        if !part.iter().all(u8::is_ascii_digit) {
            return None;
        }
        self.at += width;
        Some(part.iter().fold(0, |n, digit| n * 10 + u32::from(digit - b'0')))
    }

    /// One of these characters, if it is there.
    fn skip(&mut self, one_of: &[u8]) -> bool {
        let there = self.text.get(self.at).is_some_and(|c| one_of.contains(c));
        self.at += usize::from(there);
        there
    }

    /// A fraction of a second behind its point: the nanoseconds of its first nine digits.
    fn fraction(&mut self) -> u32 {
        let start = self.at;
        while self.text.get(self.at).is_some_and(u8::is_ascii_digit) {
            self.at += 1;
        }
        fraction(&self.text[start..self.at])
    }

    fn rest(&self) -> &[u8] {
        self.text.get(self.at..).unwrap_or_default()
    }
}

/// The nanoseconds of the digits of a fraction of a second.
fn fraction(digits: &[u8]) -> u32 {
    (0..9).fold(0, |n, place| {
        let digit = digits.get(place).map_or(0, |digit| u32::from(digit - b'0'));
        n * 10 + digit
    })
}

/// A time zone as dates write it: `Z`, `+01:00`, `-0500`, `+01`.
fn is_zone(text: &[u8]) -> bool {
    match text {
        [] | [b'Z'] => true,
        [b'+' | b'-', rest @ ..] => {
            let digits: Vec<u8> = rest.iter().copied().filter(|c| *c != b':').collect();
            matches!(digits.len(), 2 | 4) && digits.iter().all(u8::is_ascii_digit) && rest.len() - digits.len() <= 1
        }
        _ => false,
    }
}

impl Moment {
    /// A date as EXIF, XMP and IPTC write it: `2024:01:02 10:00:00`, `2024-01-02T10:00:00.5+01:00`,
    /// `20240102 100000+0100`, `2024-01-02T10:00`, or only the day (its midnight). What is not such a
    /// date, or no day of the calendar (as `0000:00:00 00:00:00` that cameras write without a clock),
    /// is none.
    pub fn parse(text: &str) -> Option<Moment> {
        let text = text.trim_matches(|c: char| c.is_whitespace() || c == '\0');
        let mut digits = Digits {
            text: text.as_bytes(),
            at: 0,
        };
        let year = digits.number(4)?;
        digits.skip(b":-");
        let month = digits.number(2)?;
        digits.skip(b":-");
        let day = digits.number(2)?;
        let mut time = [0, 0, 0];
        let mut nanosecond = 0;
        if digits.skip(b" T") {
            while digits.skip(b" ") {}
            time[0] = digits.number(2)?;
            digits.skip(b":");
            time[1] = digits.number(2)?;
            let colon = digits.skip(b":");
            match digits.number(2) {
                Some(second) => time[2] = second,
                None if colon => return None,
                None => {}
            }
            if digits.skip(b".,") {
                nanosecond = digits.fraction();
            }
            while digits.skip(b" ") {}
        }
        if !is_zone(digits.rest()) {
            return None;
        }
        let moment = Moment {
            year: u16::try_from(year).ok()?,
            month: u8::try_from(month).ok()?,
            day: u8::try_from(day).ok()?,
            hour: u8::try_from(time[0]).ok()?,
            minute: u8::try_from(time[1]).ok()?,
            second: u8::try_from(time[2]).ok()?,
            nanosecond,
        };
        moment.is_real().then_some(moment)
    }

    fn is_real(&self) -> bool {
        let year = self.year;
        let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
        let days = match self.month {
            2 if leap => 29,
            2 => 28,
            4 | 6 | 9 | 11 => 30,
            _ => 31,
        };
        self.year >= 1
            && (1..=12).contains(&self.month)
            && (1..=days).contains(&self.day)
            && self.hour < 24
            && self.minute < 60
            && self.second < 60
    }
}

impl fmt::Display for Moment {
    /// `2024-01-02 10:00:00`, with the fraction of a second where there is one.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Moment {
            year,
            month,
            day,
            hour,
            minute,
            second,
            nanosecond,
        } = self;
        write!(f, "{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}")?;
        if *nanosecond > 0 {
            let fraction = format!("{nanosecond:09}");
            write!(f, ".{}", fraction.trim_end_matches('0'))?;
        }
        Ok(())
    }
}

/// What else a date of [`TAKEN`] is read with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Beside {
    Nothing,
    /// The tag of the same group with the fraction of a second, which counts where the date has none.
    Fraction(&'static str),
    /// The tag of the same group with the time, for a date that is only a day.
    Time(&'static str),
}

/// Where the date a photo was taken is, in the order in which it is looked for: the first of these
/// tags that holds a date counts. A tag that is there with something that is no date is passed over.
/// The date of the file never stands in. The same for JPEG, PNG and HEIC: their EXIF, XMP and IPTC
/// have the same groups.
pub const TAKEN: [(&str, &str, Beside); 7] = [
    ("ExifIFD", "DateTimeOriginal", Beside::Fraction("SubSecTimeOriginal")),
    ("XMP-exif", "DateTimeOriginal", Beside::Nothing),
    ("ExifIFD", "CreateDate", Beside::Fraction("SubSecTimeDigitized")),
    ("XMP-xmp", "CreateDate", Beside::Nothing),
    ("XMP-photoshop", "DateCreated", Beside::Nothing),
    ("IPTC", "DateCreated", Beside::Time("TimeCreated")),
    // The text "Creation Time" of a PNG.
    ("PNG", "CreationTime", Beside::Nothing),
];

/// When the photo was taken, as what the head of the photo holds says ([`TAKEN`]); none where it says
/// nothing that can be read as a date.
pub fn date_taken(snapshot: &Snapshot) -> Option<Moment> {
    taken(snapshot).map(|taken| taken.moment)
}

/// The date taken of [`date_taken`], with the time zone that the photo gives for it and the tag that it is
/// from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Taken {
    pub moment: Moment,
    /// As `+02:00`: of the date's own text (XMP, the time of IPTC), or for the two dates of EXIF of the tag
    /// beside it (`OffsetTimeOriginal`, `OffsetTimeDigitized`). None where the photo says none.
    pub zone: Option<String>,
    /// The group and the name of the tag, as `ExifIFD:DateTimeOriginal`.
    pub tag: String,
}

/// The tag of EXIF with the time zone of a date of EXIF.
fn exif_zone_tag(group: &str, name: &str) -> Option<&'static str> {
    match (group, name) {
        ("ExifIFD", "DateTimeOriginal") => Some("OffsetTimeOriginal"),
        ("ExifIFD", "CreateDate") => Some("OffsetTimeDigitized"),
        _ => None,
    }
}

/// The time zone at the end of a date or a time, from the byte `from` on (behind the day, whose `-` is
/// no sign), as `+02:00`; `Z` is `+00:00`. None where the text ends without one.
fn zone_in(text: &str, from: usize) -> Option<String> {
    let text = text.trim_matches(|c: char| c.is_whitespace() || c == '\0');
    let rest = text.get(from.min(text.len())..)?;
    let zone = match rest.rfind(['+', '-']) {
        Some(sign) => &rest[sign..],
        None if rest.ends_with('Z') => "Z",
        None => return None,
    };
    if zone.is_empty() || !is_zone(zone.as_bytes()) {
        return None;
    }
    if zone == "Z" {
        return Some("+00:00".to_string());
    }
    let digits: String = zone[1..].chars().filter(char::is_ascii_digit).collect();
    let minutes = digits.get(2..).filter(|minutes| !minutes.is_empty()).unwrap_or("00");
    Some(format!("{}{}:{minutes}", &zone[..1], &digits[..2]))
}

/// See [`Taken`].
pub fn taken(snapshot: &Snapshot) -> Option<Taken> {
    let text = |group: &str, name: &str| match snapshot.first(&TagId::new(group, name)).map(|tag| &tag.value) {
        Some(MetadataValue::Scalar(text)) => Some(text.as_str()),
        _ => None,
    };
    TAKEN.iter().find_map(|(group, name, beside)| {
        let date = text(group, name)?;
        // The day has at least eight characters.
        let mut zone = zone_in(date, 8);
        let moment = match beside {
            Beside::Nothing => Moment::parse(date),
            Beside::Fraction(tag) => {
                let mut moment = Moment::parse(date)?;
                let has_one = date.contains(['.', ',']);
                let digits =
                    text(group, tag).map(|digits| digits.trim_matches(|c: char| c.is_whitespace() || c == '\0'));
                if let Some(digits) = digits.filter(|digits| !has_one && digits.bytes().all(|c| c.is_ascii_digit())) {
                    moment.nanosecond = fraction(digits.as_bytes());
                }
                Some(moment)
            }
            Beside::Time(tag) => match text(group, tag) {
                Some(time) => {
                    let both = Moment::parse(&format!("{} {}", date.trim(), time.trim()));
                    if both.is_some() {
                        zone = zone.or_else(|| zone_in(time, 1));
                    }
                    both.or_else(|| Moment::parse(date))
                }
                None => Moment::parse(date),
            },
        }?;
        if let Some(beside) = exif_zone_tag(group, name) {
            zone = zone.or_else(|| zone_in(text(group, beside)?, 0));
        }
        Some(Taken {
            moment,
            zone,
            tag: format!("{group}:{name}"),
        })
    })
}

/// A letter without its accent, for the order: "Éire" is between "Dane" and "Fin", as in FPT.
/// The letters of the Western and Central European alphabets; every other character is itself.
/// Suggestions compare with it too (`suggest.rs`).
pub(crate) fn plain(letter: char) -> Option<&'static str> {
    Some(match letter {
        'à'..='å' | 'ā' | 'ă' | 'ą' => "a",
        'æ' => "ae",
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => "c",
        'ď' | 'đ' | 'ð' => "d",
        'è'..='ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => "e",
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => "g",
        'ĥ' | 'ħ' => "h",
        'ì'..='ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => "i",
        'ĵ' => "j",
        'ķ' => "k",
        'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => "l",
        'ñ' | 'ń' | 'ņ' | 'ň' => "n",
        'ò'..='ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => "o",
        'œ' => "oe",
        'ŕ' | 'ŗ' | 'ř' => "r",
        'ś' | 'ŝ' | 'ş' | 'š' | 'ș' => "s",
        'ß' => "ss",
        'ţ' | 'ť' | 'ŧ' | 'ț' => "t",
        'ù'..='ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => "u",
        'ŵ' => "w",
        'ý' | 'ÿ' | 'ŷ' => "y",
        'ź' | 'ż' | 'ž' => "z",
        // The accents of a name that is written with them apart, as macOS does.
        '\u{300}'..='\u{36f}' => "",
        _ => return None,
    })
}

/// A text that compares as it is sorted: without regard to case and accents, and with runs of
/// digits as numbers, as in the order of file names.
fn collation(text: &str) -> String {
    let mut key = String::with_capacity(text.len() + 8);
    let lower = text.trim().to_lowercase();
    let mut rest = lower.as_str();
    while let Some(letter) = rest.chars().next() {
        if letter.is_ascii_digit() {
            let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
            let (digits, behind) = rest.split_at(end);
            let number = digits.trim_start_matches('0');
            // Behind a digit, so that numbers stay where digits are, the length decides first.
            key.push('0');
            key.push(char::from_u32(u32::try_from(number.len()).unwrap_or(0xd7ff).min(0xd7ff)).unwrap_or('\0'));
            key.push_str(number);
            rest = behind;
        } else {
            match plain(letter) {
                Some(letters) => key.push_str(letters),
                None => key.push(letter),
            }
            rest = &rest[letter.len_utf8()..];
        }
    }
    key
}

/// The words of a lower-case text, each with the place (in bytes) at which it starts.
fn words(text: &str) -> Vec<(usize, &str)> {
    let mut words = Vec::new();
    let mut start = None;
    for (at, letter) in text.char_indices().chain([(text.len(), ' ')]) {
        match (letter.is_alphanumeric(), start) {
            (true, None) => start = Some(at),
            (false, Some(from)) => {
                words.push((from, &text[from..at]));
                start = None;
            }
            _ => {}
        }
    }
    words
}

/// What may be at one place of a term: one of these runs of words.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Choice {
    /// Each with a space between its words.
    runs: HashSet<String>,
    /// The number of words of the longest one.
    longest: usize,
}

impl Choice {
    fn of<'a>(texts: impl IntoIterator<Item = &'a str>) -> Choice {
        let mut choice = Choice::default();
        for text in texts {
            let lower = text.to_lowercase();
            let run: Vec<&str> = words(&lower).into_iter().map(|(_, word)| word).collect();
            if !run.is_empty() {
                choice.longest = choice.longest.max(run.len());
                choice.runs.insert(run.join(" "));
            }
        }
        choice
    }

    /// Where it is in a text: the first word of each occurrence and the one behind it.
    fn found(&self, text: &[(usize, &str)]) -> Vec<(usize, usize)> {
        let mut found = Vec::new();
        for first in 0..text.len() {
            let mut run = String::new();
            for (at, (_, word)) in text.iter().enumerate().skip(first).take(self.longest) {
                if !run.is_empty() {
                    run.push(' ');
                }
                run.push_str(word);
                if self.runs.contains(&run) {
                    found.push((first, at + 1));
                }
            }
        }
        found
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Needle {
    /// This text, in lower case, anywhere in the value.
    Text(String),
    /// Every choice, as whole words in any order, with at most so many other words between them.
    Near(Vec<Choice>, usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Term {
    needle: Needle,
    /// `^n` in thousandths.
    boost: u64,
}

/// The terms of a Promote box (FPT: "Promote"), as FPT's guide describes them and as FPT 4.3 was
/// seen to follow them:
///
/// - `Spain France`: a photo whose value contains one of them comes to the top;
/// - `Spain France^2`: the photos with France come before those with Spain;
/// - `"John Smith"`: the value contains exactly that;
/// - `"John Smith"~1`: the words are there in any order, with at most one other word between them;
/// - `[animal]`: one of the keywords of the keyword list *animal* is there, as whole words;
///   `[animal:dog]` takes those at and below *dog* only.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Promotion {
    terms: Vec<Term>,
    /// The lists in brackets that there are not.
    unknown: Vec<String>,
}

impl Promotion {
    pub fn parse(text: &str, library: &Library) -> Promotion {
        let mut promotion = Promotion::default();
        let mut rest = text.trim_start();
        while let Some(first) = rest.chars().next() {
            let (body, quoted, behind) = match first {
                '"' => {
                    let inside = &rest[1..];
                    match inside.find('"') {
                        Some(end) => (&inside[..end], true, &inside[end + 1..]),
                        None => (inside, true, ""),
                    }
                }
                '[' => match rest.find(']') {
                    Some(end) => (&rest[..=end], false, &rest[end + 1..]),
                    None => (rest, false, ""),
                },
                _ => {
                    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
                    let end = rest[..end].find('^').unwrap_or(end);
                    (&rest[..end], false, &rest[end..])
                }
            };
            let end = behind.find(char::is_whitespace).unwrap_or(behind.len());
            let (suffix, behind) = behind.split_at(end);
            rest = behind.trim_start();
            let number = |mark: char| -> Option<f64> {
                let after = &suffix[suffix.find(mark)? + 1..];
                let end = after
                    .find(|c: char| !c.is_ascii_digit() && c != '.')
                    .unwrap_or(after.len());
                after[..end].parse().ok()
            };
            // A boost of more than this is as good as this.
            let boost = number('^').map_or(1000, |boost| (boost * 1000.0).clamp(0.0, 1e12) as u64);
            let between = quoted.then(|| number('~')).flatten().map(|n| n.min(1e6) as usize);
            let elements = elements(body);
            let has_list = elements.iter().any(|element| element.starts_with('['));
            let needle = if has_list || between.is_some() {
                let mut choices = Vec::new();
                for element in elements {
                    choices.push(promotion.choice(element, library));
                }
                // What holds no word at all asks for nothing.
                choices.retain(|choice| choice.longest > 0 || has_list);
                (!choices.is_empty()).then(|| Needle::Near(choices, between.unwrap_or(0)))
            } else {
                let text = body.trim().to_lowercase();
                (!text.is_empty()).then_some(Needle::Text(text))
            };
            promotion.terms.extend(needle.map(|needle| Term { needle, boost }));
        }
        promotion
    }

    fn choice(&mut self, element: &str, library: &Library) -> Choice {
        let Some(list) = element.strip_prefix('[') else {
            return Choice::of([element]);
        };
        let list = list.trim_end_matches(']').trim();
        let keywords = list_keywords(list, library);
        if keywords.is_empty() {
            self.unknown.push(list.to_string());
        }
        Choice::of(keywords)
    }

    /// The names of lists in brackets that no keyword list and no keyword has.
    pub fn unknown(&self) -> &[String] {
        &self.unknown
    }

    /// Whether a value comes to the top, and where there: the photo with the highest boost first,
    /// and of those the one that has the term nearest to its start.
    fn rank(&self, value: &str) -> Option<(Reverse<u64>, usize)> {
        if self.terms.is_empty() {
            return None;
        }
        let lower = value.to_lowercase();
        let in_words = words(&lower);
        self.terms
            .iter()
            .filter_map(|term| {
                let at = match &term.needle {
                    Needle::Text(text) => lower.find(text.as_str()),
                    Needle::Near(choices, between) => near(choices, *between, &in_words),
                };
                Some((Reverse(term.boost), at?))
            })
            .min()
    }
}

/// The parts of a term: words, and lists in brackets.
fn elements(body: &str) -> Vec<&str> {
    let mut elements = Vec::new();
    let mut rest = body.trim_start();
    while !rest.is_empty() {
        let end = match rest.starts_with('[') {
            true => rest.find(']').map(|end| end + 1),
            false => rest.find(char::is_whitespace),
        };
        let (element, behind) = rest.split_at(end.unwrap_or(rest.len()));
        elements.push(element);
        rest = behind.trim_start();
    }
    elements
}

/// The keywords that `[name]` stands for, with their synonyms: those of the keyword list file with
/// this name, or else what is called so in the lists with what is under it. `name:keyword` takes
/// the keyword in that file with what is under it.
fn list_keywords<'a>(name: &str, library: &'a Library) -> Vec<&'a str> {
    let same = |a: &str, b: &str| a.trim().to_lowercase() == b.trim().to_lowercase();
    let files = |name: &str| -> Vec<usize> {
        let is_called = |file: &str| {
            let path = Path::new(file);
            let parts = [path.file_stem(), path.file_name()];
            parts
                .into_iter()
                .flatten()
                .any(|part| same(&part.to_string_lossy(), name))
        };
        (0..library.files.len())
            .filter(|index| is_called(&library.files[*index]))
            .collect()
    };
    let is_in = |node: usize, files: &[usize]| library.nodes[node].sources.iter().any(|(file, _)| files.contains(file));
    let mut wanted: Vec<bool> = vec![false; library.nodes.len()];
    let whole = files(name);
    if whole.is_empty() {
        let (inside, keyword) = match name.split_once(':') {
            Some((file, keyword)) => (Some(files(file)), keyword),
            None => (None, name),
        };
        // A parent comes before what is under it.
        for node in library.in_order() {
            let there = inside.as_ref().is_none_or(|files| is_in(node, files));
            let below = library.nodes[node].parent.is_some_and(|parent| wanted[parent]);
            wanted[node] = there && (below || same(&library.nodes[node].text, keyword));
        }
    } else {
        for (node, wanted) in wanted.iter_mut().enumerate() {
            *wanted = is_in(node, &whole);
        }
    }
    library
        .nodes
        .iter()
        .zip(wanted)
        .filter(|(node, wanted)| *wanted && node.kind == Kind::Keyword)
        .flat_map(|(node, _)| std::iter::once(&node.text).chain(&node.synonyms))
        .map(String::as_str)
        .collect()
}

/// Where the choices are together with at most `between` other words among them: the place (in
/// bytes) of the first word of the first such group.
fn near(choices: &[Choice], between: usize, text: &[(usize, &str)]) -> Option<usize> {
    let found: Vec<Vec<(usize, usize)>> = choices.iter().map(|choice| choice.found(text)).collect();
    let mut starts: Vec<usize> = found.iter().flatten().map(|(first, _)| *first).collect();
    starts.sort_unstable();
    starts.dedup();
    starts.into_iter().find_map(|start| {
        let mut end = start;
        let mut own = 0;
        for places in &found {
            // The one that ends first, and of those the longest.
            let (first, behind) = places
                .iter()
                .filter(|(first, _)| *first >= start)
                .min_by_key(|(first, behind)| (*behind, *first))?;
            end = end.max(*behind);
            own += behind - first;
        }
        // Where two of them are the same words, they are not both there.
        let others = (end - start).checked_sub(own)?;
        (others <= between).then(|| text[start].0)
    })
}

/// The place of one photo by one level. What is compared first stands first: promoted photos are
/// at the top in either direction.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum LevelKey {
    Promoted((Reverse<u64>, usize), String),
    Plain(String),
    /// When the photo was taken.
    Taken(Option<Moment>),
    /// When its file was changed, in nanoseconds since 1970.
    Changed(Option<i64>),
}

impl LevelKey {
    fn cmp_as(&self, other: &LevelKey, ascending: bool) -> Ordering {
        let directed = |order: Ordering| if ascending { order } else { order.reverse() };
        // A photo without a date comes after those with one, in either direction.
        fn dated<T: Ord>(a: &Option<T>, b: &Option<T>, directed: impl Fn(Ordering) -> Ordering) -> Ordering {
            match (a, b) {
                (Some(a), Some(b)) => directed(a.cmp(b)),
                (a, b) => a.is_none().cmp(&b.is_none()),
            }
        }
        match (self, other) {
            (LevelKey::Promoted(a, text_a), LevelKey::Promoted(b, text_b)) => {
                a.cmp(b).then_with(|| directed(text_a.cmp(text_b)))
            }
            (LevelKey::Plain(a), LevelKey::Plain(b)) => directed(a.cmp(b)),
            (LevelKey::Taken(a), LevelKey::Taken(b)) => dated(a, b, directed),
            (LevelKey::Changed(a), LevelKey::Changed(b)) => dated(a, b, directed),
            _ => self.cmp(other),
        }
    }
}

/// The dates of a photo that the order may go by.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Dates {
    /// When it was taken ([`date_taken`]).
    pub taken: Option<Moment>,
    /// When its file was changed, in nanoseconds since 1970.
    pub changed: Option<i64>,
}

/// The place of one photo among the others, made from its values once and compared often.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SortKey {
    levels: Vec<LevelKey>,
    name: String,
}

impl SortKey {
    /// The order of two photos. A value that is missing comes before every other one, and equal
    /// values are in the order of the file names. Descending turns all of it around, but for what
    /// is promoted, and for a missing date: that comes after every date in both directions.
    pub fn cmp_as(&self, other: &SortKey, ascending: bool) -> Ordering {
        let by_level = self
            .levels
            .iter()
            .zip(&other.levels)
            .map(|(a, b)| a.cmp_as(b, ascending));
        let by_name = || {
            let order = self.name.cmp(&other.name);
            if ascending { order } else { order.reverse() }
        };
        by_level.fold(Ordering::Equal, Ordering::then).then_with(by_name)
    }
}

/// An arrangement made ready for many photos: its terms are parsed, with the keyword lists that
/// they name.
#[derive(Debug, Clone)]
pub struct Sorter {
    levels: Vec<(SortBy, Promotion)>,
}

impl Sorter {
    pub fn new(arrangement: &Arrangement, library: &Library) -> Sorter {
        Sorter {
            levels: arrangement
                .levels()
                .map(|level| {
                    let promote = if level.by.is_date() { "" } else { level.promote.as_str() };
                    (level.by.clone(), Promotion::parse(promote, library))
                })
                .collect(),
        }
    }

    /// The lists in brackets that there are not.
    pub fn unknown(&self) -> Vec<String> {
        self.levels
            .iter()
            .flat_map(|(_, promotion)| promotion.unknown())
            .cloned()
            .collect()
    }

    /// The key of a photo from its file name, the values of its fields, as they are shown, and its
    /// dates.
    pub fn key(&self, name: &str, value: &dyn Fn(&str) -> String, dates: Dates) -> SortKey {
        SortKey {
            levels: self
                .levels
                .iter()
                .map(|(by, promotion)| {
                    let text = match by {
                        SortBy::FileName => name.to_string(),
                        SortBy::Field(id) => value(id),
                        SortBy::DateTaken => return LevelKey::Taken(dates.taken),
                        SortBy::FileDate => return LevelKey::Changed(dates.changed),
                    };
                    match promotion.rank(&text) {
                        Some(rank) => LevelKey::Promoted(rank, collation(&text)),
                        None => LevelKey::Plain(collation(&text)),
                    }
                })
                .collect(),
            name: collation(name),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keywords;

    fn library(files: &[(&str, &str)]) -> Library {
        let files: Vec<_> = files
            .iter()
            .map(|(name, text)| keywords::parse(name, text.as_bytes()))
            .collect();
        Library::build(&files)
    }

    fn level(by: &str, promote: &str) -> Level {
        Level {
            by: match by {
                "" => SortBy::FileName,
                id => SortBy::Field(id.to_string()),
            },
            promote: promote.to_string(),
        }
    }

    /// The names of photos with one or two values, in the order of the arrangement.
    fn sorted(arrangement: &Arrangement, library: &Library, photos: &[(&str, &str, &str)]) -> Vec<String> {
        let sorter = Sorter::new(arrangement, library);
        let mut keys: Vec<(SortKey, &str)> = photos
            .iter()
            .map(|(name, first, second)| {
                let value = |id: &str| {
                    if id == "first" {
                        first.to_string()
                    } else {
                        second.to_string()
                    }
                };
                (sorter.key(name, &value, Dates::default()), *name)
            })
            .collect();
        keys.sort_by(|a, b| a.0.cmp_as(&b.0, arrangement.ascending));
        keys.into_iter().map(|(_, name)| name.to_string()).collect()
    }

    fn by(first: Level, second: Option<Level>, ascending: bool) -> Arrangement {
        Arrangement {
            first,
            second,
            ascending,
            ..Arrangement::default()
        }
    }

    /// The values of the first recorded run of FPT 4.3, by file name.
    const TITLES: [(&str, &str, &str); 16] = [
        ("p01", "Spain", "b"),
        ("p02", "France", "a"),
        ("p03", "", "c"),
        ("p04", "spain", "a"),
        ("p05", "Éire", "a"),
        ("p06", "10", "a"),
        ("p07", "9", "a"),
        ("p08", "Zulu", "a"),
        ("p09", "apple", "a"),
        ("p10", "Spain trip", "a"),
        ("p11", "Spanish", "a"),
        ("p12", "John Adam Smith", "a"),
        ("p13", "Smith Charles John", "a"),
        ("p14", "John A B Smith", "a"),
        ("p15", "France Spain", "a"),
        ("p16", "Spain", "a"),
    ];

    fn top(promote: &str, count: usize) -> Vec<String> {
        let mut order = sorted(&by(level("first", promote), None, true), &library(&[]), &TITLES);
        order.truncate(count);
        order
    }

    #[test]
    fn values_are_sorted_without_regard_to_case_and_accents_and_numbers_as_numbers() {
        // As FPT 4.3 sorts them, but for p03 (a blank is first here) and p07 before p06.
        assert_eq!(
            top("", 16),
            [
                "p03", "p07", "p06", "p09", "p05", "p02", "p15", "p14", "p12", "p13", "p01", "p04", "p16", "p10",
                "p11", "p08"
            ]
        );
        let mut descending = sorted(&by(level("first", ""), None, false), &library(&[]), &TITLES);
        descending.reverse();
        assert_eq!(descending, top("", 16), "descending is the same order from its end");
        // A name with its accents apart is the same as one with them in its letters.
        assert_eq!(collation("E\u{301}ire"), collation("éire"));
        assert_eq!(collation(" Straße"), "strasse");
        assert!(collation("a2") < collation("a10") && collation("a10") < collation("ab"));
        assert!(collation("a007") == collation("a7") && collation("a0") < collation("a1"));
        assert!(collation("2024:01:02 10:00:00") < collation("2024:01:10 09:00:00"));
    }

    #[test]
    fn a_second_level_sorts_within_equal_values_and_equal_photos_stay_by_name() {
        let photos = [
            ("e", "Spain", "Madrid"),
            ("d", "spain", "Cádiz"),
            ("c", "France", "Nice"),
            ("b", "Spain", "madrid"),
            ("a", "Italy", ""),
            ("f2", "Spain", "Cadiz"),
            ("f10", "Spain", "Cadiz"),
        ];
        let two = |ascending| by(level("first", ""), Some(level("second", "")), ascending);
        let order = sorted(&two(true), &library(&[]), &photos);
        assert_eq!(order, ["c", "a", "d", "f2", "f10", "b", "e"]);
        let order = sorted(&two(false), &library(&[]), &photos);
        assert_eq!(order, ["e", "b", "f10", "f2", "d", "a", "c"]);
        // By name, descending.
        let order = sorted(&by(level("", ""), None, false), &library(&[]), &photos);
        assert_eq!(order, ["f10", "f2", "e", "d", "c", "b", "a"]);
        // Each level has its own terms.
        let promoted = by(level("first", "spain"), Some(level("second", "madrid")), true);
        let order = sorted(&promoted, &library(&[]), &photos);
        assert_eq!(order, ["b", "e", "d", "f2", "f10", "c", "a"]);
    }

    #[test]
    fn promoted_photos_are_at_the_top_by_boost_and_by_where_the_term_is() {
        // The orders that FPT 4.3 gave. "Spanish" does not contain "Spain".
        assert_eq!(top("Spain", 6), ["p01", "p04", "p16", "p10", "p15", "p03"]);
        assert_eq!(
            top("Spain France^2", 7),
            ["p02", "p15", "p01", "p04", "p16", "p10", "p03"]
        );
        assert_eq!(top("ain", 5), ["p01", "p04", "p16", "p10", "p15"], "a part of a word");
        assert_eq!(top("\"John Smith\"~1", 3), ["p12", "p13", "p03"]);
        assert_eq!(
            top("\"john smith\"", 1),
            ["p03"],
            "the words are not next to each other"
        );
        assert_eq!(
            top("\"hn Adam Sm\"", 2),
            ["p12", "p03"],
            "what is quoted is anywhere in the text"
        );
        assert_eq!(
            top("\"john smith\"~2", 3),
            ["p14", "p12", "p13"],
            "nearer is not higher"
        );
        assert_eq!(top("\"smith john\"~0", 1), ["p03"]);
        // A boost below 1 comes after what has none; a photo takes the highest of its terms.
        assert_eq!(top("Spain^0.5 France", 4), ["p02", "p15", "p01", "p04"]);
        // At the top in the other direction too.
        let order = sorted(&by(level("first", "Spain"), None, false), &library(&[]), &TITLES);
        assert_eq!(order[..6], ["p10", "p16", "p04", "p01", "p15", "p08"]);
        // By the file name, too.
        let order = sorted(&by(level("", "p09 p07"), None, true), &library(&[]), &TITLES);
        assert_eq!(order[..3], ["p07", "p09", "p01"]);
    }

    #[test]
    fn a_keyword_list_promotes_what_holds_one_of_its_keywords() {
        let lists = library(&[
            (
                "/lists/animal.txt",
                "dog\n\tpoodle\nhorse\n\twild horse\n\t\t{mustang}\n[pets]\n\tcat\n",
            ),
            ("/lists/nature.txt", "geyser\n\tOld Faithful\nlake\n"),
        ]);
        let photos = [
            ("a", "dog; lake;", ""),
            ("b", "lake; tree; house; dog;", ""),
            ("c", "wild horse; geyser;", ""),
            ("d", "scatter;", ""),
            ("e", "Old Faithful; Cat;", ""),
            ("f", "mustang;", ""),
            ("g", "", ""),
            ("h", "poodle;", ""),
        ];
        let top = |promote: &str| {
            let sorter = Sorter::new(&by(level("first", promote), None, true), &lists);
            let mut found: Vec<&str> = photos
                .iter()
                .filter(|(name, value, _)| {
                    let key = sorter.key(name, &|_| value.to_string(), Dates::default());
                    matches!(key.levels[0], LevelKey::Promoted(..))
                })
                .map(|(name, ..)| *name)
                .collect();
            found.sort_unstable();
            (found.concat(), sorter.unknown().join(","))
        };
        let nothing = String::new;
        // The words of a list are whole words: "scatter" holds no cat.
        assert_eq!(top("[animal]"), ("abcefh".to_string(), nothing()));
        assert_eq!(top("[Animal.TXT]"), ("abcefh".to_string(), nothing()));
        assert_eq!(top("[nature]"), ("abce".to_string(), nothing()));
        assert_eq!(top("[animal:horse]"), ("cf".to_string(), nothing()));
        assert_eq!(
            top("[pets]"),
            ("e".to_string(), nothing()),
            "a category, with what is under it"
        );
        assert_eq!(top("[dog]"), ("abh".to_string(), nothing()));
        // Any keyword of the one and any of the other, with so many words between them.
        assert_eq!(top("\"[animal] [nature]\"~2"), ("abce".to_string(), nothing()));
        assert_eq!(top("\"[animal] [nature]\"~1"), ("ace".to_string(), nothing()));
        assert_eq!(top("\"[animal] [nature]\""), ("ace".to_string(), nothing()));
        assert_eq!(top("\"tree [animal]\"~1"), ("b".to_string(), nothing()));
        // What there is not promotes nothing and is said.
        assert_eq!(top("[fish]"), (nothing(), "fish".to_string()));
        assert_eq!(top("\"[fish] dog\"~9 lake^2"), ("ab".to_string(), "fish".to_string()));
        assert_eq!(top("[nature:dog]"), (nothing(), "nature:dog".to_string()));
    }

    #[test]
    fn terms_that_are_not_finished_promote_what_they_say() {
        let lists = library(&[]);
        let count = |text: &str| Promotion::parse(text, &lists).terms.len();
        assert_eq!(
            (count(""), count("  "), count("\"\""), count("\"\"~2"), count("^2")),
            (0, 0, 0, 0, 0)
        );
        assert_eq!(
            (count("a b"), count("\"a b\" c^3 d"), count("a^"), count("\"a b")),
            (2, 3, 1, 1)
        );
        assert_eq!(Promotion::parse("[a", &lists).unknown(), ["a"]);
        assert_eq!(
            Promotion::parse("\"x\"~", &lists).terms[0].needle,
            Needle::Text("x".to_string())
        );
        assert_eq!(Promotion::parse("a^1.5", &lists).terms[0].boost, 1500);
        assert_eq!(Promotion::parse("a^x", &lists).terms[0].boost, 1000);
        assert_eq!(Promotion::parse("\"a b\"~1^4", &lists).terms[0].boost, 4000);
        // Two places ask for two words.
        let twice = Promotion::parse("\"dog dog\"~3", &lists);
        assert!(twice.rank("a dog").is_none());
        // Whatever is typed, nothing breaks.
        for text in [
            "\"",
            "[",
            "]",
            "~1",
            "\"a\"^",
            "^^",
            "[]",
            "\"[]\"~1",
            "é\"ß\"~1^é",
            "\u{300}",
        ] {
            Promotion::parse(text, &lists).rank("a é ß");
        }
    }

    #[test]
    fn an_arrangement_keeps_what_the_fields_allow() {
        let saved = Arrangement {
            thumbnail_size: 200,
            labels: vec!["title".to_string(), "gone".to_string()],
            date_label: true,
            ascending: false,
            first: level("gone", "x"),
            second: Some(level("title", "y")),
        };
        let usable = saved.clone().with_fields(&["title"]);
        assert_eq!(usable.labels, ["title"]);
        assert_eq!((usable.first, usable.second), (level("title", "y"), None));
        assert_eq!(usable.thumbnail_size, 224);
        let usable = saved.with_fields(&[]);
        assert_eq!((usable.first, usable.second), (Level::default(), None));
        assert!(!usable.ascending);
        // What an older or a damaged record does not say is as at the start.
        let read: Arrangement = serde_json::from_str("{\"thumbnail_size\": 4000}").unwrap();
        assert_eq!(read.clone().with_fields(&[]).thumbnail_size, 640);
        assert!(read.keeps_order() && Arrangement::default().keeps_order());
        assert!(!by(level("", "a"), None, true).keeps_order());
        assert!(!by(level("", ""), None, false).keeps_order());
        assert!(!by(level("", ""), Some(level("title", "")), true).keeps_order());
        assert!(THUMBNAIL_SIZES.contains(&Arrangement::default().thumbnail_size));
    }

    fn moment(text: &str) -> Moment {
        Moment::parse(text).unwrap_or_else(|| unreachable!("{text} is a date"))
    }

    #[test]
    fn dates_are_read_as_exif_xmp_and_iptc_write_them_and_nothing_else_is_a_date() {
        let noon = Moment {
            year: 2024,
            month: 1,
            day: 2,
            hour: 12,
            minute: 0,
            second: 0,
            nanosecond: 0,
        };
        for text in [
            "2024:01:02 12:00:00",
            "2024-01-02T12:00:00",
            "2024-01-02T12:00:00Z",
            "2024-01-02T12:00:00+05:30",
            "2024-01-02T12:00:00-0800",
            "2024-01-02T12:00",
            "2024-01-02T12:00+01:00",
            "20240102 120000+0100",
            " 2024:01:02 12:00:00\0",
            "2024:01:02  12:00:00",
        ] {
            assert_eq!(Moment::parse(text), Some(noon), "{text}");
        }
        assert_eq!(
            moment("2024-01-02"),
            Moment { hour: 0, ..noon },
            "a day without a time is its midnight"
        );
        assert_eq!(moment("2024:01:02 12:00:00.5").nanosecond, 500_000_000);
        assert_eq!(moment("2024-01-02T12:00:00,0123456789+01:00").nanosecond, 12_345_678);
        // The time zone is not applied: the clock of the camera counts.
        assert_eq!(moment("2024-01-02T12:00:00+09:00"), moment("2024-01-02T12:00:00-09:00"));
        for text in [
            "",
            "    :  :     :  :  ",
            "0000:00:00 00:00:00",
            "2024:13:01 00:00:00",
            "2023:02:29 00:00:00",
            "2024:04:31 00:00:00",
            "2024:01:02 24:00:00",
            "2024:01:02 12:60:00",
            "2024:01:02 12:00:60",
            "2024:01:02 12:00:",
            "2024:01:02 12",
            "2024",
            "2024-01",
            "yesterday",
            "Sat, 02 Jan 2024 12:00:00 GMT",
            "2024:01:02 12:00:00 and more",
            "2024:01:02 12:00:00+1",
            "２０２４:01:02",
        ] {
            assert_eq!(Moment::parse(text), None, "{text:?} is no date");
        }
        assert_eq!(moment("2024:02:29 23:59:59").to_string(), "2024-02-29 23:59:59");
        assert_eq!(moment("2000:02:29 00:00:00.120").to_string(), "2000-02-29 00:00:00.12");
        assert!(moment("2024:01:02 10:00:00") < moment("2024:01:02 10:00:00.001"));
        assert!(moment("2023:12:31 23:59:59.9") < moment("2024:01:01 00:00:00"));
        // As dates, not as text: "2024-01-03" comes after "2024:01:02 10:00".
        assert!(moment("2024:01:02 10:00:00") < moment("2024-01-03"));
    }

    fn snapshot(tags: &[(&str, &str, &str)]) -> Snapshot {
        Snapshot {
            occurrences: tags
                .iter()
                .map(|(group, name, value)| crate::model::TagOccurrence {
                    family0: String::new(),
                    tag: TagId::new(group, name),
                    copy: 0,
                    path: String::new(),
                    value: MetadataValue::Scalar(value.to_string()),
                    note_of: None,
                })
                .collect(),
        }
    }

    #[test]
    fn the_date_taken_is_the_first_of_its_tags_that_holds_a_date() {
        let taken = |tags: &[(&str, &str, &str)]| date_taken(&snapshot(tags)).map(|moment| moment.to_string());
        let all = [
            ("PNG", "CreationTime", "2017-01-01T00:00:00"),
            ("IPTC", "DateCreated", "2016:01:01"),
            ("IPTC", "TimeCreated", "10:00:00+01:00"),
            ("XMP-photoshop", "DateCreated", "2015-01-01"),
            ("XMP-xmp", "CreateDate", "2014-01-01T00:00:00"),
            ("ExifIFD", "CreateDate", "2013:01:01 00:00:00"),
            ("ExifIFD", "SubSecTimeDigitized", "25"),
            ("XMP-exif", "DateTimeOriginal", "2012-01-01T08:00:00.75+02:00"),
            ("ExifIFD", "DateTimeOriginal", "2011:01:01 00:00:00"),
            ("ExifIFD", "SubSecTimeOriginal", "042 "),
            ("IFD0", "ModifyDate", "2010:01:01 00:00:00"),
        ];
        // Each tag is passed over when the ones before it are gone, and when they hold no date.
        let expected = [
            "2011-01-01 00:00:00.042",
            "2012-01-01 08:00:00.75",
            "2013-01-01 00:00:00.25",
            "2014-01-01 00:00:00",
            "2015-01-01 00:00:00",
            "2016-01-01 10:00:00",
            "2017-01-01 00:00:00",
        ];
        let dates: Vec<&str> = TAKEN.iter().map(|(_, name, _)| *name).collect();
        for (skipped, wanted) in expected.iter().enumerate() {
            let gone: Vec<(&str, &str)> = TAKEN[..skipped]
                .iter()
                .map(|(group, name, _)| (*group, *name))
                .collect();
            let left: Vec<(&str, &str, &str)> = all
                .iter()
                .filter(|(group, name, _)| !gone.contains(&(*group, *name)))
                .copied()
                .collect();
            assert_eq!(taken(&left).as_deref(), Some(*wanted), "without {gone:?}");
            let broken: Vec<(&str, &str, &str)> = all
                .iter()
                .map(|(group, name, value)| match gone.contains(&(*group, *name)) {
                    true => (*group, *name, "0000:00:00 00:00:00"),
                    false => (*group, *name, *value),
                })
                .collect();
            assert_eq!(taken(&broken).as_deref(), Some(*wanted), "with {gone:?} broken");
        }
        assert_eq!(dates.len(), expected.len());
        // The date the metadata was changed is none, nor is a date of another group.
        assert_eq!(taken(&all[10..]), None);
        assert_eq!(taken(&[("IFD0", "DateTimeOriginal", "2011:01:01 00:00:00")]), None);
        assert_eq!(taken(&[]), None);
        // A fraction of its own counts before the tag of the fractions; a broken one is none.
        let with = |date: &str, fraction: &str| {
            taken(&[
                ("ExifIFD", "DateTimeOriginal", date),
                ("ExifIFD", "SubSecTimeOriginal", fraction),
            ])
        };
        assert_eq!(
            with("2011:01:01 00:00:00.5", "9").as_deref(),
            Some("2011-01-01 00:00:00.5")
        );
        assert_eq!(
            with("2011:01:01 00:00:00", "x9").as_deref(),
            Some("2011-01-01 00:00:00")
        );
        assert_eq!(with("2011:01:01 00:00:00", "").as_deref(), Some("2011-01-01 00:00:00"));
        // A day of IPTC without its time, or with one that is broken, is its midnight.
        let iptc = |time: Option<&str>| {
            let mut tags = vec![("IPTC", "DateCreated", "20160101")];
            tags.extend(time.map(|time| ("IPTC", "TimeCreated", time)));
            taken(&tags)
        };
        assert_eq!(iptc(None).as_deref(), Some("2016-01-01 00:00:00"));
        assert_eq!(iptc(Some("25:00:00")).as_deref(), Some("2016-01-01 00:00:00"));
        assert_eq!(iptc(Some("101500-0500")).as_deref(), Some("2016-01-01 10:15:00"));
        // What is not a text is no date.
        let mut list = snapshot(&[]);
        list.occurrences.push(crate::model::TagOccurrence {
            value: MetadataValue::OrderedList(vec!["2011:01:01 00:00:00".to_string()]),
            ..snapshot(&[("ExifIFD", "DateTimeOriginal", "")]).occurrences.remove(0)
        });
        assert_eq!(date_taken(&list), None);
    }

    #[test]
    fn the_time_zone_of_the_date_taken_is_the_one_that_the_photo_gives_with_that_date() {
        let zone = |tags: &[(&str, &str, &str)]| {
            let found = taken(&snapshot(tags)).unwrap();
            (found.moment.to_string(), found.zone, found.tag)
        };
        let exif = ("ExifIFD", "DateTimeOriginal", "2011:01:01 10:00:00");
        assert_eq!(
            zone(&[exif, ("ExifIFD", "OffsetTimeOriginal", "+02:00")]),
            (
                "2011-01-01 10:00:00".to_string(),
                Some("+02:00".to_string()),
                "ExifIFD:DateTimeOriginal".to_string()
            )
        );
        // Only the zone of that date counts: the zone of another date of EXIF is none of its.
        assert_eq!(zone(&[exif, ("ExifIFD", "OffsetTimeDigitized", "+02:00")]).1, None);
        assert_eq!(zone(&[exif, ("ExifIFD", "OffsetTime", "+02:00")]).1, None);
        assert_eq!(zone(&[exif, ("ExifIFD", "OffsetTimeOriginal", "   ")]).1, None);
        assert_eq!(zone(&[exif, ("ExifIFD", "OffsetTimeOriginal", "2 hours")]).1, None);
        let digitized = ("ExifIFD", "CreateDate", "2013:01:01 00:00:00");
        assert_eq!(
            zone(&[digitized, ("ExifIFD", "OffsetTimeDigitized", "-0530")])
                .1
                .as_deref(),
            Some("-05:30")
        );
        // XMP writes it into the date; the day's own dashes are none.
        let xmp = |date| zone(&[("XMP-exif", "DateTimeOriginal", date)]).1;
        assert_eq!(xmp("2012-01-01T08:00:00.75+02:00").as_deref(), Some("+02:00"));
        assert_eq!(xmp("2012-01-01T08:00:00Z").as_deref(), Some("+00:00"));
        assert_eq!(xmp("2012-01-01T08:00-07").as_deref(), Some("-07:00"));
        assert_eq!(xmp("2012-01-01T08:00:00"), None);
        assert_eq!(xmp("2012-01-01"), None);
        // IPTC writes it into the time.
        let iptc = |time| zone(&[("IPTC", "DateCreated", "20160101"), ("IPTC", "TimeCreated", time)]).1;
        assert_eq!(iptc("10:00:00+01:00").as_deref(), Some("+01:00"));
        assert_eq!(iptc("101500-0500").as_deref(), Some("-05:00"));
        assert_eq!(iptc("10:00:00"), None);
        // A broken time is not read, nor its zone.
        assert_eq!(iptc("25:00:00+01:00"), None);
    }

    /// The names of photos with a date taken, a date of the file and a value, in the order of the
    /// arrangement.
    fn by_dates(arrangement: &Arrangement, photos: &[(&str, &str, Option<i64>, &str)]) -> Vec<String> {
        let sorter = Sorter::new(arrangement, &library(&[]));
        let mut keys: Vec<(SortKey, &str)> = photos
            .iter()
            .map(|(name, taken, changed, value)| {
                let dates = Dates {
                    taken: Moment::parse(taken),
                    changed: *changed,
                };
                (sorter.key(name, &|_| value.to_string(), dates), *name)
            })
            .collect();
        keys.sort_by(|a, b| a.0.cmp_as(&b.0, arrangement.ascending));
        keys.into_iter().map(|(_, name)| name.to_string()).collect()
    }

    #[test]
    fn photos_are_sorted_by_dates_and_those_without_one_come_last_in_both_directions() {
        let date = |by: SortBy| Level {
            by,
            promote: "2024 b".to_string(),
        };
        let photos = [
            ("b", "2024:01:02 10:00:00.5", Some(30), "x"),
            ("a", "2024:01:02 10:00:00.25", Some(30), "y"),
            ("e", "", Some(10), "x"),
            ("c", "2023-12-31", None, "y"),
            ("d", "0000:00:00 00:00:00", Some(20), "y"),
            ("f", "2024:01:02 10:00:00.5", Some(40), "y"),
            ("g", "2024:01:02 10:00:00", None, "x"),
        ];
        // Fractions decide, equal dates are in the order of the names, and what has no date (or one
        // that cannot be read) comes last; a term promotes nothing.
        let taken = |ascending| by(date(SortBy::DateTaken), None, ascending);
        assert_eq!(by_dates(&taken(true), &photos), ["c", "g", "a", "b", "f", "d", "e"]);
        // Descending turns the dates around, and the names among equal ones, as for every value; what
        // has none stays at the end.
        assert_eq!(by_dates(&taken(false), &photos), ["f", "b", "a", "g", "c", "e", "d"]);
        let changed = |ascending| by(date(SortBy::FileDate), None, ascending);
        assert_eq!(by_dates(&changed(true), &photos), ["e", "d", "a", "b", "f", "c", "g"]);
        assert_eq!(by_dates(&changed(false), &photos), ["f", "b", "a", "d", "e", "g", "c"]);
        // As the second level, and with a second level.
        let second = by(level("first", ""), Some(date(SortBy::DateTaken)), true);
        assert_eq!(by_dates(&second, &photos), ["g", "b", "e", "c", "a", "f", "d"]);
        let second = by(level("first", ""), Some(date(SortBy::DateTaken)), false);
        assert_eq!(by_dates(&second, &photos), ["f", "a", "c", "d", "b", "g", "e"]);
        let first = by(date(SortBy::DateTaken), Some(level("first", "")), false);
        assert_eq!(by_dates(&first, &photos), ["f", "b", "a", "g", "c", "d", "e"]);
        // A date needs no field, and is kept with any fields; it has no terms.
        let kept = by(date(SortBy::FileDate), Some(date(SortBy::DateTaken)), true).with_fields(&[]);
        assert_eq!(
            (&kept.first.by, &kept.first.promote),
            (&SortBy::FileDate, &String::new())
        );
        let second = kept.second.as_ref().map(|level| (&level.by, level.promote.as_str()));
        assert_eq!(second, Some((&SortBy::DateTaken, "")));
        let sorter = Sorter::new(&by(date(SortBy::DateTaken), None, true), &library(&[]));
        assert!(sorter.levels.iter().all(|(_, promotion)| promotion.terms.is_empty()));
        // What is read for them.
        assert!(taken(true).reads_photos() && !taken(true).reads_file_dates());
        assert!(!changed(true).reads_photos() && changed(true).reads_file_dates());
        let plain = Arrangement::default();
        assert!(!plain.reads_photos() && !plain.reads_file_dates());
        assert!(
            Arrangement {
                date_label: true,
                ..plain
            }
            .reads_photos()
        );
        // And kept.
        let saved = serde_json::to_string(&kept).unwrap();
        assert!(
            saved.contains("\"file_date\"") && saved.contains("\"date_taken\""),
            "{saved}"
        );
        let read: Arrangement = serde_json::from_str(&saved).unwrap();
        assert_eq!(read, kept);
    }
}
