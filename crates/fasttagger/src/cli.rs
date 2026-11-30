//! The command line of the `fasttagger` binary: the window, the self-test, and what is asked without a
//! window ([`crate::agent`]): commands with JSON output and the MCP server (SPEC.md §16).

use crate::agent::{Class, Kind, OPERATIONS, Operation};
use serde_json::{Map, Value};
use std::ffi::OsString;
use std::path::PathBuf;

/// The options of a `ui-test` build alone (SPEC.md §12.4).
#[cfg(feature = "ui-test")]
pub const UI_TEST_USAGE: &str = "\
Options of this test build:
  --photo-root DIR   Open folders and keep state inside DIR only, a folder of disposable photos.
                     With FASTTAGGER_WINDOW_MCP_PORT set, the window has an MCP server at that port
                     of 127.0.0.1, and this and --data-dir are required.
  --headless         Run the window without a display and without native dialogs. --photo-root and
                     --data-dir are required here too.";

pub const USAGE: &str = "\
Usage: fasttagger [OPTIONS] [FOLDER]
       fasttagger mcp --folder DIR... [--data-dir DIR]
       fasttagger COMMAND [--data-dir DIR] [OPTIONS OF THE COMMAND]

Opens the FastTagger window, on FOLDER when one is given.

Options:
  --selftest         Check the local state and one write on a generated picture, print the result
                     and exit. It never touches a photo. The exit status is 0 only when every check
                     passed.
  --json             With --selftest: print the result as JSON.
  --report FILE      With --selftest: also write the JSON result to FILE.
  --data-dir DIR     Keep FastTagger's state in DIR instead of the user's application data folder.
  --version          Print the version and exit.
  --help             Print this text and exit.";

pub const SERVER_USAGE: &str = "\
Usage: fasttagger mcp --folder DIR... [--data-dir DIR]

A server for an agent (MCP, over the standard input and output). It reads photos and stages keywords
for them. It writes what is pending, restores photos and makes the decisions of the Recovery view, as
a person does in the window. It also saves the fields and settings, imports a settings export of
FastPhotoTagger and updates the search index. It works in the folders of --folder alone. Removing
retained originals is refused. It ends when its input ends.

  --folder DIR...    The folders that the agent may name, with the folders in them. No others.
  --data-dir DIR     FastTagger's state, as for the window.";

/// The commands that can be given instead of a folder.
pub fn commands() -> String {
    let mut text = String::from(
        "Commands (each prints JSON, and `fasttagger COMMAND --help` says what it takes; a folder of the same\n\
         name is opened as ./NAME):\n",
    );
    for operation in OPERATIONS {
        let first = operation.about.split_inclusive(". ").next().unwrap_or_default().trim();
        text.push_str(&format!("  {:<21} {first}\n", command(operation)));
    }
    text.trim_end().to_string()
}

fn command(operation: &Operation) -> String {
    operation.name.replace('_', " ")
}

fn option(name: &str) -> String {
    format!("--{}", name.replace('_', "-"))
}

fn usage(operation: &Operation) -> String {
    let mut line = format!("Usage: fasttagger {} [--data-dir DIR]", command(operation));
    let mut text = String::new();
    for argument in operation.arguments() {
        let value = match argument.kind {
            Kind::Text => "TEXT".to_string(),
            Kind::Number => "N".to_string(),
            Kind::Texts => "TEXT...".to_string(),
            Kind::Numbers => "N...".to_string(),
            Kind::Object(_) => "JSON".to_string(),
            Kind::Choice(words) => words.join("|"),
        };
        let named = format!("{} {value}", option(argument.name));
        line.push_str(&if argument.required {
            format!(" {named}")
        } else {
            format!(" [{named}]")
        });
        text.push_str(&format!("\n  {named}\n      {}", argument.about));
    }
    format!("{line}\n\n{}\n{text}", operation.about).trim_end().to_string()
}

/// What is asked for without a window.
pub enum Asked {
    Help(String),
    /// The server, with the folders that an agent may name.
    Serve {
        folders: Vec<PathBuf>,
        data_dir: Option<PathBuf>,
    },
    Operation {
        operation: &'static Operation,
        given: Value,
        data_dir: Option<PathBuf>,
    },
}

