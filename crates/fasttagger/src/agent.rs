//! What can be asked of FastTagger without its window (SPEC.md §16):
//! the operations, as commands with JSON output and as the tools of an MCP
//! server over the standard input and output. Each of them calls the core's functions, and the core
//! makes the checks. Two are made here, about what is named: that it is in a folder that may be
//! reached, and that it is a photo, as everything is that the window lists.
//!
//! They read and stage, write what is pending, restore, take the decisions of the Recovery view, save
//! fields and settings, import a settings export of FastPhotoTagger and bring the search index up to
//! date, as a person does in the window and through the same functions (SPEC.md §16). Removing
//! retained originals cannot be undone, so it is the window's alone: it is refused here, with that
//! reason.

use crate::mcp::{self, Called, Content, Server};
use fasttagger_core::commit::Resolution;
use fasttagger_core::engine::{self, Configured, Engine, Settings, StageRequest};
use fasttagger_core::import::{self, ImportChoice, ImportPreview};
use fasttagger_core::keywords::{Chooser, Options};
use fasttagger_core::model::{Refusal, RefusalCode};
use fasttagger_core::search::{Search, UpdateProgress};
use fasttagger_core::store::{StagedBy, StagedOperation};
use fasttagger_core::{Error, ErrorKind, Result, portable, thumbs};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// What an operation changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    /// Nothing.
    Read,
    /// It adds pending changes.
    Stage,
    /// It changes or deletes pending changes.
    Correct,
    /// It changes photos, or what interrupted writes left next to them, as the window's buttons do.
    Write,
    /// It changes FastTagger's own fields, settings or search index, as the window's Settings, Import
    /// Settings and Update Index do. No photo.
    Configure,
    /// Nothing: it is refused to every caller of this module, by its code `not_for_agents`.
    Withheld,
}

/// How an argument is given.
#[derive(Debug, Clone, Copy)]
pub enum Kind {
    Text,
    Number,
    Texts,
    Numbers,
    /// An object with this schema (JSON).
    Object(&'static str),
    /// One of these words.
    Choice(&'static [&'static str]),
}

#[derive(Debug, Clone, Copy)]
pub struct Argument {
    pub name: &'static str,
    pub kind: Kind,
    pub required: bool,
    pub about: &'static str,
}

impl Argument {
    const fn new(name: &'static str, kind: Kind, about: &'static str) -> Argument {
        Argument {
            name,
            kind,
            required: true,
            about,
        }
    }

    const fn optional(self) -> Argument {
        Argument {
            required: false,
            ..self
        }
    }
}

type Run = fn(&mut Agent, &Arguments, &Watch) -> Result<Value>;

/// How many notices of progress a long reading gives at most.
const NOTICES: usize = 20;

/// What goes on around a running operation: whether nobody waits for it any more, and where it tells how
/// far it has come.
pub struct Watch<'a> {
    /// Nobody waits for the answer any more.
    stop: &'a AtomicBool,
    /// Gets how many steps are done, of how many.
    tell: &'a dyn Fn(u64, u64),
}

impl Watch<'_> {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    /// A progress function for a reading of `total` photos, to give to the core: it tells at about every
    /// twentieth of them, so a long reading says so a few times and not once for each photo. The last
    /// photo is not told; the answer follows.
    fn photos(&self, total: usize) -> impl FnMut(usize) {
        let every = total.div_ceil(NOTICES).max(1);
        move |done| {
            if done.is_multiple_of(every) && done < total {
                (self.tell)(done as u64, total as u64);
            }
        }
    }
}

pub struct Operation {
    /// The tool's name. The command's is the same with spaces.
    pub name: &'static str,
    pub class: Class,
    pub about: &'static str,
    /// The arguments besides [`PAGE`].
    takes: &'static [Argument],
    /// The lists of the answer that may be long, as JSON pointers, and how many entries of each an
    /// agent gets at once unless it asks for another number.
    lists: &'static [&'static str],
    at_once: usize,
    run: Run,
}

const FOLDER: Argument = Argument::new("folder", Kind::Text, "A folder, by its whole path.");
const PHOTO: Argument = Argument::new("photo", Kind::Text, "A photo, by its whole path.");
const PHOTOS: Argument = Argument::new("photos", Kind::Texts, "Photos, by their whole paths.");
const FIELD: Argument = Argument::new(
    "field_id",
    Kind::Text,
    "The ID of a field for keywords (settings_read and photos_read have the fields). Other fields are only read.",
);
const ENTRY: Argument = Argument::new(
    "text",
    Kind::Text,
    "The entry as it is typed in the window. `+++a; b` adds keywords, and `---a; b` removes them. A value without a \
     prefix replaces all that the photo holds.",
);
const EXPORT: Argument = Argument::new(
    "export",
    Kind::Text,
    "The file that FastPhotoTagger's \"Export Settings\" wrote, by its whole path.",
);
const CHOICE: Argument = Argument::new(
    "choice",
    Kind::Object(r#"{"type":"object"}"#),
    "What is chosen, as import_preview has it; without it, what is proposed.",
)
.optional();

/// Why the operation that stays the window's is refused (SPEC.md §16).
const REMOVING: &str = "Refused to agents: retained originals are removed by a person, in the window's Retained \
                        Originals. A removal cannot be undone, so an agent may not make one.";

/// Why a save of settings by an agent that turns off the copies of the originals is refused (SPEC.md
/// §16).
const NOT_KEEPING: &str = "Refused to agents: a person turns off \"Keep a copy of each original after a write\", in \
                           the window's Settings. Without it, each write removes its copy of the original, and an \
                           agent may not remove one.";

fn withheld(why: &str) -> Result<Value> {
    Err(Error::from(Refusal::new(RefusalCode::NotForAgents, why)))
}

/// Which part of long lists is wanted.
pub const PAGE: [Argument; 2] = [
    Argument::new(
        "offset",
        Kind::Number,
        "How many entries of a long list are left out at its start.",
    )
    .optional(),
    Argument::new(
        "limit",
        Kind::Number,
        "How many entries of a long list are in the answer.",
    )
    .optional(),
];

const OPTIONS: &str = r#"{"type":"object","additionalProperties":false,"required":["parents","categories","synonyms"],
    "properties":{"parents":{"type":"boolean"},"categories":{"type":"boolean"},"synonyms":{"type":"boolean"}}}"#;

const SEARCH: &str = r#"{"type":"object","additionalProperties":false,"required":["terms"],"properties":{"terms":{"type":"array",
    "items":{"type":"object","additionalProperties":false,"required":["entries"],"properties":{
        "join":{"type":"string","enum":["and","or"],"description":"How this term goes with the ones before it."},
        "entries":{"type":"array","description":"Every entry must match.","items":{"type":"object",
            "additionalProperties":false,"required":["field","text"],"properties":{
                "field":{"type":"string","description":"The ID of a field."},
                "text":{"type":"string","description":"What it shall hold, in the words of the Search page."}}}}}}}}}"#;

const STAGED: &[&str] = &["/staged", "/unchanged", "/not_staged"];

