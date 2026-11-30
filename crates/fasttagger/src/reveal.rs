//! "Show in folder" and "Open with the default program" (not in FPT's menu: an INTENTIONAL_DIFFERENCE):
//! a photo is handed to the system's file manager, marked where the system can, or to the program that
//! the system opens it with. What is started is worked out first ([`plan`]) and then done ([`run`]) on a
//! thread of its own: no file and no other program is touched on the window's thread. Nothing is
//! started unless the user asked.
//!
//! Paths go as arguments, one each, and never through a command line of a shell:
//!
//! - Windows: the shell's own functions, `SHOpenFolderAndSelectItems` (a folder window with the photos
//!   selected) and `ShellExecuteW` with the verb "open".
//! - macOS: `open -R` (the Finder, with the photos selected) and `open`.
//! - Linux and other systems: the file manager is asked over D-Bus (`org.freedesktop.FileManager1`,
//!   `ShowItems`, which marks the focused photo alone: GNOME Files opens one window for each photo of a
//!   call) by `dbus-send`; where no file manager answers, the folder is opened with `xdg-open`. A photo
//!   is opened with `xdg-open`.
//!
//! The window says "Show in folder" on every system, so that one name means one command.

use crate::app::{App, Arrived};
use crate::desktop::Answer;
use crate::filing::Command;
use crate::text::file_name;
use crate::worker::Cmd;
use fasttagger_core::engine::StageReport;
use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

/// What the user asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// A folder window of this folder with these photos of it marked.
    ShowInFolder { folder: PathBuf, photos: Vec<PathBuf> },
    /// The photo, in the program that the system opens it with.
    Open(PathBuf),
}

/// The systems that are told apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum System {
    Windows,
    MacOs,
    /// Linux and the other systems with a freedesktop.org desktop.
    Linux,
}

impl System {
    pub fn this() -> System {
        if cfg!(windows) {
            System::Windows
        } else if cfg!(target_os = "macos") {
            System::MacOs
        } else {
            System::Linux
        }
    }
}

/// A program that is started, by its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Program {
    DbusSend,
    XdgOpen,
    /// macOS's `open`.
    Open,
}

impl Program {
    fn name(self) -> &'static str {
        match self {
            Program::DbusSend => "dbus-send",
            Program::XdgOpen => "xdg-open",
            Program::Open => "open",
        }
    }

    /// By a literal name each, found on the PATH.
    fn command(self) -> std::process::Command {
        match self {
            Program::DbusSend => std::process::Command::new("dbus-send"),
            Program::XdgOpen => std::process::Command::new("xdg-open"),
            Program::Open => std::process::Command::new("open"),
        }
    }
}

/// One way to do what was asked. The steps of a plan are tried in their order until one is done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// A program with its arguments.
    Program { program: Program, args: Vec<OsString> },
    /// Windows: a folder window of `folder` with `items` selected.
    WindowsSelect { folder: PathBuf, items: Vec<PathBuf> },
    /// Windows: the file with the program of its type.
    WindowsOpen(PathBuf),
}