/// Parses the arguments after the program name when they begin with a command; `None` when they do not.
/// The error is a message for the user.
pub fn asked(args: &[OsString]) -> Option<Result<Asked, String>> {
    let words: Vec<&str> = args.iter().map_while(|arg| arg.to_str()).collect();
    if words.first() == Some(&"mcp") {
        return Some(serve(&args[1..]));
    }
    let matching = OPERATIONS.iter().filter_map(|operation| {
        let name: Vec<&str> = operation.name.split('_').collect();
        words.starts_with(&name).then_some((name.len(), operation))
    });
    let (count, operation) = matching.max_by_key(|(count, _)| *count)?;
    Some(ask(operation, &args[count..]))
}

fn serve(args: &[OsString]) -> Result<Asked, String> {
    let given = options(args, &|name| match name {
        "--folder" => Some(true),
        "--data-dir" => Some(false),
        _ => None,
    })?;
    let Some(mut given) = given else {
        return Ok(Asked::Help(SERVER_USAGE.to_string()));
    };
    let folders: Vec<PathBuf> = given.take("--folder").into_iter().map(PathBuf::from).collect();
    if folders.is_empty() {
        return Err("mcp needs --folder: the folders that an agent may name".to_string());
    }
    Ok(Asked::Serve {
        folders,
        data_dir: given.take("--data-dir").pop().map(PathBuf::from),
    })
}

fn ask(operation: &'static Operation, args: &[OsString]) -> Result<Asked, String> {
    let argument = |name: &str| operation.arguments().find(|argument| option(argument.name) == name);
    // What is refused is refused for what it is, whatever options follow it.
    let withheld = operation.class == Class::Withheld;
    let given = options(args, &|name| match (name, argument(name)) {
        ("--data-dir", _) => Some(false),
        (_, Some(argument)) => Some(matches!(argument.kind, Kind::Texts | Kind::Numbers)),
        _ if withheld => Some(true),
        _ => None,
    })?;
    let Some(mut given) = given else {
        return Ok(Asked::Help(usage(operation)));
    };
    let data_dir = given.take("--data-dir").pop().map(PathBuf::from);
    let mut values = Map::new();
    for argument in operation.arguments() {
        let name = option(argument.name);
        if !given.has(&name) {
            if argument.required {
                return Err(format!("{} needs {name}", command(operation)));
            }
            continue;
        }
        let mut texts = Vec::new();
        for value in given.take(&name) {
            texts.push(
                value
                    .into_string()
                    .map_err(|_| format!("{name} has a value that is not Unicode"))?,
            );
        }
        let number = |text: &String| text.parse::<usize>().map_err(|_| format!("{name} takes a number"));
        let value = match argument.kind {
            Kind::Texts => Value::from(texts),
            Kind::Numbers => Value::from(texts.iter().map(number).collect::<Result<Vec<_>, _>>()?),
            Kind::Number => Value::from(texts.iter().map(number).next().transpose()?.unwrap_or_default()),
            Kind::Text | Kind::Choice(_) => Value::from(texts.pop().unwrap_or_default()),
            Kind::Object(_) => {
                serde_json::from_str(&texts.pop().unwrap_or_default()).map_err(|e| format!("{name} takes JSON: {e}"))?
            }
        };
        values.insert(argument.name.to_string(), value);
    }
    Ok(Asked::Operation {
        operation,
        given: Value::Object(values),
        data_dir,
    })
}

/// The options that were given, each with its values.
struct Given(Vec<(String, Vec<OsString>)>);

impl Given {
    fn has(&self, name: &str) -> bool {
        self.0.iter().any(|(given, _)| given == name)
    }

    fn take(&mut self, name: &str) -> Vec<OsString> {
        let found = self.0.iter_mut().find(|(given, _)| given == name);
        found.map(|(_, values)| std::mem::take(values)).unwrap_or_default()
    }
}