pub const OPERATIONS: &[Operation] = &[
    Operation {
        name: "folder_list",
        class: Class::Read,
        about: "The photos of a folder, not of the folders in it.",
        takes: &[FOLDER],
        lists: &["/entries"],
        at_once: 200,
        run: folder_list,
    },
    Operation {
        name: "photos_read",
        class: Class::Read,
        about: "What each field holds in these photos together, and what it will hold once what is staged is written. \
                Fields where the photos differ are `mixed`; `common` has the keywords that all of them hold, `held` \
                those that any holds. Name one photo to see what that one holds.",
        takes: &[PHOTOS],
        lists: &["/read_only", "/unreadable"],
        at_once: 100,
        run: photos_read,
    },
    Operation {
        name: "photo_metadata",
        class: Class::Read,
        about: "Every EXIF, IPTC and XMP tag that a photo holds on disk.",
        takes: &[PHOTO],
        lists: &[""],
        at_once: 400,
        run: photo_metadata,
    },
    Operation {
        name: "stage",
        class: Class::Stage,
        about: "Stages keywords for photos. No photo is changed: what is staged waits in Pending Changes of the window, \
                where a person reviews and writes it. `not_staged` has the photos for which nothing was staged, each \
                with its reason.",
        takes: &[PHOTOS, FIELD, ENTRY],
        lists: STAGED,
        at_once: 50,
        run: stage,
    },
    Operation {
        name: "lists_read",
        class: Class::Read,
        about: "The keyword lists as a tree of nodes, which are numbered from 0 in the order of `nodes`, with the \
                fingerprint of their version. With `find`, the nodes that contain the text, each with its number and \
                with the names from the top down to it.",
        takes: &[Argument::new(
            "find",
            Kind::Text,
            "A part of a keyword, of a synonym or of a category.",
        )
        .optional()],
        lists: &["/library/nodes", "/library/roots", "/library/diagnostics", "/found"],
        at_once: 300,
        run: lists_read,
    },
    Operation {
        name: "lists_choose",
        class: Class::Stage,
        about: "Stages keywords of the keyword lists for photos, as ticks in the window do. No photo is changed.",
        takes: &[
            PHOTOS,
            FIELD,
            Argument::new(
                "tick",
                Kind::Numbers,
                "The numbers of the keywords that the photos shall have.",
            )
            .optional(),
            Argument::new(
                "untick",
                Kind::Numbers,
                "The numbers of those that they shall not have.",
            )
            .optional(),
            Argument::new(
                "options",
                Kind::Object(OPTIONS),
                "The three boxes of the chooser; without them, as they are in the settings.",
            )
            .optional(),
            Argument::new("fingerprint", Kind::Text, "The version of the lists, from lists_read."),
        ],
        lists: STAGED,
        at_once: 50,
        run: lists_choose,
    },
    Operation {
        name: "pending_list",
        class: Class::Read,
        about: "The pending changes, each with its ID and with who staged it.",
        takes: &[],
        lists: &[""],
        at_once: 50,
        run: pending_list,
    },
    Operation {
        name: "pending_edit",
        class: Class::Correct,
        about: "Corrects a pending change: one with the new entry takes its place. What a person staged in the window \
                is refused.",
        takes: &[
            Argument::new("operation_id", Kind::Text, "The ID of the pending change."),
            ENTRY,
        ],
        lists: STAGED,
        at_once: 50,
        run: pending_edit,
    },
    Operation {
        name: "pending_delete",
        class: Class::Correct,
        about: "Deletes pending changes. What a person staged in the window is refused. No photo is changed.",
        takes: &[Argument::new(
            "operation_ids",
            Kind::Texts,
            "The IDs of the pending changes.",
        )],
        lists: &["/not_discarded"],
        at_once: 100,
        run: pending_delete,
    },
    Operation {
        name: "review",
        class: Class::Read,
        about: "What a write of the pending changes would do to each photo, and the space that it would need. The \
                review checks the photos and their folders as they are now. Nothing is written.",
        takes: &[],
        lists: &["/review/plans"],
        at_once: 20,
        run: review,
    },
    // What changes photos has no long lists: their answer comes once, and a second call does it again.
    Operation {
        name: "write",
        class: Class::Write,
        about: "Writes what is pending, whoever staged it, as the window's Write button does. This includes what a \
                person staged in the window (pending_list and review show what there is). Each photo is written in a \
                transaction of its own and verified. Its original is retained for a restore. `files` has the outcome \
                of each photo. A photo that is refused or in conflict stays as it is, with its changes \
                pending. Through the server, the photos of its folders alone are written.",
        takes: &[],
        lists: &[],
        at_once: 0,
        run: write,
    },
    Operation {
        name: "restore_last",
        class: Class::Write,
        about: "Restores this photo byte for byte from the original that was retained when it was last written, as \
                the window's Restore last write does. What the photo is now is retained first. Refused when no write \
                of it can be restored.",
        takes: &[PHOTO],
        lists: &[],
        at_once: 0,
        run: restore_last,
    },
    Operation {
        name: "restore_batch",
        class: Class::Write,
        about: "Restores the photos of the last write from their retained originals, as the window's Restore batch \
                does. Each photo is restored byte for byte, in a transaction of its own. A photo that changed after \
                that write is a conflict and stays as it is.",
        takes: &[Argument::new(
            "batch_id",
            Kind::Text,
            "The ID of the last write, as originals_list has it under `restorable`. Another one is refused.",
        )],
        lists: &[],
        at_once: 0,
        run: restore_batch,
    },
    Operation {
        name: "recovery_list",
        class: Class::Read,
        about: "The writes that were interrupted and wait for a decision, as the window's Recovery view has them. With \
                a folder, also what interrupted writes left next to its photos.",
        takes: &[FOLDER.optional()],
        lists: &["/items", "/inventory/orphan_staging", "/inventory/api_backups"],
        at_once: 100,
        run: recovery_list,
    },
    Operation {
        name: "recovery_resolve",
        class: Class::Write,
        about: "Decides about an interrupted write of recovery_list's `items`, as the buttons of the window's \
                Recovery view do. `put_back` restores the retained original where the photo is missing \
                (`can_put_back`), never over a file. `accept_current` leaves the files as they are and closes it.",
        takes: &[
            Argument::new(
                "transaction_id",
                Kind::Text,
                "The ID of the interrupted write, from recovery_list.",
            ),
            Argument::new(
                "resolution",
                Kind::Choice(&["put_back", "accept_current"]),
                "What becomes of it.",
            ),
        ],
        lists: &[],
        at_once: 0,
        run: recovery_resolve,
    },
    Operation {
        name: "recovery_put_back",
        class: Class::Write,
        about: "Restores a missing photo from the copy that an interrupted replace left next to it, as the window's \
                Recovery view does. recovery_list with the folder lists these copies (`inventory/api_backups`). It \
                never writes over a file that is there, and the copy stays.",
        takes: &[Argument::new(
            "backup",
            Kind::Text,
            "The copy, by its whole path (`backup_path`).",
        )],
        lists: &[],
        at_once: 0,
        run: recovery_put_back,
    },
    Operation {
        name: "recovery_clean",
        class: Class::Write,
        about: "Removes the leftover working files of interrupted writes next to the photos of a folder, and says how \
                many. The window's Recovery view does the same. recovery_list with the folder lists these files \
                (`inventory/orphan_staging`). Retained originals stay, and so does what a write that waits for a \
                decision needs.",
        takes: &[FOLDER],
        lists: &[],
        at_once: 0,
        run: recovery_clean,
    },
    Operation {
        name: "originals_list",
        class: Class::Read,
        about: "The folders where originals of written photos are retained, and the last write as far as it can be \
                restored (`restorable`). With a folder, also the originals that are retained next to its photos.",
        takes: &[FOLDER.optional()],
        lists: &[
            "/retained/batches",
            "/retained/unrecorded",
            "/retained/replaced",
            "/folders",
        ],
        at_once: 50,
        run: originals_list,
    },
    Operation {
        name: "originals_remove",
        class: Class::Withheld,
        about: REMOVING,
        takes: &[],
        lists: &[],
        at_once: 0,
        run: |_, _, _| withheld(REMOVING),
    },
    Operation {
        name: "settings_read",
        class: Class::Read,
        about: "The fields with their IDs, and the settings. With `list_file`, the lines of a keyword list file instead, \
                and what is wrong with them.",
        takes: &[Argument::new("list_file", Kind::Text, "A keyword list file, by its whole path.").optional()],
        lists: &["/lines", "/diagnostics"],
        at_once: 300,
        run: settings_read,
    },
    Operation {
        name: "settings_save",
        class: Class::Configure,
        about: "Saves the fields and the settings, all or nothing, as the Save button of the window's Settings does. \
                Give what settings_read answered, with your changes. FastTagger makes the checks of the window's \
                Settings. When another FastTagger saved since settings_read, nothing is saved (`conflict`). Then read \
                them again. What is staged stays as it was. Through the server, a keyword list file or a search \
                folder that is not in the settings yet must be in its folders. To turn off `keep_originals` is \
                refused (`not_for_agents`). The answer is what is in use now.",
        takes: &[Argument::new(
            "configured",
            Kind::Object(r#"{"type":"object","required":["fields","settings","revision"]}"#),
            "The fields, the settings and the revision, as settings_read has them.",
        )],
        lists: &[],
        at_once: 0,
        run: settings_save,
    },
    Operation {
        name: "suggestions_read",
        class: Class::Read,
        about: "The keywords that the window suggests while one is typed; with a photo, also the keywords in it.",
        takes: &[PHOTO.optional()],
        lists: &["/suggestions/known", "/keywords"],
        at_once: 300,
        run: suggestions_read,
    },
    Operation {
        name: "import_preview",
        class: Class::Read,
        about: "What a settings export of FastPhotoTagger holds, and what of it would be proposed for use (`choice`). \
                The keyword list files that it names are looked for next to it and in FastPhotoTagger's own folder.",
        takes: &[EXPORT],
        lists: &["/preview/entries"],
        at_once: 300,
        run: import_preview,
    },
    Operation {
        name: "import_review",
        class: Class::Read,
        about: "What using a settings export of FastPhotoTagger would change. Nothing is changed.",
        takes: &[EXPORT, CHOICE],
        lists: &["/lines"],
        at_once: 300,
        run: import_review,
    },
    Operation {
        name: "import_report",
        class: Class::Read,
        about: "The report of the last import, and where it came from.",
        takes: &[],
        lists: &[],
        at_once: 0,
        run: |agent, _, _| json(&agent.engine.import_report()?),
    },
    Operation {
        name: "import_apply",
        class: Class::Configure,
        about: "Imports a settings export of FastPhotoTagger, as Confirm and apply of the window's Import Settings \
                does. What is chosen is in use from now on, all or nothing, with its report (import_report). \
                import_review shows what it changes. When another FastTagger saved fields or settings in the \
                meantime, nothing is imported (`conflict`). The keyword list files are used where they are.",
        takes: &[EXPORT, CHOICE],
        lists: &[],
        at_once: 0,
        run: import_apply,
    },
    Operation {
        name: "search_index_status",
        class: Class::Read,
        about: "How many photos the search index has, and when it was last updated.",
        takes: &[],
        lists: &[],
        at_once: 0,
        run: |agent, _, _| json(&agent.engine.index_status()?),
    },
    Operation {
        name: "search_index_update",
        class: Class::Configure,
        about: "Updates the search index from the search folders of the settings, as Update Index of the window's \
                Search Metadata does. It reads new and changed photos and removes those that are gone. Without search \
                folders it is refused. It can take long. With a `progressToken` it tells how many photos it has read. \
                A cancel keeps what was read (`cancelled`), and the next update continues from there.",
        takes: &[],
        lists: &[],
        at_once: 0,
        run: search_index_update,
    },
    Operation {
        name: "search",
        class: Class::Read,
        about: "The photos of the search index that match, by what they held when the index was made.",
        takes: &[Argument::new(
            "search",
            Kind::Object(SEARCH),
            "What is searched for: terms of entries.",
        )],
        lists: &["/photos"],
        at_once: 500,
        run: search,
    },
    Operation {
        name: "searches_kept",
        class: Class::Read,
        about: "The searches that the user saved, and the recent ones.",
        takes: &[],
        lists: &["/recent", "/saved"],
        at_once: 100,
        run: |agent, _, _| json(&agent.engine.kept_searches()?),
    },
];

impl Operation {
    /// The arguments that it takes.
    pub fn arguments(&self) -> impl Iterator<Item = &Argument> {
        let page: &[Argument] = if self.lists.is_empty() { &[] } else { &PAGE };
        self.takes.iter().chain(page)
    }

    /// The operation as a tool of the server.
    fn tool(&self) -> Value {
        let mut properties = Map::new();
        for argument in self.arguments() {
            properties.insert(argument.name.to_string(), schema(argument));
        }
        let required: Vec<&str> = self.takes.iter().filter(|a| a.required).map(|a| a.name).collect();
        json!({
            "name": self.name,
            "description": self.about,
            "inputSchema": {
                "type": "object",
                "properties": properties,
                "required": required,
                "additionalProperties": false,
            },
            "annotations": {
                "readOnlyHint": matches!(self.class, Class::Read | Class::Withheld),
                "destructiveHint": matches!(self.class, Class::Correct | Class::Write | Class::Configure),
                "openWorldHint": false,
            },
        })
    }

    /// What was given to it, when it is what it takes.
    fn check(&self, given: Value) -> Result<Arguments> {
        let Some(given_to) = given.as_object() else {
            return Err(Error::invalid("the arguments are an object"));
        };
        if let Some(unknown) = given_to.keys().find(|key| !self.arguments().any(|a| a.name == **key)) {
            return Err(Error::invalid(format!("{} has no argument {unknown:?}", self.name)));
        }
        if let Some(missing) = self.takes.iter().find(|a| a.required && !given_to.contains_key(a.name)) {
            return Err(Error::invalid(format!(
                "{} needs the argument {:?}",
                self.name, missing.name
            )));
        }
        serde_json::from_value(given)
            .map_err(|e| Error::invalid(format!("the arguments of {} are not what it takes: {e}", self.name)))
    }
}

fn schema(argument: &Argument) -> Value {
    let mut schema = match argument.kind {
        Kind::Text => json!({ "type": "string" }),
        Kind::Number => json!({ "type": "integer", "minimum": 0 }),
        Kind::Texts => json!({ "type": "array", "items": { "type": "string" } }),
        Kind::Numbers => json!({ "type": "array", "items": { "type": "integer", "minimum": 0 } }),
        Kind::Object(text) => serde_json::from_str(text).unwrap_or_else(|_| json!({ "type": "object" })),
        Kind::Choice(words) => json!({ "type": "string", "enum": words }),
    };
    schema["description"] = argument.about.into();
    schema
}

/// What is said to an operation. Which of it an operation takes is in its list.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Arguments {
    folder: Option<PathBuf>,
    photo: Option<PathBuf>,
    photos: Vec<PathBuf>,
    field_id: String,
    text: String,
    tick: Vec<usize>,
    untick: Vec<usize>,
    options: Option<Options>,
    fingerprint: String,
    operation_id: String,
    operation_ids: Vec<String>,
    batch_id: String,
    transaction_id: String,
    resolution: Option<Resolution>,
    backup: Option<PathBuf>,
    find: String,
    list_file: Option<PathBuf>,
    search: Search,
    configured: Option<Configured>,
    export: PathBuf,
    choice: Option<ImportChoice>,
    offset: usize,
    limit: Option<usize>,
}

