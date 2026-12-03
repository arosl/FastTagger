//! Plain data of the core API (SPEC.md §5). Everything here serialises to JSON, and nothing
//! here does I/O.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::Path;

/// The class of a core failure. The GUI chooses its presentation from this, never from the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    /// A file or directory operation failed.
    Io,
    /// The system does not have this call where it was made (ENOTSUP and its kin): as the rename
    /// that overwrites nothing on a NAS over SMB and on exFAT on macOS (SPEC.md §9.6).
    Unsupported,
    /// The SQLite store failed or holds something this build cannot read.
    Store,
    /// The metadata backend could not read or prepare a file, and says why.
    Backend,
    /// The caller passed something the core refuses to use (for example a photo over the bounds).
    InvalidInput,
    /// A queue or another bounded resource is full.
    Busy,
    /// Something that the caller read was changed by another FastTagger before the caller's own
    /// change could be saved. Nothing was changed; the caller has to look at what is there now.
    Conflict,
    /// A hard refusal (SPEC.md §1.5), for every caller alike. The code is in
    /// [`Error::refusal`].
    Refused,
    /// A bug in FastTagger: a state that the code rules out.
    Internal,
}

/// A core failure. `path` is separate from `message` so that routine logs can leave file names
/// out (SPEC.md §14.2) while the GUI still shows them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Error {
    pub kind: ErrorKind,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The stable code of a refusal, whose text is the message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<RefusalCode>,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Error {
        Error {
            kind,
            message: message.into(),
            path: None,
            refusal: None,
        }
    }

    pub fn at(mut self, path: &Path) -> Error {
        self.path = Some(path.to_string_lossy().into_owned());
        self
    }

    /// An I/O failure: `what` says what was being done, `path` names the file.
    pub fn io(what: &str, path: &Path, source: &std::io::Error) -> Error {
        Error::new(ErrorKind::Io, format!("{what}: {source}")).at(path)
    }

    pub fn store(what: &str, source: &rusqlite::Error) -> Error {
        Error::new(ErrorKind::Store, format!("{what}: {source}"))
    }

    pub fn invalid(message: impl Into<String>) -> Error {
        Error::new(ErrorKind::InvalidInput, message)
    }

    pub fn internal(message: impl Into<String>) -> Error {
        Error::new(ErrorKind::Internal, message)
    }
}

impl From<Refusal> for Error {
    fn from(refusal: Refusal) -> Error {
        Error {
            refusal: Some(refusal.code),
            ..Error::new(ErrorKind::Refused, refusal.message)
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.path {
            Some(path) => write!(f, "{} ({path})", self.message),
            None => f.write_str(&self.message),
        }
    }
}

impl std::error::Error for Error {}

/// A new random identifier (128 bits from the operating system, as 32 hex digits). Operation,
/// transaction and backup IDs are made with it; they are never derived from a value or a time.
pub fn new_id() -> Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes)
        .map_err(|e| Error::internal(format!("the operating system gave no random bytes: {e}")))?;
    Ok(hex(&bytes))
}

/// Lower-case hexadecimal.
pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(char::from(DIGITS[usize::from(b >> 4)]));
        out.push(char::from(DIGITS[usize::from(b & 0x0f)]));
    }
    out
}

/// Milliseconds since the Unix epoch, for journal records. A clock before 1970 gives 0.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Nanoseconds since the Unix epoch, for file times. A clock before 1970 gives 0.
pub fn now_ns() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------------------------
// Tags and values (SPEC.md §5.1)

/// A physical tag by its documented ExifTool names, which FPT's settings hold (SPEC.md §10.2
/// "Names"): the family 1 group (the specific location, for example `XMP-dc`) and the tag name. Two tags with similar names in different groups are different tags.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TagId {
    pub group: String,
    pub name: String,
}

impl TagId {
    pub fn new(group: &str, name: &str) -> TagId {
        TagId {
            group: group.to_string(),
            name: name.to_string(),
        }
    }

    /// ExifTool compares group and tag names without regard to case.
    pub fn same_as(&self, other: &TagId) -> bool {
        self.group.eq_ignore_ascii_case(&other.group) && self.name.eq_ignore_ascii_case(&other.name)
    }
}

impl fmt::Display for TagId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.group, self.name)
    }
}

/// A value as it is stored in a file. Missing is not a value: a missing tag has no occurrence.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum MetadataValue {
    Scalar(String),
    OrderedList(Vec<String>),
    /// An XMP structure or a list of structures, as compact JSON. Read-only.
    Structured(String),
    /// A value FastTagger does not model (binary data, for example). Read-only. The text says
    /// what it is; it is never the value itself.
    Unsupported(String),
}

/// One occurrence of a tag in a file, as the physical read reports it (SPEC.md §5.2): with its
/// location, and with duplicates kept apart.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TagOccurrence {
    /// ExifTool's family 0 group: `EXIF`, `IPTC`, `XMP`, `File`, `Composite`, …
    pub family0: String,
    pub tag: TagId,
    /// 0 for the first tag of this name in the file, n for ExifTool's "Copy n".
    pub copy: u32,
    /// ExifTool's family 5 group: where in the file the tag is (`JPEG-APP1-XMP`, …).
    pub path: String,
    pub value: MetadataValue,
    /// For a tag that stands for the language or the type of another tag's value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_of: Option<NoteOf>,
}