/// What is started for a request on a system. Nothing is started here.
pub fn plan(system: System, request: &Request) -> Vec<Step> {
    let os = |path: &Path| path.as_os_str().to_os_string();
    match (system, request) {
        (System::Windows, Request::ShowInFolder { folder, photos }) => vec![Step::WindowsSelect {
            folder: shell_form(folder),
            items: photos.iter().map(|photo| shell_form(photo)).collect(),
        }],
        (System::Windows, Request::Open(photo)) => vec![Step::WindowsOpen(shell_form(photo))],
        (System::MacOs, Request::ShowInFolder { photos, .. }) => {
            let mut args = vec![OsString::from("-R")];
            args.extend(photos.iter().map(|photo| os(photo)));
            vec![Step::Program {
                program: Program::Open,
                args,
            }]
        }
        (System::MacOs, Request::Open(photo)) => vec![Step::Program {
            program: Program::Open,
            args: vec![os(photo)],
        }],
        (System::Linux, Request::ShowInFolder { folder, photos }) => {
            // The focused photo alone (the first): GNOME Files opens one folder window for each URI of
            // `ShowItems`, each marking only its own photo, and no call marks several in one window.
            let uris: Vec<String> = photos.iter().take(1).map(|photo| file_uri(photo)).collect();
            vec![
                Step::Program {
                    program: Program::DbusSend,
                    args: [
                        "--session",
                        "--print-reply",
                        "--reply-timeout=5000",
                        "--dest=org.freedesktop.FileManager1",
                        "/org/freedesktop/FileManager1",
                        "org.freedesktop.FileManager1.ShowItems",
                    ]
                    .into_iter()
                    .map(OsString::from)
                    .chain([
                        OsString::from(format!("array:string:{}", uris.join(","))),
                        OsString::from("string:"),
                    ])
                    .collect(),
                },
                Step::Program {
                    program: Program::XdgOpen,
                    args: vec![os(folder)],
                },
            ]
        }
        (System::Linux, Request::Open(photo)) => vec![Step::Program {
            program: Program::XdgOpen,
            args: vec![os(photo)],
        }],
    }
}

/// A `file://` URI of a path. Every byte but the unreserved ones and `/` is written as `%XX`, so that a
/// comma, which separates the items of `dbus-send`'s arrays, cannot end one.
pub fn file_uri(path: &Path) -> String {
    let mut uri = String::from("file://");
    for byte in path.as_os_str().as_encoded_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => uri.push(char::from(*byte)),
            other => uri.push_str(&format!("%{other:02X}")),
        }
    }
    uri
}

/// A path as the Windows shell takes it: without the `\\?\` prefix of long paths, which its functions
/// do not take. `\\?\UNC\server\share` is `\\server\share`.
pub fn shell_form(path: &Path) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path.to_path_buf();
    };
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

/// How long a program is waited for before it counts as started: `xdg-open` may wait for the program that
/// it started.
const STARTED_AFTER: Duration = Duration::from_secs(8);
const LOOK_EVERY: Duration = Duration::from_millis(40);

/// Does the steps, until one is done. Why none was, if so.
pub fn run(steps: &[Step]) -> Result<(), String> {
    let mut why = String::from("there is no way to do it here");
    for step in steps {
        match step_done(step) {
            Ok(()) => return Ok(()),
            Err(failed) => why = failed,
        }
    }
    Err(why)
}

fn step_done(step: &Step) -> Result<(), String> {
    match step {
        Step::Program { program, args } => {
            let name = program.name();
            let mut child = program
                .command()
                .args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| match e.kind() {
                    std::io::ErrorKind::NotFound => format!("{name} is not installed"),
                    _ => format!("{name} did not start: {e}"),
                })?;
            let since = Instant::now();
            while since.elapsed() < STARTED_AFTER {
                match child.try_wait() {
                    Ok(Some(status)) if status.success() => return Ok(()),
                    Ok(Some(status)) => return Err(format!("{name} ended with {status}")),
                    Ok(None) => std::thread::sleep(LOOK_EVERY),
                    Err(e) => return Err(format!("{name}: {e}")),
                }
            }
            // It is still at work: what it started is there. It is waited for, so that it leaves nothing.
            std::thread::spawn(move || child.wait());
            Ok(())
        }
        #[cfg(windows)]
        Step::WindowsSelect { folder, items } => shell::select(folder, items),
        #[cfg(windows)]
        Step::WindowsOpen(photo) => shell::open(photo),
        #[cfg(not(windows))]
        Step::WindowsSelect { .. } | Step::WindowsOpen(_) => Err("only Windows does this".to_string()),
    }
}

/// The functions of the Windows shell. An exception to the workspace rule `unsafe_code = "deny"`: they
/// are only called so.
#[cfg(windows)]
#[allow(unsafe_code)]
mod shell {
    use std::path::{Path, PathBuf};
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
    use windows::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows::Win32::UI::Shell::{ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems, ShellExecuteW};
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{Error, HSTRING, w};