/// What an operation answered with.
#[derive(Debug)]
pub struct Said {
    pub value: Value,
    /// The lists that are not whole: which, from where, how many entries are there, and of how many.
    pub cut: Vec<Value>,
}

/// An engine for a caller without a window. It belongs to one thread.
pub struct Agent {
    engine: Engine,
    /// What may be reached. `None`: whatever the command names, which is what its user can reach anyway.
    reach: Option<Reach>,
    /// The store's version that the engine has the fields and settings of.
    seen: Option<i64>,
    /// Who asks: what it stages and saves is recorded as its.
    by: StagedBy,
}

/// The folders that a server was started with.
struct Reach {
    /// As they were named, and as the file system names them; in parts, without regard to case.
    written: Vec<Vec<String>>,
    /// As the file system names them.
    real: Vec<PathBuf>,
}

fn parts(path: &Path) -> Vec<String> {
    let parts = path.components();
    parts
        .map(|part| part.as_os_str().to_string_lossy().to_lowercase())
        .collect()
}

impl Reach {
    fn of(folders: &[PathBuf]) -> Result<Reach> {
        let mut reach = Reach {
            written: Vec::new(),
            real: Vec::new(),
        };
        for folder in folders {
            let found = folder.canonicalize().ok().filter(|found| found.is_dir());
            let real = found.ok_or_else(|| Error::invalid("This is not a folder.").at(folder))?;
            reach.written.extend([parts(&plain(folder)?), parts(&real)]);
            reach.real.push(real);
        }
        Ok(reach)
    }