/// The value that a language (`xml:lang`) or a type (`rdf:datatype`) in an XMP packet is a note of.
/// Such a note is listed as a tag of its own, but it says something of its value only: it goes
/// where the value goes (SPEC.md §10.6). A property that merely has the name of such a tag
/// is a note of nothing.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct NoteOf {
    /// The tag that holds the value. A note of all alternatives of a text is one of an alternative
    /// that FastTagger does not edit, if there is any: it goes with the last of them.
    pub tag: TagId,
    /// The item of the list; `None` for a value that is no list, and for a note of all of it.
    pub item: Option<usize>,
}

/// The group of what a reader says itself of a file (`ExifTool:Warning`): the documented name, by
/// which the oracle of the tests has its notes too (SPEC.md §10.2 "Names").
pub const NOTES: &str = "ExifTool";

impl TagOccurrence {
    /// Derived or volatile values that say nothing about what is stored in the file's metadata:
    /// file system attributes, a reader's own notes, composites.
    pub fn is_derived(&self) -> bool {
        self.family0 == "Composite" || self.family0 == NOTES || (self.family0 == "File" && self.tag.group == "System")
    }
}

/// The name of the tag that stands for a container that is there and could not be read, or not
/// completely. Its group is the container's, and its value ([`MetadataValue::Unsupported`]) says
/// the size and the reason. What such a container may hold is unknown, which is not missing
/// (SPEC.md §10.2).
pub const NOT_DECODED: &str = "NotDecoded";

/// Everything the physical read found in one file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub occurrences: Vec<TagOccurrence>,
}

impl Snapshot {
    /// Every occurrence of a tag, in the order of the read.
    pub fn all<'a>(&'a self, tag: &'a TagId) -> impl Iterator<Item = &'a TagOccurrence> + 'a {
        self.occurrences.iter().filter(move |o| o.tag.same_as(tag))
    }

    /// The first occurrence of a tag.
    pub fn first(&self, tag: &TagId) -> Option<&TagOccurrence> {
        self.occurrences.iter().find(|o| o.tag.same_as(tag))
    }

    /// Whether any tag is stored in the given family 0 group (for example `IPTC`).
    pub fn has_family(&self, family0: &str) -> bool {
        self.occurrences.iter().any(|o| o.family0 == family0)
    }

    /// Why a container was not (completely) read, if so: the container of IPTC is the Photoshop
    /// segment, and those of other families bear their name.
    pub fn not_decoded(&self, family0: &str) -> Option<&str> {
        let container = if family0.eq_ignore_ascii_case("IPTC") {
            "Photoshop"
        } else {
            family0
        };
        self.occurrences.iter().find_map(|o| match &o.value {
            MetadataValue::Unsupported(what)
                if o.tag.name == NOT_DECODED && o.family0.eq_ignore_ascii_case(container) =>
            {
                Some(what.as_str())
            }
            _ => None,
        })
    }
}

/// The value of one field for one file. Missing, empty text, an empty list and unsupported are
/// four different things (SPEC.md §5.1).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum FieldValue {
    Missing,
    Text(String),
    List(Vec<String>),
    /// The stored value cannot be shown or edited as this field (a structure, binary data).
    Unsupported(String),
}

/// What a user asked for, for one field of one file. It holds resolved values only: an
/// abbreviation or a keyword-list selection is expanded before it becomes an action, so a later
/// change of settings or keyword files cannot reinterpret it (SPEC.md §5.6).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum EditAction {
    /// Replace the field's value.
    Set(FieldValue),
    /// Add to the file's own value (`+++`): list items, or text for a text field.
    Append(Vec<String>),
    /// Take away from the file's own value (`---`).
    Remove(Vec<String>),
    /// Delete the field's tags.
    Clear,
}

// ---------------------------------------------------------------------------------------------
// Revisions (SPEC.md §5.8)

/// The identity and attributes of a file that the transaction checks again and again.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FileIdentity {
    /// Device and file number (Unix), or volume serial and file index (Windows).
    pub volume: u64,
    pub file: u64,
    pub links: u64,
    pub size: u64,
    pub mtime_ns: i64,
    /// Permission bits (Unix) or attribute flags (Windows).
    pub mode: u32,
    pub regular: bool,
}

/// A file revision that a write may rely on: its identity plus the SHA-256 of its content.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct VerifiedRevision {
    pub identity: FileIdentity,
    pub sha256: String,
}

impl VerifiedRevision {
    /// Whether `other` is the same version of the photo: the same bytes. A photo that was only
    /// touched, or put back from an exact copy, is the same version; staged edits still apply.
    pub fn same_content(&self, other: &VerifiedRevision) -> bool {
        self.sha256 == other.sha256
    }
}