    /// The shell's names of files, which it allocates.
    struct Names(Vec<*const ITEMIDLIST>);

    impl Drop for Names {
        fn drop(&mut self) {
            for name in &self.0 {
                // SAFETY: each was made by `ILCreateFromPathW` and is freed once.
                unsafe { ILFree(Some(*name)) };
            }
        }
    }

    fn name(path: &Path, names: &mut Names) -> Result<*const ITEMIDLIST, String> {
        // SAFETY: the path is NUL-terminated and lives through the call.
        let name = unsafe { ILCreateFromPathW(&HSTRING::from(path.as_os_str())) };
        if name.is_null() {
            return Err(format!("Windows does not find {}", path.display()));
        }
        names.0.push(name);
        Ok(name)
    }

    /// COM for the thread, for as long as the value lives.
    struct Com;

    impl Com {
        fn start() -> Com {
            // SAFETY: paired with the call in `drop` on this thread. An error (it was started otherwise)
            // leaves the thread as it is, and the shell's functions still work.
            let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            Com
        }
    }

    impl Drop for Com {
        fn drop(&mut self) {
            // SAFETY: pairs with the call above.
            unsafe { CoUninitialize() };
        }
    }

    pub fn select(folder: &Path, items: &[PathBuf]) -> Result<(), String> {
        let _com = Com::start();
        let mut names = Names(Vec::new());
        let folder = name(folder, &mut names)?;
        let items = items
            .iter()
            .map(|item| name(item, &mut names))
            .collect::<Result<Vec<_>, String>>()?;
        let show = || {
            // SAFETY: the names live through the call.
            unsafe { SHOpenFolderAndSelectItems(folder, Some(&items), 0) }
                .map_err(|e: Error| format!("Windows does not show it: {}", e.message()))
        };
        show()?;
        // Windows 11 opens a new folder window with the first photo focused and none selected; once the
        // window is there, the same call selects them in it (seen in a virtual machine). This thread
        // is the request's own, so it can wait.
        std::thread::sleep(SELECT_AGAIN_AFTER);
        show()
    }

    /// How long a new folder window is given before the photos are selected in it again.
    const SELECT_AGAIN_AFTER: std::time::Duration = std::time::Duration::from_millis(1500);

    pub fn open(photo: &Path) -> Result<(), String> {
        let _com = Com::start();
        // SAFETY: the strings are NUL-terminated and live through the call.
        let done = unsafe {
            ShellExecuteW(
                None,
                w!("open"),
                &HSTRING::from(photo.as_os_str()),
                None,
                None,
                SW_SHOWNORMAL,
            )
        };
        // Above 32 is success; the values below are the old error numbers.
        match done.0 as isize {
            n if n > 32 => Ok(()),
            2 | 3 => Err("Windows does not find it".to_string()),
            31 => Err("no program is set for this type of file".to_string()),
            n => Err(format!("Windows did not open it (error {n})")),
        }
    }
}

// -------------------------------------------------------------------------------------------------
// The window's side: the commands of the menu of photos that hand something out, and the keywords
// that are copied and pasted.

/// What the window keeps of them.
#[derive(Default)]
pub struct Handing {
    /// The keywords that were copied last, and of which field.
    copied: Option<(String, Vec<String>)>,
    /// What was put onto the clipboard as text last.
    text: String,
}

impl App {
    /// The text that the window put onto the clipboard last.
    pub fn copied_text(&self) -> &str {
        &self.filing.handing.text
    }

    /// The keywords that "Copy keywords" copied last.
    pub fn copied_keywords(&self) -> Option<&[String]> {
        self.filing
            .handing
            .copied
            .as_ref()
            .map(|(_, keywords)| keywords.as_slice())
    }

    pub(crate) fn can_paste_keywords(&self) -> bool {
        self.filing.handing.copied.is_some()
    }

    pub(crate) fn copy_text(&mut self, text: String) {
        self.ctx.copy_text(text.clone());
        self.filing.handing.text = text;
    }