    /// Whether a path that was named is in a folder as it is written. One that is not is not even looked
    /// for: on Windows that could be another computer.
    fn is_written(&self, path: &Path) -> bool {
        let path = parts(path);
        self.written.iter().any(|folder| path.starts_with(folder))
    }

    /// Whether what is there is in a folder, with links followed.
    fn holds(&self, path: &Path) -> bool {
        self.real.iter().any(|folder| is_inside(folder, path))
    }
}

fn json<T: Serialize>(value: &T) -> Result<Value> {
    serde_json::to_value(value).map_err(|e| Error::internal(format!("the answer cannot be written as JSON: {e}")))
}

/// The absolute path of what is named, without `..`: one photo has one name in the records.
fn plain(path: &Path) -> Result<PathBuf> {
    let failed = |e: std::io::Error| Error::io("This path cannot be used", path, &e);
    let absolute = std::path::absolute(path).map_err(failed)?;
    if !absolute.components().any(|part| part == Component::ParentDir) {
        return Ok(absolute);
    }
    // Where `..` leads, the file system alone knows: what is before it may be a link.
    match (absolute.parent(), absolute.file_name()) {
        (Some(folder), Some(name)) => Ok(folder.canonicalize().map_err(failed)?.join(name)),
        _ => absolute.canonicalize().map_err(failed),
    }
}

/// Whether `path` is `root` (canonical) or in it, with links followed. The last parts of `path`
/// need not exist yet. (A `ui-test` build keeps its window inside `--photo-root` with it too.)
pub fn is_inside(root: &Path, path: &Path) -> bool {
    let Ok(absolute) = std::path::absolute(path) else {
        return false;
    };
    let mut existing = absolute.as_path();
    loop {
        // A link that leads nowhere is not followed; what it names could be anywhere.
        if existing.symlink_metadata().is_ok() {
            return existing.canonicalize().is_ok_and(|real| real.starts_with(root));
        }
        // What does not exist yet must be named plainly: `..` is not resolved here.
        let (Some(Component::Normal(_)), Some(parent)) = (existing.components().next_back(), existing.parent()) else {
            return false;
        };
        existing = parent;
    }
}

impl Agent {
    /// Opens the store. `folders` are the folders that may be reached, with what is in them.
    pub fn open(data_dir: &Path, folders: Option<&[PathBuf]>, by: StagedBy) -> Result<Agent> {
        let reach = folders.map(Reach::of).transpose()?;
        let mut engine = Engine::open(data_dir)?;
        // Portable use: the settings file next to the program is read and written as the window does it,
        // so that a save here is not undone by the file at the window's next start.
        let program = std::env::current_exe().ok();
        if let Some(file) = program.and_then(|program| portable::file_beside(&program)) {
            crate::worker::settings_at_start(&mut engine, &file);
        }
        let mut agent = Agent {
            engine,
            reach,
            seen: None,
            by: StagedBy::default(),
        };
        agent.asked_by(by);
        Ok(agent)
    }

    /// Who asks from now on.
    fn asked_by(&mut self, by: StagedBy) {
        self.engine.set_staged_by(by.clone());
        self.by = by;
    }

    /// Where saved fields and settings come from, as the store records it (SPEC.md §3.10).
    fn provenance(&self) -> String {
        match &self.by {
            StagedBy::Window => "user".to_string(),
            StagedBy::CommandLine => "command_line".to_string(),
            StagedBy::Agent(name) if name.is_empty() => "agent".to_string(),
            StagedBy::Agent(name) => format!("agent:{name}"),
        }
    }

    /// Asks for an operation. `watch` ends a long reading or a write between photos, and hears how far a
    /// long reading has come. A long list is in the answer as far as the caller's limit goes; without one,
    /// to its end for `all`, and else as far as the operation says.
    fn ask(&mut self, operation: &Operation, given: Value, watch: &Watch, all: bool) -> Result<Said> {
        // Whatever it is given, it is refused for what it is.
        if operation.class == Class::Withheld {
            let value = (operation.run)(self, &Arguments::default(), watch)?;
            return Ok(Said { value, cut: Vec::new() });
        }
        let given = operation.check(given)?;
        // Fields and settings that the window saved meanwhile are in use from now on.
        let version = self.engine.store().data_version()?;
        if self.seen != Some(version) {
            self.engine.refresh_configuration()?;
            self.seen = Some(version);
        }
        let mut value = (operation.run)(self, &given, watch)?;
        let limit = given.limit.unwrap_or(if all { usize::MAX } else { operation.at_once });
        let cut = operation.lists.iter().filter_map(|list| {
            let entries = value.pointer_mut(list)?.as_array_mut()?;
            let of = entries.len();
            let start = given.offset.min(of);
            let end = start.saturating_add(limit).min(of);
            if (start, end) == (0, of) {
                return None;
            }
            entries.truncate(end);
            entries.drain(..start);
            Some(json!({ "list": list, "offset": start, "entries": end - start, "of": of }))
        });
        let cut = cut.collect();
        Ok(Said { value, cut })
    }