// ---------------------------------------------------------------------------------------------
// The three kinds of typed result (SPEC.md §1.5)

/// Why the core will not do something, whoever asks. No caller can override a refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefusalCode {
    /// The file's structure is one FastTagger cannot verify a write for (data after the end of
    /// the image that is not recognised or that something untraceable may point to,
    /// extended XMP that is not complete, an unknown segment that would move, …).
    UnsupportedProfile,
    /// An XMP sidecar is associated with the photo (SPEC.md §2).
    AssociatedSidecar,
    InsufficientSpace,
    /// The prepared file is not exactly what the plan predicted.
    VerificationFailed,
    /// A check of the photo's folder failed, or gave no answer (SPEC.md §9.6).
    FolderCheck,
    /// A link, a multiply linked file or a special file.
    NotAPlainFile,
    NotWritable,
    /// The value cannot be stored in the target without loss.
    InvalidValue,
    /// The field's mapping has no verified write footprint.
    UnverifiedMapping,
    /// Two fields want different values in the same physical tag.
    IncompatibleEffects,
    /// No coordination between FastTagger processes is possible for this file, for example
    /// because programs on other computers may write it too (SPEC.md §8.7).
    LockUnavailable,
    /// There is no retained original that was verified.
    BackupFailed,
    /// The metadata backend cannot read the photo.
    BackendUnavailable,
    /// FastTagger has no record of the file that it is asked to remove or put back.
    NotRecorded,
    /// What is at the place of the recorded file is not that file, or nothing is there.
    NotTheRecordedFile,
    /// Something that waits under Recovery needs the file, or it may be the only copy left.
    NeededForRecovery,
    /// A file has the name already, or FastTagger keeps something of another photo of that name.
    NameTaken,
    /// The name cannot be given to a photo.
    InvalidName,
    /// The photo has pending changes, which would be left without their photo.
    PendingChanges,
    /// There is no trash for the place where the photo is.
    NoTrash,
    /// A person staged the change in the window, and only the window takes it back or corrects it.
    StagedInWindow,
    /// The file or folder is in none of the folders that the caller may reach.
    OutsideFolders,
    /// An agent or a script may not do this (SPEC.md §16). A person does it in the window.
    NotForAgents,
    /// The system marks the drive as one to check, or does not say on FAT or exFAT: after an
    /// interrupted write, a leftover there can lead to the clusters of a photo (SPEC.md §4.1,
    /// §8.8). FastTagger removes none of its leftovers there until the drive was checked.
    DriveNotChecked,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Refusal {
    pub code: RefusalCode,
    pub message: String,
}

impl Refusal {
    pub fn new(code: RefusalCode, message: impl Into<String>) -> Refusal {
        Refusal {
            code,
            message: message.into(),
        }
    }
}

/// The photo or its surroundings changed after the edit was staged. The staged intent is kept;
/// only a new, reviewed plan can go on (SPEC.md §3.9: never an automatic rebase).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictCode {
    SourceChanged,
    SourceMissing,
    SidecarAppeared,
    FieldDefinitionChanged,
    /// Another FastTagger process is writing this photo.
    WriterActive,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Conflict {
    pub code: ConflictCode,
    pub message: String,
}

impl Conflict {
    pub fn new(code: ConflictCode, message: impl Into<String>) -> Conflict {
        Conflict {
            code,
            message: message.into(),
        }
    }
}

/// Why something was not done for one photo or one file of a call that handles many: one of the
/// three kinds of SPEC.md §1.5, or a failure. The message is for a person; a caller decides by the
/// codes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", content = "detail", rename_all = "snake_case")]
pub enum Reason {
    Refused(Refusal),
    Conflict(Conflict),
    Failed(Error),
}

impl Reason {
    pub fn message(&self) -> &str {
        match self {
            Reason::Refused(refusal) => &refusal.message,
            Reason::Conflict(conflict) => &conflict.message,
            Reason::Failed(error) => &error.message,
        }
    }
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl From<Refusal> for Reason {
    fn from(refusal: Refusal) -> Reason {
        Reason::Refused(refusal)
    }
}

impl From<Conflict> for Reason {
    fn from(conflict: Conflict) -> Reason {
        Reason::Conflict(conflict)
    }
}

impl From<Error> for Reason {
    fn from(error: Error) -> Reason {
        match error.refusal {
            Some(code) => Reason::Refused(Refusal::new(code, error.message)),
            None => Reason::Failed(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_distinct_and_hex() {
        let a = new_id().unwrap();
        let b = new_id().unwrap();
        assert_eq!(a.len(), 32);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn errors_serialise_without_losing_the_kind() {
        let e = Error::invalid("line break in argument").at(Path::new("/photos/a.jpg"));
        let json = serde_json::to_string(&e).unwrap();
        assert_eq!(
            json,
            r#"{"kind":"invalid_input","message":"line break in argument","path":"/photos/a.jpg"}"#
        );
        assert_eq!(serde_json::from_str::<Error>(&json).unwrap(), e);
    }
}