    /// A command of the menu that leaves the photos where they are. It is about the photos of the menu,
    /// and the focused one of them ([`crate::filing`]).
    pub(crate) fn hand_out(&mut self, command: Command) {
        let photos = self.filing.photos.clone();
        let Some(focused) = self.filing.focused.clone() else {
            return;
        };
        let name = file_name(&focused.to_string_lossy());
        match command {
            Command::ShowInFolder => {
                // One folder window: of the focused photo, with the selected photos of that folder marked.
                let folder = focused.parent().map(Path::to_path_buf).unwrap_or_default();
                let mut marked = vec![focused.clone()];
                marked.extend(
                    photos
                        .iter()
                        .filter(|photo| **photo != focused && photo.parent() == Some(folder.as_path()))
                        .cloned(),
                );
                // On Linux only the focused photo is marked (see `plan`), so only it is named.
                let done = match marked.len() {
                    1 => format!("{name} is shown in its folder."),
                    _ if System::this() == System::Linux => format!("{name} is shown in its folder."),
                    n => format!("{} are shown in their folder.", crate::text::photos(n)),
                };
                self.hand(
                    Request::ShowInFolder { folder, photos: marked },
                    done,
                    "Not shown in a folder",
                );
            }
            Command::OpenDefault => {
                let done = format!("{name} was handed to its default program.");
                self.hand(Request::Open(focused), done, "Not opened");
            }
            Command::CopyPath => {
                let text: Vec<String> = photos
                    .iter()
                    .map(|photo| photo.to_string_lossy().into_owned())
                    .collect();
                self.copy_text(text.join("\n"));
                self.write_status = match photos.as_slice() {
                    [_] => format!("The path of {name} was copied."),
                    many => format!("The paths of {} were copied.", crate::text::photos(many.len())),
                };
            }
            Command::CopyKeywords => {
                let Some(field) = self.panel_field() else {
                    self.write_status = "The keywords can be copied once the photo is read.".to_string();
                    return;
                };
                let cmd = Cmd::KeywordsOf {
                    photo: focused,
                    field_id: field.field_id.clone(),
                };
                if self.try_send(cmd).is_ok() {
                    self.write_status = format!("Copying the keywords of {name}…");
                }
            }
            Command::PasteKeywords => {
                let Some((field_id, keywords)) = self.filing.handing.copied.clone() else {
                    return;
                };
                let cmd = Cmd::PasteKeywords {
                    photos,
                    field_id,
                    keywords,
                };
                if self.try_send(cmd).is_ok() {
                    self.arranging.untouched = false;
                    self.write_status = "Pasting the keywords…".to_string();
                }
            }
            Command::Rename
            | Command::Copy
            | Command::Move
            | Command::Trash
            | Command::Clipboard
            | Command::LargerView
            | Command::AllMetadata
            | Command::RotateLeft
            | Command::RotateRight => {}
        }
    }

    /// Asks the system, through the desktop of the window. Its answer comes as [`Arrived::Handed`].
    fn hand(&mut self, request: Request, done: String, not: &'static str) {
        let post = self.post.clone();
        let answer: Answer = Box::new(move |result| {
            let said = match result {
                Ok(()) => done,
                Err(why) => format!("{not}: {why}."),
            };
            post.send(Arrived::Handed(said));
        });
        self.write_status = match (self.filing.desktop.hand)(request, answer) {
            Ok(()) => "Asking the system…".to_string(),
            Err(why) => format!("{not}: {why}."),
        };
    }

    /// What the system answered.
    pub(crate) fn handed(&mut self, said: String) {
        self.write_status = said;
    }