    /// Asks as a command does: everything is in the answer unless a limit is named.
    pub fn command(&mut self, operation: &Operation, given: Value) -> Result<Said> {
        let stop = AtomicBool::new(false);
        self.ask(
            operation,
            given,
            &Watch {
                stop: &stop,
                tell: &|_, _| {},
            },
            true,
        )
    }

    /// Whether something of FastTagger's records may be reached.
    fn holds(&self, path: &Path) -> bool {
        self.reach.as_ref().is_none_or(|reach| reach.holds(path))
    }

    /// The path of something that is named and may be reached.
    fn reach(&self, path: &Path) -> Result<PathBuf> {
        let Some(reach) = &self.reach else {
            return plain(path);
        };
        if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
            return Err(Error::invalid("Name it by its whole path, without \"..\".").at(path));
        }
        let found = plain(path)?;
        if !reach.is_written(&found) || !reach.holds(&found) {
            return Err(outside().at(path));
        }
        Ok(found)
    }

    /// The path of a photo that may be reached. One that is gone is told by the core.
    fn photo(&self, path: &Path) -> Result<PathBuf> {
        let found = self.reach(path)?;
        let name = found.file_name().unwrap_or_default().to_string_lossy();
        // A pipe or another special file would be waited for, whatever its name.
        if !thumbs::is_photo_name(&name) || std::fs::metadata(&found).is_ok_and(|of| !of.is_file()) {
            return Err(Error::invalid("This is not a photo.").at(path));
        }
        Ok(found)
    }

    /// The photos of a request, each once.
    fn photos(&self, named: &[PathBuf]) -> Result<Vec<PathBuf>> {
        if named.is_empty() {
            return Err(Error::invalid("No photo is named."));
        }
        let mut photos = Vec::with_capacity(named.len());
        let mut seen = std::collections::HashSet::new();
        for path in named {
            let photo = self.photo(path)?;
            if seen.insert(photo.clone()) {
                photos.push(photo);
            }
        }
        Ok(photos)
    }

    /// The pending changes of the photos that may be reached.
    fn pending(&self) -> Result<Vec<StagedOperation>> {
        let mut pending = self.engine.pending()?;
        pending.retain(|op| self.holds(Path::new(&op.path)));
        Ok(pending)
    }

    /// Refuses settings that name a keyword list file or a search folder that may not be reached and that
    /// the settings in use do not have: those that they have, a person named. The files of a list are read
    /// wherever they are, and a search folder is walked for the index.
    fn may_use(&self, settings: &Settings) -> Result<()> {
        if self.reach.is_none() {
            return Ok(());
        }
        let now = self.engine.settings();
        let lists = settings.keyword_files.iter().map(|file| &file.path);
        let new_lists = lists.filter(|path| now.keyword_files.iter().all(|file| file.path != **path));
        let new_folders = settings
            .repositories
            .iter()
            .filter(|path| !now.repositories.contains(path));
        for path in new_lists.chain(new_folders) {
            self.reach(Path::new(path))?;
        }
        Ok(())
    }

    /// Refuses IDs of pending changes of photos that may not be reached.
    fn may_name(&self, operation_ids: &[String]) -> Result<()> {
        for op in self.engine.pending()? {
            if operation_ids.contains(&op.id) && !self.holds(Path::new(&op.path)) {
                // Where that photo is, is nothing that the caller gave.
                return Err(outside());
            }
        }
        Ok(())
    }
}

fn outside() -> Error {
    Error::from(Refusal::new(
        RefusalCode::OutsideFolders,
        "This is in none of the folders that FastTagger's server was started with.",
    ))
}

fn needed(path: &Option<PathBuf>) -> Result<&Path> {
    path.as_deref().ok_or_else(|| Error::invalid("a path is missing"))
}

fn folder_list(agent: &mut Agent, given: &Arguments, _: &Watch) -> Result<Value> {
    json(&thumbs::list_folder(&agent.reach(needed(&given.folder)?)?)?)
}

fn photos_read(agent: &mut Agent, given: &Arguments, watch: &Watch) -> Result<Value> {
    let photos = agent.photos(&given.photos)?;
    let stopped = || watch.stopped();
    let view = agent
        .engine
        .view_selection(&photos, &stopped, &mut watch.photos(photos.len()))?;
    json(&view)
}

fn photo_metadata(agent: &mut Agent, given: &Arguments, _: &Watch) -> Result<Value> {
    json(&agent.engine.all_metadata(&agent.photo(needed(&given.photo)?)?)?)
}

fn stage(agent: &mut Agent, given: &Arguments, _: &Watch) -> Result<Value> {
    agent.engine.only_keywords(&given.field_id)?;
    json(&agent.engine.stage(&StageRequest {
        files: agent.photos(&given.photos)?,
        field_id: given.field_id.clone(),
        text: given.text.clone(),
    })?)
}

fn lists_read(agent: &mut Agent, given: &Arguments, _: &Watch) -> Result<Value> {
    let (lists, files) = (agent.engine.library(), agent.engine.keyword_files());
    let library = &lists.library;
    let query = given.find.trim().to_lowercase();
    if query.is_empty() {
        return Ok(json!({ "library": json(library.as_ref())?, "state": lists.state, "files": files }));
    }
    let found = library
        .in_order()
        .into_iter()
        .filter(|node| library.contains(*node, &query));
    let found = found.map(|node| {
        let names: Vec<&str> = library
            .chain(node)
            .iter()
            .map(|n| library.nodes[*n].text.as_str())
            .collect();
        let entry = &library.nodes[node];
        json!({
            "node": node, "kind": entry.kind, "names": names, "synonyms": entry.synonyms,
            "can_choose": library.can_choose(node),
        })
    });
    let found: Vec<Value> = found.collect();
    Ok(json!({ "found": found, "fingerprint": library.fingerprint, "state": lists.state, "files": files }))
}