/// Reads options with values. `known` says of an option whether it takes several values: these go on
/// until the next option, and the option may come again. `None` when help is asked for.
fn options(args: &[OsString], known: &dyn Fn(&str) -> Option<bool>) -> Result<Option<Given>, String> {
    let mut given = Given(Vec::new());
    let mut args = args.iter().peekable();
    while let Some(arg) = args.next() {
        let shown = arg.to_string_lossy();
        if shown == "--help" || shown == "-h" {
            return Ok(None);
        }
        // An argument's own name is taken too (--field_id).
        let name = shown.replace('_', "-");
        let Some(several) = known(&name).filter(|_| name.starts_with("--")) else {
            return Err(format!("unknown option {shown}"));
        };
        let mut values: Vec<OsString> = Vec::new();
        // The value of an option that takes one may begin with any sign (--text ---lake).
        if let Some(value) = args.next_if(|value| !several || !value.to_string_lossy().starts_with("--")) {
            values.push(value.clone());
        }
        while several && let Some(value) = args.next_if(|value| !value.to_string_lossy().starts_with("--")) {
            values.push(value.clone());
        }
        if values.is_empty() {
            return Err(format!("{shown} needs a value"));
        }
        match given.0.iter_mut().find(|(before, _)| *before == name) {
            Some((_, before)) if several => before.extend(values),
            Some(_) => return Err(format!("{shown} is there twice")),
            None => given.0.push((name, values)),
        }
    }
    Ok(Some(given))
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Args {
    pub selftest: bool,
    pub json: bool,
    pub report: Option<PathBuf>,
    pub data_dir: Option<PathBuf>,
    /// Only a `ui-test` build has the option for it.
    #[cfg(any(test, feature = "ui-test"))]
    pub photo_root: Option<PathBuf>,
    /// The same.
    #[cfg(any(test, feature = "ui-test"))]
    pub headless: bool,
    pub folder: Option<PathBuf>,
    pub version: bool,
    pub help: bool,
}

/// Parses the arguments after the program name. The error is a message for the user.
pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Args, String> {
    let mut parsed = Args::default();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let mut value_of = |option: &str| {
            args.next()
                .map(PathBuf::from)
                .ok_or_else(|| format!("{option} needs a value"))
        };
        match arg.to_str() {
            Some("--selftest") => parsed.selftest = true,
            Some("--json") => parsed.json = true,
            Some("--report") => parsed.report = Some(value_of("--report")?),
            Some("--data-dir") => parsed.data_dir = Some(value_of("--data-dir")?),
            #[cfg(feature = "ui-test")]
            Some("--photo-root") => parsed.photo_root = Some(value_of("--photo-root")?),
            #[cfg(feature = "ui-test")]
            Some("--headless") => parsed.headless = true,
            Some("--version") => parsed.version = true,
            Some("--help" | "-h") => parsed.help = true,
            Some(option) if option.starts_with('-') => return Err(format!("unknown option {option}")),
            _ if parsed.folder.is_none() => parsed.folder = Some(PathBuf::from(arg)),
            _ => return Err("only one folder can be given".to_string()),
        }
    }
    if (parsed.json || parsed.report.is_some()) && !parsed.selftest {
        return Err("--json and --report belong to --selftest".to_string());
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse_strs(args: &[&str]) -> Result<Args, String> {
        parse(args.iter().map(OsString::from))
    }

    #[test]
    fn the_selftest_options_and_the_folder_are_understood() {
        let args = parse_strs(&["--selftest", "--json", "--report", "out.json", "--data-dir", "/d"]).unwrap();
        assert!(args.selftest && args.json);
        assert_eq!(args.report, Some(PathBuf::from("out.json")));
        assert_eq!(args.data_dir, Some(PathBuf::from("/d")));
        assert_eq!(
            parse_strs(&["/photos/2026"]).unwrap().folder,
            Some(PathBuf::from("/photos/2026"))
        );
        assert_eq!(parse_strs(&[]).unwrap(), Args::default());
    }

    #[test]
    fn mistakes_are_reported() {
        assert!(parse_strs(&["--frobnicate"]).is_err());
        assert!(parse_strs(&["--data-dir"]).is_err());
        assert!(parse_strs(&["a", "b"]).is_err());
        assert!(parse_strs(&["--json"]).is_err());
    }

    fn asked_strs(args: &[&str]) -> Option<Result<Asked, String>> {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        asked(&args)
    }

    /// The operation, what is given to it, and the data folder.
    fn operation(args: &[&str]) -> (&'static str, Value, Option<PathBuf>) {
        match asked_strs(args) {
            Some(Ok(Asked::Operation {
                operation,
                given,
                data_dir,
            })) => (operation.name, given, data_dir),
            Some(Err(why)) => unreachable!("{args:?}: {why}"),
            _ => unreachable!("{args:?} is an operation"),
        }
    }

    fn mistake(args: &[&str]) -> String {
        match asked_strs(args) {
            Some(Err(why)) => why,
            _ => unreachable!("{args:?} is a mistake"),
        }
    }

    #[test]
    fn commands_are_operations_and_everything_else_is_for_the_window() {
        assert_eq!(
            operation(&["folder", "list", "--folder", "/p", "--limit", "5"]),
            ("folder_list", json!({ "folder": "/p", "limit": 5 }), None)
        );
        // The longest name counts, and what comes after several photos is an option again.
        assert_eq!(operation(&["search", "index", "status"]).0, "search_index_status");
        assert_eq!(
            operation(&[
                "stage",
                "--photos",
                "a.jpg",
                "b.jpg",
                "--field-id",
                "keywords",
                "--text",
                "---lake"
            ])
            .1,
            json!({ "photos": ["a.jpg", "b.jpg"], "field_id": "keywords", "text": "---lake" })
        );
        let twice = [
            "stage",
            "--photos",
            "a",
            "--field_id",
            "k",
            "--photos",
            "b",
            "--text",
            "--x",
        ];
        assert_eq!(
            operation(&twice).1,
            json!({ "photos": ["a", "b"], "field_id": "k", "text": "--x" })
        );
        let search = r#"{"terms":[{"entries":[{"field":"keywords","text":"lake"}]}]}"#;
        let (name, given, data_dir) = operation(&["search", "--search", search, "--data-dir", "/d"]);
        assert_eq!((name, data_dir), ("search", Some(PathBuf::from("/d"))));
        assert_eq!(given["search"]["terms"][0]["entries"][0]["text"], "lake");
        let choose = [
            "lists",
            "choose",
            "--photos",
            "a",
            "--field-id",
            "k",
            "--fingerprint",
            "f",
            "--tick",
            "1",
            "22",
        ];
        assert_eq!(operation(&choose).1["tick"], json!([1, 22]));
        let resolve = [
            "recovery",
            "resolve",
            "--transaction-id",
            "t",
            "--resolution",
            "put_back",
        ];
        assert_eq!(
            operation(&resolve).1,
            json!({ "transaction_id": "t", "resolution": "put_back" })
        );
        // What is refused is refused as such, whatever follows it.
        let remove = [
            "originals",
            "remove",
            "--backup-ids",
            "a",
            "b",
            "--force",
            "x",
            "--data-dir",
            "/d",
        ];
        assert_eq!(
            operation(&remove),
            ("originals_remove", json!({}), Some(PathBuf::from("/d")))
        );

        for for_the_window in [
            &["/photos"][..],
            &["--selftest"],
            &["folder"],
            &["./mcp"],
            &["pending"],
            &[],
        ] {
            assert!(asked_strs(for_the_window).is_none(), "{for_the_window:?}");
        }
        for mistaken in [
            &["stage", "--photos", "a"][..],
            &["stage", "--photos", "--field-id", "k", "--text", "x"],
            &["folder", "list", "--folder"],
            &["folder", "list", "--folder", "a", "--folder", "b"],
            &["folder", "list", "/p"],
            &["folder", "list", "--folder", "a", "--limit", "many"],
            &["pending", "list", "--write"],
            &["search", "--search", "lake"],
            // Every other command than these is for a person, in the window.
            &["mcp"],
            &["mcp", "--folder"],
            &["mcp", "--folder", "/p", "--port", "1"],
        ] {
            assert!(!mistake(mistaken).is_empty(), "{mistaken:?}");
        }
    }

    #[test]
    fn the_server_takes_its_folders_and_help_says_what_there_is() {
        match asked_strs(&["mcp", "--folder", "/a", "/b", "--data-dir", "/d", "--folder", "/c"]) {
            Some(Ok(Asked::Serve { folders, data_dir })) => {
                assert_eq!(folders, ["/a", "/b", "/c"].map(PathBuf::from));
                assert_eq!(data_dir, Some(PathBuf::from("/d")));
            }
            _ => unreachable!("the server"),
        }
        let help = |args: &[&str]| match asked_strs(args) {
            Some(Ok(Asked::Help(text))) => text,
            _ => unreachable!("help"),
        };
        assert!(help(&["mcp", "--help"]).contains("--folder DIR"));
        assert!(help(&["folder", "list", "--help"]).starts_with("Usage: fasttagger folder list"));
        for operation in OPERATIONS {
            assert!(commands().contains(&command(operation)), "{}", operation.name);
            assert!(usage(operation).contains(operation.about), "{}", operation.name);
        }
    }
}