    /// The keywords of a photo were read: they are what "Paste keywords" stages. Without any, what was
    /// copied before stays.
    pub(crate) fn keywords_copied(
        &mut self,
        photo: &Path,
        field_id: String,
        result: fasttagger_core::Result<Vec<String>>,
    ) {
        let name = file_name(&photo.to_string_lossy());
        self.write_status = match result {
            Err(e) => format!("Not copied: {}", e.message),
            Ok(keywords) if keywords.is_empty() => format!("{name} has no keywords to copy."),
            Ok(keywords) => {
                let text = keywords.join("; ");
                let said = match keywords.len() {
                    1 => format!("1 keyword of {name} was copied: {text}"),
                    n => format!("{n} keywords of {name} were copied: {text}"),
                };
                self.copy_text(text);
                self.filing.handing.copied = Some((field_id, keywords));
                said
            }
        };
    }

    /// The pasted keywords were staged, or they were not.
    pub(crate) fn keywords_pasted(&mut self, result: fasttagger_core::Result<StageReport>) {
        self.write_status = match result {
            Err(e) => format!("Not pasted: {}", e.message),
            Ok(report) => {
                let staged: HashSet<&str> = report.staged.iter().map(|op| op.path.as_str()).collect();
                let mut said = match staged.len() {
                    0 => "Nothing was staged: the photos hold these keywords already.".to_string(),
                    n => format!("The keywords were staged for {}, not written.", crate::text::photos(n)),
                };
                if let Some((path, why)) = report.not_staged.first() {
                    said = format!(
                        "{said} Not staged for {}: {}: {}",
                        crate::text::photos(report.not_staged.len()),
                        file_name(path),
                        why.message()
                    );
                }
                said
            }
        };
        self.refresh_view();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The program of a step and its arguments; `None` when the step starts no program.
    fn args(step: &Step) -> Option<(Program, Vec<String>)> {
        match step {
            Step::Program { program, args } => Some((
                *program,
                args.iter().map(|arg| arg.to_string_lossy().into_owned()).collect(),
            )),
            Step::WindowsSelect { .. } | Step::WindowsOpen(_) => None,
        }
    }

    fn some(program: Program, args: &[&str]) -> Option<(Program, Vec<String>)> {
        Some((program, args.iter().map(|arg| (*arg).to_string()).collect()))
    }

    /// Names with spaces, commas, quotes, &, accents.
    const AWKWARD: &str = "/photos/a b, \"c\" & d'é/IMG 1, ü.jpg";

    #[test]
    fn linux_asks_the_file_manager_to_mark_the_focused_photo_alone_and_opens_the_folder_without_it() {
        let photo = PathBuf::from(AWKWARD);
        let folder = photo.parent().unwrap().to_path_buf();
        // Unix text, not folder.join: on Windows join would put a backslash there.
        let other = PathBuf::from("/photos/a b, \"c\" & d'é/x.jpg");
        let request = Request::ShowInFolder {
            folder: folder.clone(),
            photos: vec![photo.clone(), other],
        };
        let steps = plan(System::Linux, &request);
        assert_eq!(steps.len(), 2);
        assert_eq!(
            args(&steps[0]),
            some(
                Program::DbusSend,
                &[
                    "--session",
                    "--print-reply",
                    "--reply-timeout=5000",
                    "--dest=org.freedesktop.FileManager1",
                    "/org/freedesktop/FileManager1",
                    "org.freedesktop.FileManager1.ShowItems",
                    "array:string:file:///photos/a%20b%2C%20%22c%22%20%26%20d%27%C3%A9/IMG%201%2C%20%C3%BC.jpg",
                    "string:",
                ]
            )
        );
        assert_eq!(args(&steps[1]), some(Program::XdgOpen, &["/photos/a b, \"c\" & d'é"]));
        // The photo is one argument, as it is.
        let steps = plan(System::Linux, &Request::Open(photo));
        assert_eq!(steps.len(), 1);
        assert_eq!(args(&steps[0]), some(Program::XdgOpen, &[AWKWARD]));
    }

    #[test]
    fn macos_reveals_the_photos_in_the_finder_and_opens_one_with_open() {
        let photo = PathBuf::from(AWKWARD);
        let request = Request::ShowInFolder {
            folder: photo.parent().unwrap().to_path_buf(),
            photos: vec![photo.clone()],
        };
        let steps = plan(System::MacOs, &request);
        assert_eq!(steps.len(), 1);
        assert_eq!(args(&steps[0]), some(Program::Open, &["-R", AWKWARD]));
        let steps = plan(System::MacOs, &Request::Open(photo));
        assert_eq!(steps.len(), 1);
        assert_eq!(args(&steps[0]), some(Program::Open, &[AWKWARD]));
    }

    #[test]
    fn windows_hands_the_paths_to_the_shell_without_the_prefix_of_long_paths() {
        let request = Request::ShowInFolder {
            folder: PathBuf::from(r"\\?\UNC\server\share\a b, & é"),
            photos: vec![PathBuf::from(r"\\?\UNC\server\share\a b, & é\IMG 1.jpg")],
        };
        assert_eq!(
            plan(System::Windows, &request),
            [Step::WindowsSelect {
                folder: PathBuf::from(r"\\server\share\a b, & é"),
                items: vec![PathBuf::from(r"\\server\share\a b, & é\IMG 1.jpg")],
            }]
        );
        assert_eq!(
            plan(System::Windows, &Request::Open(PathBuf::from(r"\\?\C:\Photos\a,b.jpg"))),
            [Step::WindowsOpen(PathBuf::from(r"C:\Photos\a,b.jpg"))]
        );
        assert_eq!(
            plan(System::Windows, &Request::Open(PathBuf::from(r"\\server\share\x.jpg"))),
            [Step::WindowsOpen(PathBuf::from(r"\\server\share\x.jpg"))]
        );
    }

    /// Run by hand in a desktop session of Windows, with
    /// `FASTTAGGER_REVEAL_DIR` naming a folder to make the files in: a folder with an awkward name, a photo
    /// in it that is shown in its folder, and a text file that is opened with its program. What the shell
    /// did is looked at from outside, through its windows.
    #[cfg(windows)]
    #[test]
    #[ignore = "needs a desktop session"]
    fn windows_shows_a_photo_in_its_folder_and_opens_a_file_with_its_program() {
        let base = std::env::var_os("FASTTAGGER_REVEAL_DIR").map(PathBuf::from);
        assert!(base.is_some(), "FASTTAGGER_REVEAL_DIR names a folder");
        // Windows takes no `"` in a name.
        let folder = base.unwrap_or_default().join("Fotos a b, (c) & d'é");
        std::fs::create_dir_all(&folder).unwrap();
        let photo = folder.join("IMG 1, ü & x.jpg");
        let other = folder.join("IMG 2.jpg");
        let text = folder.join("note, ö & y.txt");
        for file in [&photo, &other] {
            std::fs::write(file, b"not a photo").unwrap();
        }
        std::fs::write(&text, "FastTagger").unwrap();
        let shown = Request::ShowInFolder {
            folder: folder.clone(),
            photos: vec![photo.clone(), other.clone()],
        };
        assert_eq!(run(&plan(System::this(), &shown)), Ok(()));
        assert_eq!(run(&plan(System::this(), &Request::Open(text.clone()))), Ok(()));
        // A file that is not there is refused with the reason.
        let missing = Request::Open(folder.join("gone.jpg"));
        let refused = run(&plan(System::this(), &missing));
        println!("refused: {refused:?}");
        assert!(refused.is_err());
        println!("shown: {} and {}", photo.display(), other.display());
        println!("opened: {}", text.display());
    }

    #[cfg(not(windows))]
    #[test]
    fn the_steps_of_windows_are_not_done_elsewhere_and_the_reason_of_the_last_step_is_told() {
        let steps = [
            Step::WindowsSelect {
                folder: PathBuf::from("/a"),
                items: vec![PathBuf::from("/a/x.jpg")],
            },
            Step::WindowsOpen(PathBuf::from("/a/x.jpg")),
        ];
        assert_eq!(run(&steps), Err("only Windows does this".to_string()));
        assert_eq!(run(&[]), Err("there is no way to do it here".to_string()));
    }
}