fn lists_choose(agent: &mut Agent, given: &Arguments, watch: &Watch) -> Result<Value> {
    let engine = &agent.engine;
    engine.only_keywords(&given.field_id)?;
    let photos = agent.photos(&given.photos)?;
    let stopped = || watch.stopped();
    // Nobody waits for the answer any more, and nothing was staged.
    let Some(view) = engine.view_selection(&photos, &stopped, &mut watch.photos(photos.len()))? else {
        return Ok(Value::Null);
    };
    let field = view.fields.iter().find(|field| field.field_id == given.field_id);
    let field = field.ok_or_else(|| Error::invalid("there is no such field"))?;
    let lists = engine.library();
    let library = &lists.library;
    let options = given.options.unwrap_or(engine.settings().chooser);
    let mut chooser = Chooser::open(library, &field.common, field.hierarchical, options);
    let ticks = given.tick.iter().map(|node| (*node, true));
    for (node, ticked) in ticks.chain(given.untick.iter().map(|node| (*node, false))) {
        // With other lists these numbers are other keywords: that is the conflict that staging tells.
        if library.fingerprint != given.fingerprint {
            break;
        }
        if !library.can_choose(node) {
            return Err(Error::invalid(format!(
                "The lists have no keyword {node} that can be chosen."
            )));
        }
        if chooser.checked[node] != ticked {
            chooser.toggle(library, node);
        }
    }
    let actions = chooser.actions(library, &field.common, field.mixed);
    json(&engine.stage_actions(&photos, &given.field_id, &actions, &given.fingerprint)?)
}

fn pending_list(agent: &mut Agent, _: &Arguments, _: &Watch) -> Result<Value> {
    json(&agent.pending()?)
}

fn pending_edit(agent: &mut Agent, given: &Arguments, _: &Watch) -> Result<Value> {
    agent.may_name(std::slice::from_ref(&given.operation_id))?;
    if let Some(op) = agent.pending()?.iter().find(|op| op.id == given.operation_id) {
        agent.engine.only_keywords(&op.field_id)?;
    }
    json(&agent.engine.replace_pending(&given.operation_id, &given.text)?)
}

fn pending_delete(agent: &mut Agent, given: &Arguments, _: &Watch) -> Result<Value> {
    agent.may_name(&given.operation_ids)?;
    json(&agent.engine.discard(&given.operation_ids)?)
}

fn review(agent: &mut Agent, _: &Arguments, _: &Watch) -> Result<Value> {
    let which = |path: &str| agent.holds(Path::new(path));
    let review = agent.engine.review_of(&which)?;
    Ok(json!({ "review": json(&review)?, "space": agent.engine.space_estimate_of(&which)? }))
}

/// A write's or a restore's stop is looked at before each photo begins: the photos in flight are
/// finished, and the answer says what was not begun.
fn write(agent: &mut Agent, _: &Arguments, watch: &Watch) -> Result<Value> {
    let which = |path: &str| agent.holds(Path::new(path));
    json(&agent.engine.write_of(&which, watch.stop, &mut |_, _| {})?)
}

fn restore_last(agent: &mut Agent, given: &Arguments, _: &Watch) -> Result<Value> {
    json(&agent.engine.restore_last_write(&agent.photo(needed(&given.photo)?)?)?)
}

fn restore_batch(agent: &mut Agent, given: &Arguments, watch: &Watch) -> Result<Value> {
    let which = |path: &str| agent.holds(Path::new(path));
    // The window offers the last write alone, and the caller names the one that it saw: a write that came
    // after its look is not restored in its place.
    let last = agent.engine.restorable_batch_of(&which)?;
    if last.as_ref().is_none_or(|last| last.batch_id != given.batch_id) {
        return Err(Error::new(
            ErrorKind::Conflict,
            "This is not the last write, or nothing of it is left to restore here. originals_list names the one that \
             can be restored. Nothing was restored.",
        ));
    }
    json(
        &agent
            .engine
            .restore_batch_of(&given.batch_id, &which, watch.stop, &mut |_, _| {})?,
    )
}

fn recovery_list(agent: &mut Agent, given: &Arguments, _: &Watch) -> Result<Value> {
    let mut items = agent.engine.recovery_items()?;
    items.retain(|item| agent.holds(Path::new(&item.path)));
    let inventory = match &given.folder {
        Some(folder) => Some(agent.engine.inventory(&agent.reach(folder)?)?),
        None => None,
    };
    Ok(json!({ "items": items, "inventory": inventory }))
}

fn recovery_resolve(agent: &mut Agent, given: &Arguments, _: &Watch) -> Result<Value> {
    let resolution = given
        .resolution
        .ok_or_else(|| Error::invalid("the resolution is missing"))?;
    // Only what waits in the Recovery view, and of a photo that may be reached.
    let items = agent.engine.recovery_items()?;
    let Some(item) = items.iter().find(|item| item.transaction_id == given.transaction_id) else {
        return Err(Error::invalid(
            "No interrupted write waits for a decision under this ID (recovery_list has those that do).",
        ));
    };
    if !agent.holds(Path::new(&item.path)) {
        return Err(outside());
    }
    json(&agent.engine.resolve(&given.transaction_id, resolution)?)
}

fn recovery_put_back(agent: &mut Agent, given: &Arguments, _: &Watch) -> Result<Value> {
    // Where the photo belongs comes from the copy's own name: it is next to the copy.
    agent.engine.recover_api_backup(&agent.reach(needed(&given.backup)?)?)?;
    Ok(json!({}))
}

fn recovery_clean(agent: &mut Agent, given: &Arguments, _: &Watch) -> Result<Value> {
    let removed = agent.engine.clean_staging(&agent.reach(needed(&given.folder)?)?)?;
    Ok(json!({ "removed": removed }))
}

fn originals_list(agent: &mut Agent, given: &Arguments, _: &Watch) -> Result<Value> {
    let mut folders = agent.engine.retained_folders(&[])?;
    folders.retain(|found| agent.holds(Path::new(&found.folder)));
    let retained = match &given.folder {
        Some(folder) => Some(agent.engine.retained(&agent.reach(folder)?)?),
        None => None,
    };
    let restorable = agent.engine.restorable_batch_of(&|path| agent.holds(Path::new(path)))?;
    Ok(json!({ "retained": retained, "folders": folders, "restorable": restorable }))
}

fn settings_read(agent: &mut Agent, given: &Arguments, _: &Watch) -> Result<Value> {
    let Some(file) = &given.list_file else {
        return json(&agent.engine.configured());
    };
    // The files of the settings are read as lists anyway; another one is a file like any other.
    let known = agent
        .engine
        .keyword_files()
        .iter()
        .any(|list| Path::new(&list.path) == file);
    let file = if known { file.clone() } else { agent.reach(file)? };
    json(&engine::read_keyword_file(&file)?)
}

fn suggestions_read(agent: &mut Agent, given: &Arguments, _: &Watch) -> Result<Value> {
    let keywords = match &given.photo {
        Some(photo) => Some(agent.engine.keywords_in(&agent.photo(photo)?)?),
        None => None,
    };
    Ok(json!({ "suggestions": agent.engine.suggestions()?, "keywords": keywords }))
}

/// Saves fields and settings as the Settings page does (`worker::save_configuration`): the core's checks,
/// all or nothing, and nothing when they were saved by another since they were read.
fn settings_save(agent: &mut Agent, given: &Arguments, _: &Watch) -> Result<Value> {
    let edited = given
        .configured
        .clone()
        .ok_or_else(|| Error::invalid("the fields and settings are missing"))?;
    agent.may_use(&edited.settings)?;
    // With the setting off, every later write removes its copy of the original: a removal that an
    // agent may not make (SPEC.md §16). A person turns it off; an agent may turn it on.
    if agent.engine.settings().keep_originals && !edited.settings.keep_originals {
        return withheld(NOT_KEEPING);
    }
    let provenance = agent.provenance();
    agent.engine.save_configured(edited, &provenance)?;
    json(&agent.engine.configured())
}

/// A settings export, read as the window's Import Settings reads it: FastPhotoTagger's own folder is where
/// it looks for the lists that the export names without one.
fn import_of(agent: &Agent, given: &Arguments) -> Result<(ImportPreview, ImportChoice)> {
    let preview = import::preview(&agent.reach(&given.export)?, import::fpt_folder().as_deref())?;
    let choice = given.choice.clone().unwrap_or_else(|| preview.suggested());
    Ok((preview, choice))
}

fn import_preview(agent: &mut Agent, given: &Arguments, _: &Watch) -> Result<Value> {
    let (preview, choice) = import_of(agent, given)?;
    Ok(json!({ "preview": preview, "choice": choice }))
}

fn import_review(agent: &mut Agent, given: &Arguments, _: &Watch) -> Result<Value> {
    let (preview, choice) = import_of(agent, given)?;
    json(&import::changes(&agent.engine, &preview, &choice)?)
}

/// Confirm and apply of Import Settings: the same function, in the same transaction with its report.
fn import_apply(agent: &mut Agent, given: &Arguments, _: &Watch) -> Result<Value> {
    let (preview, choice) = import_of(agent, given)?;
    json(&import::apply(&mut agent.engine, &preview, &choice)?)
}

/// Update Index, here on the caller's thread: it tells how many photos it has read, of those found so far.
fn search_index_update(agent: &mut Agent, _: &Arguments, watch: &Watch) -> Result<Value> {
    let mut told = 0;
    let mut tell = |at: &UpdateProgress| {
        if at.read > told {
            told = at.read;
            (watch.tell)(at.read as u64, at.found as u64);
        }
    };
    json(&agent.engine.update_index(watch.stop, &mut tell)?)
}

fn search(agent: &mut Agent, given: &Arguments, _: &Watch) -> Result<Value> {
    let mut found = agent.engine.find(&given.search)?;
    found.photos.retain(|photo| agent.holds(Path::new(photo)));
    json(&found)
}

/// The longest name of an agent that is kept.
const LONGEST_NAME: usize = 60;

/// Who stages through the server: the program that connected, by the name that it gives itself. Signs
/// that could make the name look like something else in the window's row are left out.
fn known_as(client: &str) -> StagedBy {
    let plain = |c: &char| c.is_alphanumeric() || " -_.:/@+".contains(*c);
    let name: String = client.chars().filter(plain).take(LONGEST_NAME).collect();
    StagedBy::Agent(name.trim().to_string())
}

fn instructions(folders: &[PathBuf]) -> String {
    let folders: Vec<String> = folders.iter().map(|folder| format!("- {}", folder.display())).collect();
    format!(
        "FastTagger tags photos (JPEG, PNG and HEIC) with keywords. You may name photos and folders in these folders, \
         by their whole paths:\n{}\n\n`stage` and `lists_choose` record what shall be changed and change no photo. \
         What they stage waits in Pending Changes of FastTagger's window, named as yours. `write` writes what is \
         pending in these folders, as the window's Write button does. This includes what a person staged there, so \
         call `pending_list` or `review` first. `restore_last` and `restore_batch` restore photos from the originals \
         that writes retained. The `recovery_` tools make the decisions of the window's Recovery view. \
         `settings_save` saves the fields and settings that `settings_read` gave, with your changes. `import_apply` \
         imports a settings export of FastPhotoTagger (call `import_preview` and `import_review` first). \
         `search_index_update` updates the search index. Tell the user what you staged, wrote, restored, decided, \
         saved, imported or updated. Removing retained originals is refused to you: a person does it in the window. \
         A refused call answers with JSON: `kind`, `message`, and `refusal` with a code where a check refused it. No \
         argument overrides a refusal. A photo that is left out of a report has its reason there. A second part of an \
         answer, `cut`, names the lists that are not whole. `offset` and `limit` give the rest. A reading of many \
         photos (`photos_read`, `lists_choose`) and `search_index_update` tell how far they have come if your request \
         has a `progressToken`. You can cancel them.",
        folders.join("\n")
    )
}

/// Serves agents over the standard input and output until the input ends. An error says why the server
/// cannot go on.
pub fn serve(data_dir: &Path, folders: &[PathBuf]) -> Result<()> {
    let mut agent = Agent::open(data_dir, Some(folders), known_as(""))?;
    let folders = folders.iter().map(|folder| plain(folder)).collect::<Result<Vec<_>>>()?;
    let server = Server {
        name: "fasttagger",
        instructions: instructions(&folders),
        tools: OPERATIONS.iter().map(Operation::tool).collect(),
    };
    let mut call = |called: Called| -> mcp::Answer {
        let failed = |e: Error| json!(e).to_string();
        let operation = OPERATIONS.iter().find(|operation| operation.name == called.tool);
        let operation = operation.ok_or_else(|| failed(Error::invalid("there is no such tool")))?;
        agent.asked_by(known_as(called.client));
        let watch = Watch {
            stop: called.stop,
            tell: called.progress,
        };
        let said = agent.ask(operation, called.arguments, &watch, false).map_err(failed)?;
        // A reading that was given up has no answer, and it staged nothing.
        if said.value.is_null() && called.stop.load(Ordering::SeqCst) {
            return Ok(Vec::new());
        }
        let mut contents = vec![Content::Json(said.value)];
        if !said.cut.is_empty() {
            contents.push(Content::Json(json!({ "cut": said.cut })));
        }
        Ok(contents)
    };
    mcp::lines(&server, std::io::stdin(), &mut std::io::stdout(), &mut call)
        .map_err(|e| Error::internal(format!("the server cannot answer: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_operation_has_a_name_of_its_own_and_a_schema_that_is_json() {
        for (place, operation) in OPERATIONS.iter().enumerate() {
            assert!(OPERATIONS[..place].iter().all(|other| other.name != operation.name));
            let tool = operation.tool();
            assert_eq!(tool["inputSchema"]["additionalProperties"], false);
            for argument in operation.arguments() {
                if let Kind::Object(text) = argument.kind {
                    assert!(serde_json::from_str::<Value>(text).is_ok(), "{}", argument.name);
                }
                // Every argument that is announced is one that is read.
                let empty = match argument.kind {
                    Kind::Text => json!(""),
                    Kind::Number => json!(0),
                    Kind::Texts | Kind::Numbers => json!([]),
                    Kind::Choice(words) => {
                        // Each word is one that is read.
                        for word in &words[1..] {
                            let given = json!({ argument.name: word });
                            assert!(serde_json::from_value::<Arguments>(given).is_ok(), "{word}");
                        }
                        json!(words[0])
                    }
                    Kind::Object(_) => continue,
                };
                let mut given = Map::new();
                given.insert(argument.name.to_string(), empty);
                assert!(
                    serde_json::from_value::<Arguments>(given.into()).is_ok(),
                    "{}",
                    argument.name
                );
            }
        }
    }

    /// What an agent may change is set by SPEC.md §16: these are all the operations that change
    /// something (`repository.rs` looks at what they call).
    #[test]
    fn what_changes_something_is_what_an_agent_is_allowed() {
        let of = |class: Class| -> Vec<&str> {
            let of_class = OPERATIONS.iter().filter(|operation| operation.class == class);
            of_class.map(|operation| operation.name).collect()
        };
        assert_eq!(of(Class::Stage), ["stage", "lists_choose"]);
        assert_eq!(of(Class::Correct), ["pending_edit", "pending_delete"]);
        assert_eq!(
            of(Class::Write),
            [
                "write",
                "restore_last",
                "restore_batch",
                "recovery_resolve",
                "recovery_put_back",
                "recovery_clean"
            ]
        );
        assert_eq!(
            of(Class::Configure),
            ["settings_save", "import_apply", "search_index_update"]
        );
        let withheld = ["originals_remove"];
        assert_eq!(of(Class::Withheld), withheld);
        assert_eq!(of(Class::Read).len(), OPERATIONS.len() - 14);
        // What an agent's program is told of them.
        let hint = |name: &str, hint: &str| {
            let operation = OPERATIONS.iter().find(|operation| operation.name == name).unwrap();
            operation.tool()["annotations"][hint].clone()
        };
        assert_eq!(hint("photos_read", "readOnlyHint"), true);
        assert_eq!(hint("stage", "readOnlyHint"), false);
        assert_eq!(hint("stage", "destructiveHint"), false);
        assert_eq!(hint("pending_delete", "destructiveHint"), true);
        assert_eq!(hint("write", "destructiveHint"), true);
        assert_eq!(hint("recovery_clean", "readOnlyHint"), false);
        assert_eq!(hint("settings_save", "readOnlyHint"), false);
        assert_eq!(hint("search_index_update", "destructiveHint"), true);
        // Each that is withheld is refused by its code and says why, whatever it is given.
        let dir = tempfile::tempdir().unwrap();
        let mut agent = Agent::open(dir.path(), None, StagedBy::CommandLine).unwrap();
        for name in withheld {
            let operation = OPERATIONS.iter().find(|operation| operation.name == name).unwrap();
            assert_eq!(hint(name, "readOnlyHint"), true);
            assert!(operation.about.starts_with("Refused to agents"), "{name}");
            for given in [json!({}), json!({ "backup_ids": ["x"], "force": true })] {
                let Err(refused) = agent.command(operation, given) else {
                    unreachable!("{name} is refused")
                };
                assert_eq!(refused.refusal, Some(RefusalCode::NotForAgents), "{name}");
                assert_eq!(refused.message, operation.about, "{name}");
            }
        }
    }

    /// A write that the agent's program cancelled before it began writes no photo, says which it did not
    /// begin, and leaves their changes pending.
    #[test]
    fn a_stopped_write_begins_no_photo_and_says_which() {
        let dir = tempfile::tempdir().unwrap();
        let photo = dir.path().join("a.jpg");
        let spec = fasttagger_core::synth::JpegSpec::default();
        std::fs::write(&photo, fasttagger_core::synth::jpeg(&spec).unwrap()).unwrap();
        let before = std::fs::read(&photo).unwrap();
        let mut agent = Agent::open(&dir.path().join("state"), None, StagedBy::CommandLine).unwrap();
        let named = |name: &str| OPERATIONS.iter().find(|operation| operation.name == name).unwrap();
        let staged = json!({ "photos": [photo], "field_id": "keywords", "text": "lake" });
        agent.command(named("stage"), staged).unwrap();
        let stop = AtomicBool::new(true);
        let watch = Watch {
            stop: &stop,
            tell: &|_, _| {},
        };
        let stopped = agent.ask(named("write"), json!({}), &watch, true).unwrap();
        assert_eq!(stopped.value["files"], json!([]));
        assert_eq!(stopped.value["not_started"], json!([photo]));
        assert_eq!(std::fs::read(&photo).unwrap(), before);
        let written = agent.command(named("write"), json!({})).unwrap();
        assert_eq!(written.value["files"][0][1]["outcome"], "committed");
    }

    /// An update of the index that the agent's program cancelled before it began reads no photo, says that
    /// it was cancelled, and the next update goes on.
    #[test]
    fn a_stopped_index_update_reads_no_photo_and_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let photos = dir.path().join("photos");
        std::fs::create_dir(&photos).unwrap();
        let spec = fasttagger_core::synth::JpegSpec::default();
        std::fs::write(photos.join("a.jpg"), fasttagger_core::synth::jpeg(&spec).unwrap()).unwrap();
        let mut agent = Agent::open(&dir.path().join("state"), None, StagedBy::CommandLine).unwrap();
        let named = |name: &str| OPERATIONS.iter().find(|operation| operation.name == name).unwrap();
        let mut configured = agent.command(named("settings_read"), json!({})).unwrap().value;
        configured["settings"]["repositories"] = json!([photos]);
        agent
            .command(named("settings_save"), json!({ "configured": configured }))
            .unwrap();
        let stop = AtomicBool::new(true);
        let watch = Watch {
            stop: &stop,
            tell: &|_, _| {},
        };
        let stopped = agent
            .ask(named("search_index_update"), json!({}), &watch, true)
            .unwrap();
        assert_eq!(
            (&stopped.value["cancelled"], &stopped.value["read"]),
            (&json!(true), &json!(0))
        );
        let updated = agent.command(named("search_index_update"), json!({})).unwrap();
        assert_eq!(
            (&updated.value["cancelled"], &updated.value["photos"]),
            (&json!(false), &json!(1))
        );
    }

    #[test]
    fn a_name_that_an_agent_gives_itself_is_bounded() {
        let StagedBy::Agent(name) = known_as(&format!(" a\u{7}\n{}", "x".repeat(500))) else {
            unreachable!("an agent")
        };
        assert!(name.starts_with("ax") && name.chars().count() <= LONGEST_NAME, "{name}");
        assert_eq!(known_as(""), StagedBy::Agent(String::new()));
        let turned = known_as("claude-code) in the window\u{202e}");
        assert_eq!(turned, StagedBy::Agent("claude-code in the window".to_string()));
    }

    #[test]
    fn a_path_that_is_not_written_inside_a_folder_is_not_looked_for() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("photos");
        std::fs::create_dir(&folder).unwrap();
        let reach = Reach::of(std::slice::from_ref(&folder)).unwrap();
        for inside in [folder.clone(), folder.join("a.jpg"), folder.join("sub").join("a.jpg")] {
            assert!(reach.is_written(&inside), "{}", inside.display());
        }
        let upper = folder.with_file_name("PHOTOS").join("a.jpg");
        assert!(reach.is_written(&upper) && !reach.holds(dir.path()));
        for outside in [
            dir.path().to_path_buf(),
            dir.path().join("photos2"),
            dir.path().join("private").join("a.jpg"),
            PathBuf::from(r"\\another\computer\a.jpg"),
        ] {
            assert!(!reach.is_written(&outside), "{}", outside.display());
        }
        assert!(Reach::of(&[folder.join("missing")]).is_err());
    }
}
