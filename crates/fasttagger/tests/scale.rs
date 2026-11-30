//! Gate A (SPEC.md §19 A; §17.6 "Browsing"): browsing, selection and thumbnails with many
//! photos, in the real window without a display, with what it costs written down.
//!
//! `cargo test` runs this with 1,000 synthetic photos, as a check that it works. The measurement
//! for the gate record is the same program with 10,000 photos in a release build:
//!
//! ```text
//! FASTTAGGER_SCALE_COUNT=10000 FASTTAGGER_SCALE_REPORT=<file.json> \
//!     cargo test --release -p fasttagger --test scale
//! ```
//!
//! What is asserted is what must hold on any machine: every photo is listed, thumbnails come for
//! what is on screen and not for the rest, the selection follows the keys in the same turn of the
//! event loop, a long read does not hold up a newer selection, and the thread of the window reads
//! no file while the user browses. Times and sizes are recorded, not judged: the plan approves
//! budgets only after a baseline is measured.
//!
//! Linux counts the reads of a thread. Windows and macOS count by process only: there the thread of
//! the window is judged from a trace of the file operations ([`IoTrace`]), which only an
//! administrator may make. `tools/wintest.sh --scale` has its administrator make it on Windows; on
//! macOS `sudo tools/mactrace.sh <folder>` makes it in a second terminal. The test is told the folder
//! in `FASTTAGGER_SCALE_IO_TRACE`. Without that variable nothing is said about the thread there.

use eframe::egui::{self, Key, Modifiers};
use egui_kittest::kittest::Queryable;
use fasttagger::app::{App, AppConfig, FileRequest, Page};
use fasttagger::command_page::Operation;
use fasttagger::worker::WorkerConfig;
use fasttagger_core::engine::{Engine, KeywordFileSetting, Settings};
use fasttagger_core::keywords::Tick;
use fasttagger_core::named::Verdict;
use fasttagger_core::synth;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(900);

/// The kind of photos in the folder (`FASTTAGGER_SCALE_PROFILE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Profile {
    /// Small pictures without an embedded thumbnail: each thumbnail is decoded from the whole
    /// picture. This is what `cargo test` runs.
    Plain,
    /// Pictures of a camera's size, with the embedded thumbnail and the orientation that a
    /// camera writes: the thumbnail comes from the head of the file.
    Camera,
}

impl Profile {
    fn size(self) -> (u16, u16) {
        match self {
            Profile::Plain => (640, 480),
            Profile::Camera => (4000, 3000),
        }
    }

    fn describe(self) -> String {
        let (width, height) = self.size();
        match self {
            Profile::Plain => format!(
                "synthetic baseline JPEG, {width}x{height}, no embedded thumbnail; every tenth with two XMP keywords"
            ),
            Profile::Camera => format!(
                "synthetic baseline JPEG, {width}x{height}, with an EXIF block that holds a 160x120 thumbnail; every tenth with two XMP keywords"
            ),
        }
    }
}

/// How much of a file the thumbnail reader looks at for an embedded thumbnail
/// (`fasttagger_core::thumbs`).
const HEAD: u64 = 256 * 1024;

/// What the system counted as read: by the whole process, or by the calling thread.
#[derive(Debug, Clone, Copy, Default)]
struct Reads {
    bytes: u64,
    /// The read calls; `None` where the system counts only what came from storage (macOS), not
    /// the calls and the bytes that they asked for.
    calls: Option<u64>,
    /// The bytes of the one read call that this look at the counters is. They count after it.
    look: u64,
}

/// The counters of one of Linux's `io` files.
fn reads_of(file: &str) -> Option<Reads> {
    let mut buffer = [0; 4096];
    let length = std::fs::File::open(file).ok()?.read(&mut buffer).ok()?;
    let text = std::str::from_utf8(buffer.get(..length)?).ok()?;
    let field = |name: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(name))
            .and_then(|value| value.trim().parse::<u64>().ok())
    };
    Some(Reads {
        bytes: field("rchar:")?,
        calls: Some(field("syscr:")?),
        look: u64::try_from(length).ok()?,
    })
}

/// The counters of this process on Windows: read operations, bytes read, the working set and its
/// peak in bytes. The standard library has no call for them, so a PowerShell asks the system
/// (`GetProcessIoCounters`, and the process's own figures). It takes a second or two, and it is
/// never asked inside a timed part.
fn windows_counters() -> Option<[u64; 4]> {
    if !cfg!(windows) {
        return None;
    }
    let script = format!(
        "Add-Type -Namespace FastTaggerTest -Name Counters -MemberDefinition '[StructLayout(LayoutKind.Sequential)] public struct Io {{ public ulong ReadOperations, WriteOperations, OtherOperations, ReadBytes, WriteBytes, OtherBytes; }} [DllImport(\"kernel32.dll\")] public static extern bool GetProcessIoCounters(IntPtr process, out Io counters);'; $p = [Diagnostics.Process]::GetProcessById({}); $io = New-Object FastTaggerTest.Counters+Io; if (-not [FastTaggerTest.Counters]::GetProcessIoCounters($p.Handle, [ref] $io)) {{ exit 1 }}; \"$($io.ReadOperations) $($io.ReadBytes) $($p.WorkingSet64) $($p.PeakWorkingSet64)\"",
        std::process::id()
    );
    let asked = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()
        .ok()
        .filter(|asked| asked.status.success())?;
    let numbers: Vec<u64> = String::from_utf8_lossy(&asked.stdout)
        .split_whitespace()
        .filter_map(|number| number.parse().ok())
        .collect();
    numbers.try_into().ok()
}

/// What macOS counts of this process (`proc_pid_rusage` and `getrusage`). An exception to the
/// workspace rule `unsafe_code = "deny"`: the standard library has no call for these counters, and
/// the two C functions only fill a structure of this module's own.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod mac {
    use std::mem::{offset_of, size_of};

    // Each structure is filled into words of zeroes of its size and read back by the places of its
    // fields, so nothing is ever left uninitialised: both hold 64-bit integers only.
    const INFO: usize = size_of::<libc::rusage_info_v4>() / 8;
    const USAGE: usize = size_of::<libc::rusage>() / 8;

    /// The bytes that the process has read from storage devices (not what the file cache gave it),
    /// its resident memory now, and the largest it has been, in bytes.
    pub fn counters() -> Option<[u64; 3]> {
        const {
            assert!(INFO * 8 == size_of::<libc::rusage_info_v4>() && USAGE * 8 == size_of::<libc::rusage>());
        }
        let process = i32::try_from(std::process::id()).ok()?;
        let mut info = [0_u64; INFO];
        // SAFETY: the buffer is as large as the structure of the flavour that is asked for, and as
        // aligned; the call writes no more than that structure.
        if unsafe { libc::proc_pid_rusage(process, libc::RUSAGE_INFO_V4, info.as_mut_ptr().cast()) } != 0 {
            return None;
        }
        let mut usage = [0_u64; USAGE];
        // SAFETY: as above, for the structure of getrusage.
        if unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr().cast()) } != 0 {
            return None;
        }
        let word = |words: &[u64], offset: usize| {
            offset
                .is_multiple_of(8)
                .then(|| words.get(offset / 8).copied())
                .flatten()
        };
        Some([
            word(&info, offset_of!(libc::rusage_info_v4, ri_diskio_bytesread))?,
            word(&info, offset_of!(libc::rusage_info_v4, ri_resident_size))?,
            // A long that is never negative; macOS gives the largest resident set in bytes there,
            // where Linux gives kilobytes.
            word(&usage, offset_of!(libc::rusage, ru_maxrss))?,
        ])
    }
}

/// The counters of [`mac`], on macOS only.
fn mac_counters() -> Option<[u64; 3]> {
    #[cfg(target_os = "macos")]
    return mac::counters();
    #[cfg(not(target_os = "macos"))]
    None
}

/// What this process has read so far: every read call, whatever thread made it. macOS counts only
/// what came from storage, so there it leaves out what the file cache gave.
fn process_reads() -> Option<Reads> {
    reads_of("/proc/self/io")
        .or_else(|| {
            mac_counters().map(|[bytes, ..]| Reads {
                bytes,
                calls: None,
                look: 0,
            })
        })
        .or_else(|| {
            // Another process looks, so it costs this one nothing.
            windows_counters().map(|[calls, bytes, ..]| Reads {
                bytes,
                calls: Some(calls),
                look: 0,
            })
        })
}

/// What the calling thread has read so far. Only Linux counts by thread.
fn thread_reads() -> Option<Reads> {
    reads_of("/proc/thread-self/io")
}

/// What was read between `before` and now, without what the look at `before` read.
fn read_since(now: fn() -> Option<Reads>, before: Option<Reads>) -> Option<Reads> {
    let (before, now) = (before?, now()?);
    Some(Reads {
        bytes: now.bytes - before.bytes - before.look,
        calls: now
            .calls
            .zip(before.calls)
            .map(|(now, calls)| now - calls - u64::from(before.look > 0)),
        look: 0,
    })
}

/// How long the administrator's side may take to start the trace, and to read it after the run.
const TRACE_START: Duration = Duration::from_secs(120);
const TRACE_READ: Duration = Duration::from_secs(1800);

/// What the control reads and writes: numbers that nothing else asks for in one call.
const CONTROL_READ: u64 = 5003;
const CONTROL_WRITE: u64 = 777;
const CONTROL_OTHER_THREAD: u64 = 7001;

/// A trace of every file operation of this process, made by an administrator of the machine:
/// on Windows `-Trace` of `tools/wintest.ps1`, with the provider Microsoft-Windows-Kernel-File; on
/// macOS `tools/mactrace.sh`, which runs `fs_usage` as root.
///
/// The two sides talk through files in one folder: `<process>.start` asks for the trace and
/// `<process>.started` says that it runs; `<process>.stop` ends it. On Windows `<process>.json` is
/// then what it held. On macOS `<process>.stopped` says that `fs_usage` has ended, and this side
/// reads what it printed, `<process>.trace` and `<process>.errors` ([`fs_usage_phases`]).
/// A thread of this process has no name there that the standard library could ask for, so
/// the thread of the window shows itself: it opens files that do not exist ([`IoTrace::mark`]).
/// The trace has the name and the thread of each open, so the marks also say where each phase
/// begins and ends. Outside of a phase nothing is counted.
struct IoTrace {
    folder: PathBuf,
    scratch: tempfile::TempDir,
}

impl IoTrace {
    /// Starts the trace, where the environment names a folder for it.
    fn start() -> Option<IoTrace> {
        let folder = std::env::var_os("FASTTAGGER_SCALE_IO_TRACE").filter(|value| !value.is_empty())?;
        let trace = IoTrace {
            folder: PathBuf::from(folder),
            scratch: tempfile::tempdir().expect("a temporary folder"),
        };
        trace.ask("start", "started", TRACE_START);
        // A trace that shows nothing would look like a thread that does nothing. So the thread
        // reads and writes what is known, before and after what is judged, while another thread
        // reads something else.
        trace.control("control before");
        Some(trace)
    }

    /// Leaves a request and waits for the answer to it.
    fn ask(&self, request: &str, answer: &str, limit: Duration) -> String {
        let process = std::process::id();
        std::fs::write(self.folder.join(format!("{process}.{request}")), "").expect("the trace can be asked for");
        let answer = self.folder.join(format!("{process}.{answer}"));
        let failed = self.folder.join(format!("{process}.failed"));
        let deadline = Instant::now() + limit;
        loop {
            let failure = std::fs::read_to_string(&failed).ok();
            assert_eq!(failure, None, "the trace of the file operations failed");
            if answer.exists() {
                return std::fs::read_to_string(&answer).expect("the answer can be read");
            }
            assert!(
                Instant::now() < deadline,
                "no answer to {request:?} from the trace of the file operations"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// One open of a file that does not exist, for the trace to hold its name.
    fn mark(&self, what: &str, phase: &str) {
        let name = format!("fasttagger-scale-{}-{what}-{phase}", std::process::id());
        assert!(std::fs::File::open(self.scratch.path().join(name)).is_err());
    }

    fn begin(&self, phase: &str) {
        self.mark("begin", phase);
    }

    fn end(&self, phase: &str) {
        self.mark("end", phase);
    }

    fn control(&self, phase: &str) {
        let known = |name: &str, bytes: u64| {
            let file = self.scratch.path().join(name);
            let bytes = usize::try_from(bytes).unwrap();
            std::fs::write(&file, vec![0; bytes]).expect("the control can be written");
            (file, vec![0; bytes])
        };
        let read = |(file, mut buffer): (PathBuf, Vec<u8>)| {
            let mut file = std::fs::File::open(file).expect("the control is there");
            file.read_exact(&mut buffer).expect("the control can be read");
        };
        let own = known("own", CONTROL_READ);
        let other = known("other", CONTROL_OTHER_THREAD);
        let mut written = std::fs::File::create(self.scratch.path().join("written")).expect("a new file");
        self.begin(phase);
        std::thread::scope(|scope| {
            scope.spawn(|| read(other));
        });
        read(own);
        written
            .write_all(&vec![0; usize::try_from(CONTROL_WRITE).unwrap()])
            .expect("the control can be written");
        self.end(phase);
    }

    /// Ends the trace and gives what it held: for each phase the operations of the thread of the
    /// window and those of the whole process. The trace must be whole, and the controls in it
    /// must be what was done. In the phases that are judged, the thread used no file.
    fn finish(self, judged: &[&str]) -> serde_json::Value {
        self.control("control after");
        let mut held = if cfg!(target_os = "macos") {
            self.fs_usage()
        } else {
            let text = self.ask("stop", "json", TRACE_READ);
            let held: serde_json::Value = serde_json::from_str(&text).expect("what the trace held is JSON");
            assert_eq!(held["events_lost"], 0, "the trace is not whole: {held:#}");
            assert_eq!(held["buffers_lost"], 0, "the trace is not whole: {held:#}");
            assert!(count(&held, "buffers_written") > 0, "the trace is not whole: {held:#}");
            held
        };
        let phases = held["phases"].as_object().expect("the trace has phases").clone();
        for phase in ["control before", "control after"] {
            let control = &phases[phase];
            let own = &control["window_thread"];
            assert_eq!(
                (count(own, "read_calls"), count(own, "read_bytes")),
                (1, CONTROL_READ),
                "{phase}: {control:#}"
            );
            assert_eq!(
                (count(own, "write_calls"), count(own, "write_bytes")),
                (1, CONTROL_WRITE),
                "{phase}: {control:#}"
            );
            assert!(
                count(&control["process"], "read_bytes") >= CONTROL_READ + CONTROL_OTHER_THREAD,
                "{phase}: {control:#}"
            );
        }
        // Between the controls the thread reads and writes nothing, and opens, lists or asks for
        // nothing either: those wait for the disk as well.
        for phase in judged {
            let found = &phases[*phase];
            for what in [
                "read_calls",
                "read_bytes",
                "write_calls",
                "write_bytes",
                "opens",
                "other_operations",
            ] {
                assert_eq!(
                    count(&found["window_thread"], what),
                    0,
                    "the thread of the window used a file while {phase}: {found:#}"
                );
            }
        }
        held["note"] = if cfg!(target_os = "macos") {
            "file operations that fs_usage -w -f filesys traced (as root, tools/mactrace.sh) between two marks of the thread that runs the window: its own and those of every thread of the process. A read or write call counts with the bytes that it gave. Not judged: paging (page-ins and page-outs of memory, the program's code among them), anonymous_maps (mmap of memory that is no file), and disk_reads and disk_writes (what went to the storage device, counted for the thread of the window only: fs_usage shows those of every process). Everything else that fs_usage shows of the thread counts as an open or as one of other_operations. The controls are known calls of that thread, beside a read of another thread; the test fails when they are not found exactly, when fs_usage reported anything (such as a buffer overrun, where events are lost) or when a line of it is not understood.".into()
        } else {
            "file operations that the kernel traced (Microsoft-Windows-Kernel-File) between two marks of the thread that runs the window: its own and those of every thread of the process. A call counts with the bytes that were asked for. paging is what the system reads or writes by itself to bring in or save memory of mapped files, the program's code among them: no read or write call, so not judged. The controls are known calls of that thread, beside a read of another thread; the test fails when they are not found exactly or the trace lost an event.".into()
        };
        held
    }

    /// Ends the trace of `fs_usage` (macOS) and reads what it printed. The trace must be whole:
    /// `fs_usage` reported nothing, every line of it is understood, and it holds events of this process.
    fn fs_usage(&self) -> serde_json::Value {
        let ended = self.ask("stop", "stopped", TRACE_READ);
        let process = std::process::id();
        let trace = self.folder.join(format!("{process}.trace"));
        let errors = self.folder.join(format!("{process}.errors"));
        let printed = std::fs::File::open(&trace).expect("what fs_usage printed");
        let trace_bytes = printed.metadata().map(|found| found.len()).unwrap_or_default();
        let mut held = fs_usage_phases(std::io::BufReader::new(printed), process);
        let reported = std::fs::read_to_string(&errors).expect("what fs_usage reported");
        held["ended"] = ended.into();
        held["errors"] = reported.clone().into();
        held["buffer_overruns"] = reported.matches("buffer overrun").count().into();
        held["trace_bytes"] = trace_bytes.into();
        assert!(
            reported.trim().is_empty(),
            "the trace is not whole: fs_usage reported {reported:?}"
        );
        assert_eq!(
            count(&held, "lines_not_understood"),
            0,
            "lines of fs_usage that are not understood: {:#}",
            held["first_lines_not_understood"]
        );
        assert!(count(&held, "events_of_the_process") > 0, "the trace is empty");
        // The lines may name the account; only their count is kept. The trace takes gigabytes.
        if let Some(held) = held.as_object_mut() {
            held.remove("first_lines_not_understood");
        }
        std::fs::remove_file(&trace).expect("the trace can be removed");
        std::fs::remove_file(&errors).expect("the trace can be removed");
        held
    }
}

/// What a line of `fs_usage -w` is: a call of a thread of the traced process, the storage device's
/// work for one, or memory that is paged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Traced {
    Read(u64),
    Write(u64),
    Open,
    Paging,
    DiskRead(u64),
    DiskWrite(u64),
    AnonymousMap,
    Other,
}

/// The counters of one thread or of the process in one phase.
const TRACED_COUNTS: [&str; 12] = [
    "read_calls",
    "read_bytes",
    "write_calls",
    "write_bytes",
    "opens",
    "other_operations",
    "paging",
    "anonymous_maps",
    "disk_reads",
    "disk_read_bytes",
    "disk_writes",
    "disk_write_bytes",
];

type TracedCounts = std::collections::BTreeMap<&'static str, u64>;

fn add_traced(counts: &mut TracedCounts, traced: Traced) {
    let mut add = |name: &'static str, by: u64| *counts.entry(name).or_default() += by;
    match traced {
        Traced::Read(bytes) => {
            add("read_calls", 1);
            add("read_bytes", bytes);
        }
        Traced::Write(bytes) => {
            add("write_calls", 1);
            add("write_bytes", bytes);
        }
        Traced::Open => add("opens", 1),
        Traced::Paging => add("paging", 1),
        Traced::AnonymousMap => add("anonymous_maps", 1),
        Traced::DiskRead(bytes) => {
            add("disk_reads", 1);
            add("disk_read_bytes", bytes);
        }
        Traced::DiskWrite(bytes) => {
            add("disk_writes", 1);
            add("disk_write_bytes", bytes);
        }
        Traced::Other => add("other_operations", 1),
    }
}

/// The name of the call and the thread of a line of `fs_usage -w`, which is printed as
/// `HH:MM:SS.uuuuuu  <call> <its arguments> <path> <elapsed> [W] <command>.<thread>`.
fn fs_usage_line(line: &str) -> Option<(&str, u64)> {
    let mut words = line.split_whitespace();
    let time = words.next()?.as_bytes();
    let is_time = time.len() == 15
        && time.iter().enumerate().all(|(at, byte)| match at {
            2 | 5 => *byte == b':',
            8 => *byte == b'.',
            _ => byte.is_ascii_digit(),
        });
    let call = words.next()?;
    let (_, thread) = words.next_back()?.rsplit_once('.')?;
    if !is_time || !thread.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some((call, thread.parse().ok()?))
}

/// What kind of operation a line of `fs_usage -w -f filesys` is, by the name of its call. A call
/// that returns a count of bytes shows it as `B=0x<hex>`; a failed one shows its error instead.
fn fs_usage_kind(call: &str, line: &str) -> Traced {
    let bytes = || {
        line.split_whitespace()
            .find_map(|word| word.strip_prefix("B=0x"))
            .and_then(|hex| u64::from_str_radix(hex, 16).ok())
            .unwrap_or_default()
    };
    // The storage device's own work has its kind in brackets: RdData[S], WrMeta[A], PgIn[AT2] ...
    if call.contains('[') && call.ends_with(']') {
        return if call.starts_with("Wr") || call.starts_with("PgOut") {
            Traced::DiskWrite(bytes())
        } else {
            Traced::DiskRead(bytes())
        };
    }
    match call {
        "read" | "pread" | "readv" | "preadv" => Traced::Read(bytes()),
        "write" | "pwrite" | "writev" | "pwritev" | "guarded_write_np" | "guarded_pwrite_np" | "guarded_writev_np" => {
            Traced::Write(bytes())
        }
        "open" | "openat" | "open_extended" | "open_dprotected" | "guarded_open_np" | "guarded_open_dprotected_np" => {
            Traced::Open
        }
        "mmap" if line.split_whitespace().any(|word| word == "F=-1") => Traced::AnonymousMap,
        _ if call.starts_with("PAGE_IN") || call.starts_with("PAGE_OUT") => Traced::Paging,
        _ => Traced::Other,
    }
}

/// What `fs_usage -w -f filesys <process>` printed, by phase: for each, the operations of the
/// thread that left the marks ([`IoTrace::mark`]) and those of every thread of the process. The
/// same JSON as the trace of Windows gives, with the counters of [`TRACED_COUNTS`].
fn fs_usage_phases(mut printed: impl std::io::BufRead, process: u32) -> serde_json::Value {
    struct Phase {
        name: String,
        own: TracedCounts,
        all: TracedCounts,
        calls: Vec<String>,
    }
    let fresh = || -> TracedCounts { TRACED_COUNTS.iter().map(|name| (*name, 0)).collect() };
    let mark = format!("fasttagger-scale-{process}-");
    let mut phases = serde_json::Map::new();
    let mut phase: Option<Phase> = None;
    let mut thread = None;
    let (mut events, mut not_understood, mut first_not_understood) = (0_u64, 0_u64, Vec::new());
    let mut bytes = Vec::new();
    loop {
        bytes.clear();
        let length = printed.read_until(b'\n', &mut bytes).expect("the trace can be read");
        if length == 0 {
            break;
        }
        let text = String::from_utf8_lossy(&bytes);
        let line = text.trim_end();
        if line.is_empty() {
            continue;
        }
        let Some((call, id)) = fs_usage_line(line) else {
            not_understood += 1;
            if first_not_understood.len() < 3 {
                first_not_understood.push(line.chars().take(300).collect::<String>());
            }
            continue;
        };
        let kind = fs_usage_kind(call, line);
        let disk = matches!(kind, Traced::DiskRead(_) | Traced::DiskWrite(_));
        events += u64::from(!disk);
        // A mark is an open of a file that is not there. Its name ends the path, which fs_usage
        // follows with at least two spaces.
        let marked = line.find(&mark).map(|at| &line[at + mark.len()..]).and_then(|rest| {
            let (begins, rest) = match rest.strip_prefix("begin-") {
                Some(rest) => (true, rest),
                None => (false, rest.strip_prefix("end-")?),
            };
            Some((begins, rest.split("  ").next().unwrap_or_default().trim()))
        });
        if let (Traced::Open, Some((begins, name))) = (kind, marked) {
            assert_eq!(*thread.get_or_insert(id), id, "two threads left marks");
            if begins {
                assert!(
                    phase.is_none() && !phases.contains_key(name),
                    "the phase {name:?} begins at a wrong place"
                );
                phase = Some(Phase {
                    name: name.to_string(),
                    own: fresh(),
                    all: fresh(),
                    calls: Vec::new(),
                });
            } else {
                let ended = phase.take();
                assert!(
                    ended.as_ref().is_some_and(|ended| ended.name == name),
                    "the phase {name:?} ends at a wrong place"
                );
                if let Some(ended) = ended {
                    phases.insert(
                        ended.name,
                        serde_json::json!({
                            "window_thread": ended.own,
                            "process": ended.all,
                            "calls_of_window_thread": ended.calls,
                        }),
                    );
                }
            }
            continue;
        }
        let Some(phase) = phase.as_mut() else {
            continue;
        };
        if !disk {
            add_traced(&mut phase.all, kind);
        }
        if thread == Some(id) {
            add_traced(&mut phase.own, kind);
            // Only the last part of a name: the rest may name an account.
            if phase.calls.len() < 20 {
                let file = line
                    .rsplit_once('/')
                    .map(|(_, file)| file.split("  ").next().unwrap_or_default());
                phase
                    .calls
                    .push(format!("{call} {}", file.unwrap_or_default()).trim_end().to_string());
            }
        }
    }
    assert!(
        phase.is_none(),
        "the phase {:?} does not end",
        phase.map(|phase| phase.name)
    );
    assert!(thread.is_some(), "the trace holds no mark");
    serde_json::json!({
        "window_thread_id": thread,
        "events_of_the_process": events,
        "lines_not_understood": not_understood,
        "first_lines_not_understood": first_not_understood,
        "phases": phases,
    })
}

/// [`fs_usage_phases`] on lines as `fs_usage -w -f filesys` prints them (the formats of its
/// `format_print`), so that what it counts is known before a Mac relies on it: a mark, the
/// controls of two threads, what is not judged, a failed read, and lines that are no event.
fn check_the_reader_of_fs_usage() {
    let line = |call: &str, arguments: &str, path: &str, thread: u64| {
        format!("12:00:00.000123  {call:<17}{arguments:<24}   {path:<120}   0.000010   scale-1a2b3c4d.{thread}\n")
    };
    let folder = "/private/var/folders/xy/abc/T/.tmpQ1w2E3";
    let mark = |what: &str, thread: u64| {
        line(
            "open",
            "      [  2] (R_____)",
            &format!("{folder}/fasttagger-scale-4242-{what}"),
            thread,
        )
    };
    let printed = [
        line("stat64", "      [  2]", &format!("{folder}/4242.started"), 77),
        mark("begin-control before", 77),
        line("open", " F=4      (R_____)", &format!("{folder}/other"), 78),
        line("read", " F=4  B=0x1b59", "", 78),
        line("open", " F=3      (R_____)", &format!("{folder}/own"), 77),
        line("read", " F=3  B=0x138b", "", 77),
        line("write", " F=5  B=0x309", "", 77),
        line("mmap", " F=-1  A=0x104000000", "", 77),
        line("PAGE_IN_FILE", "      A=0x0102345000", "/usr/lib/dyld", 77),
        line(
            "RdData[S]",
            " D=0x0012abcd  B=0x4000 /dev/disk3s5",
            &format!("{folder}/own"),
            77,
        ),
        line("close", " F=3", "", 77),
        mark("end-control before", 77),
        "\n".to_string(),
        mark("begin-browsing", 77),
        line("pread", " F=9  B=0x40000    O=0x00000000", "", 78),
        line("read", " F=9[  9]", "", 78),
        line("mmap", " F=-1  A=0x105000000", "", 77),
        mark("end-browsing", 77),
        mark("begin-tagging", 77),
        line("read", " F=11[ 35]", "", 77),
        line("fstat64", " F=11", "", 77),
        mark("end-tagging", 77),
        "fs_usage: something that is no event\n".to_string(),
    ]
    .concat();
    let held = fs_usage_phases(printed.as_bytes(), 4242);
    let phases = &held["phases"];
    let counted = |phase: &str, of: &str, names: &[&str]| -> Vec<u64> {
        names.iter().map(|name| count(&phases[phase][of], name)).collect()
    };
    let calls = [
        "read_calls",
        "read_bytes",
        "write_calls",
        "write_bytes",
        "opens",
        "other_operations",
    ];
    assert_eq!(held["window_thread_id"], 77, "{held:#}");
    assert_eq!(
        counted("control before", "window_thread", &calls),
        [1, 5003, 1, 777, 1, 1],
        "{held:#}"
    );
    assert_eq!(
        counted(
            "control before",
            "window_thread",
            &["paging", "anonymous_maps", "disk_reads", "disk_read_bytes"]
        ),
        [1, 1, 1, 16384],
        "{held:#}"
    );
    assert_eq!(
        counted("control before", "process", &calls),
        [2, 12004, 1, 777, 2, 1],
        "{held:#}"
    );
    assert_eq!(count(&phases["control before"]["process"], "disk_reads"), 0, "{held:#}");
    assert_eq!(counted("browsing", "window_thread", &calls), [0; 6], "{held:#}");
    assert_eq!(count(&phases["browsing"]["process"], "read_calls"), 2, "{held:#}");
    assert_eq!(count(&phases["browsing"]["process"], "read_bytes"), 0x40000, "{held:#}");
    assert_eq!(
        counted("tagging", "window_thread", &calls),
        [1, 0, 0, 0, 0, 1],
        "{held:#}"
    );
    assert_eq!(
        phases["tagging"]["calls_of_window_thread"],
        serde_json::json!(["read", "fstat64"])
    );
    assert_eq!(phases["control before"]["calls_of_window_thread"][0], "open own");
    assert_eq!(count(&held, "events_of_the_process"), 20, "{held:#}");
    assert_eq!(count(&held, "lines_not_understood"), 1, "{held:#}");
}

fn count(of: &serde_json::Value, what: &str) -> u64 {
    of[what].as_u64().expect("a number of the trace")
}

/// The memory that this process holds, in kilobytes: its peak and what it is now. On Linux the
/// resident set of `/proc/self/status`, on Windows the working set, on macOS the resident set of
/// `getrusage` and `proc_pid_rusage`.
fn memory_kb() -> (Option<u64>, Option<u64>) {
    if let Some([_, now, peak]) = mac_counters() {
        return (Some(peak / 1024), Some(now / 1024));
    }
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let line = |name: &str| -> Option<u64> {
        status
            .lines()
            .find_map(|line| line.strip_prefix(name))
            .and_then(|value| value.trim().trim_end_matches("kB").trim().parse().ok())
    };
    match windows_counters() {
        Some([_, _, now, peak]) => (Some(peak / 1024), Some(now / 1024)),
        None => (line("VmHWM:"), line("VmRSS:")),
    }
}

fn millis(duration: Duration) -> f64 {
    (duration.as_secs_f64() * 10_000.0).round() / 10.0
}

/// The median, the 95th percentile and the largest of some durations, in milliseconds.
fn spread(mut durations: Vec<Duration>) -> serde_json::Value {
    durations.sort();
    let at = |share: f64| {
        let index = ((durations.len() as f64 - 1.0) * share).round() as usize;
        durations.get(index).copied().map_or(0.0, millis)
    };
    serde_json::json!({ "count": durations.len(), "median_ms": at(0.5), "p95_ms": at(0.95), "max_ms": at(1.0) })
}

/// The window without a display: the frames that it would draw, up to their triangles.
struct Window(egui_kittest::Harness<'static, App>);

impl Window {
    fn app(&self) -> &App {
        self.0.state()
    }

    /// A frame, up to its triangles: what is left is the graphics card's.
    fn turn(&mut self) {
        self.0.step();
        let shapes = self.0.output().shapes.clone();
        assert!(!self.0.ctx.tessellate(shapes, 1.0).is_empty());
    }

    fn until(&mut self, what: &str, done: impl Fn(&App) -> bool) -> Vec<Duration> {
        let started = Instant::now();
        let mut turns = Vec::new();
        loop {
            let turn = Instant::now();
            self.turn();
            turns.push(turn.elapsed());
            if done(self.app()) {
                return turns;
            }
            assert!(
                started.elapsed() < WAIT,
                "{what}: {:?} {:?}",
                self.app().folder_status(),
                self.app().notices()
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn turn_for(&mut self, time: Duration) {
        let started = Instant::now();
        while started.elapsed() < time {
            self.turn();
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Clicks the element of this name; the time is from the click to the frame that shows what it did.
    fn click(&mut self, label: &str) -> Duration {
        let started = Instant::now();
        self.0.get_by_label(label).click();
        for _ in 0..2 {
            self.turn();
        }
        let took = started.elapsed();
        // What it opened is laid out.
        self.turn();
        took
    }

    /// Clicks the button of this name, where a label of the same text is on the page too.
    fn press(&mut self, label: &str) -> Duration {
        let started = Instant::now();
        self.0.get_by_role_and_label(egui::Role::Button, label).click();
        for _ in 0..2 {
            self.turn();
        }
        started.elapsed()
    }

    /// Types into the entry box of this name.
    fn type_into(&mut self, label: &str, text: &str) {
        self.click(label);
        self.0.event(egui::Event::Text(text.to_string()));
        self.turn();
    }

    /// Presses a key; the time is from the key to the frame that shows it.
    fn key(&mut self, modifiers: Modifiers, key: Key) -> Duration {
        let started = Instant::now();
        self.0.key_press_modifiers(modifiers, key);
        self.turn();
        started.elapsed()
    }
}

/// How many keywords the list has.
const LIST_KEYWORDS: usize = 2000;
/// How many values each list of the MultiTagger has.
const LIST_VALUES: usize = 400;

/// The C library of Linux (glibc) reads `/proc/sys/vm/overcommit_memory`, one byte, once for the
/// process, when it first gives memory of a thread's own heap back to the system, on the thread that
/// frees it (seen with strace). That can be the window's thread in any phase, and is no read of
/// FastTagger's. A thread of its own makes it happen here, before anything is counted.
fn settle_the_allocator() {
    let freed = std::thread::spawn(|| {
        // Smaller blocks than the allocator gives a mapping of its own, so they are of the heap.
        let blocks: Vec<Vec<u8>> = (0..256)
            .map(|block| vec![u8::try_from(block % 251).unwrap_or(1); 64 * 1024])
            .collect();
        blocks.iter().map(|block| usize::from(block[0])).sum::<usize>()
    })
    .join();
    assert!(freed.is_ok(), "the thread ends");
}

fn main() {
    settle_the_allocator();
    check_the_reader_of_fs_usage();
    let count: u32 = std::env::var("FASTTAGGER_SCALE_COUNT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(1000);
    let report_file = std::env::var_os("FASTTAGGER_SCALE_REPORT").filter(|value| !value.is_empty());
    let profile = match std::env::var("FASTTAGGER_SCALE_PROFILE").as_deref() {
        Ok("camera") => Profile::Camera,
        Ok("plain") | Err(_) => Profile::Plain,
        Ok(other) => {
            eprintln!("FASTTAGGER_SCALE_PROFILE is \"plain\" or \"camera\", not \"{other}\"");
            std::process::exit(2);
        }
    };

    // The photos: every tenth one has keywords. Making them is not part of the measurement.
    let photos = tempfile::tempdir().expect("a temporary folder");
    let data = tempfile::tempdir().expect("a temporary folder");
    let started = Instant::now();
    let mut folder_bytes = 0_u64;
    let (width, height) = profile.size();
    for i in 1..=count {
        let mut spec = synth::JpegSpec {
            width,
            height,
            seed: i,
            ..synth::JpegSpec::default()
        };
        if profile == Profile::Camera {
            let thumbnail = synth::jpeg(&synth::JpegSpec {
                width: 160,
                height: 120,
                seed: i,
                ..synth::JpegSpec::default()
            })
            .unwrap();
            spec.segments
                .push(synth::exif_segment(1 + (i % 8) as u16, Some(&thumbnail)).unwrap());
        }
        if i % 10 == 0 {
            let serial = format!("serial {i}");
            spec.segments
                .push(synth::xmp_segment(&synth::xmp_packet(&["synthetic", &serial])).unwrap());
        }
        let bytes = synth::jpeg(&spec).unwrap();
        folder_bytes += bytes.len() as u64;
        std::fs::write(photos.path().join(format!("IMG_{i:05}.jpg")), bytes).unwrap();
    }
    let generated = started.elapsed();
    // The keyword lists of the users are of this size.
    let list = data.path().join("list.txt");
    let words: String = (0..LIST_KEYWORDS / 10)
        .map(|group| {
            let words: String = (0..9).map(|word| format!("\tword {group} {word}\n")).collect();
            format!("group {group}\n{words}")
        })
        .collect();
    std::fs::write(&list, words).unwrap();
    // And the lists of the MultiTagger: five long ones.
    let mut lists = "[MWG:KEYWORDS]\n".to_string();
    for list in 0..5 {
        lists.push_str(&format!(" [list {list}]\n"));
        (0..LIST_VALUES).for_each(|value| lists.push_str(&format!("  value {list} {value}\n")));
    }
    std::fs::write(data.path().join("multikeywords.txt"), lists).unwrap();
    {
        let mut engine = Engine::open(data.path()).expect("the store is made");
        let settings = Settings {
            keyword_files: vec![KeywordFileSetting {
                path: list.to_string_lossy().into_owned(),
                active: true,
            }],
            ..Settings::default()
        };
        let fields = engine.fields().to_vec();
        engine
            .save_configuration(fields, settings, "user")
            .expect("the list is in the settings");
    }

    // The file of the Command Builder's export and import.
    let csv = data.path().join("photos.csv");
    let chosen = csv.clone();
    let config = AppConfig {
        worker: WorkerConfig {
            data_dir: data.path().to_path_buf(),
            fpt_folder: None,
            home_trash: None,
            settings_file: None,
        },
        pick_folder: Box::new(|_, _| unreachable!("no folder dialog is opened")),
        pick_file: Box::new(move |request, done| match request {
            FileRequest::ExportCsv | FileRequest::ImportCsv => done(Some(chosen.clone())),
            _ => unreachable!("no other file dialog is opened"),
        }),
        initial_folder: None,
        #[cfg(feature = "ui-test")]
        photo_root: None,
        watch: None,
    };
    let mut window = Window(
        egui_kittest::Harness::builder()
            .with_size(egui::vec2(1280.0, 860.0))
            .with_max_steps(64)
            .allow_missing_glyphs()
            .build_eframe(|created| App::new(config, &created.egui_ctx).expect("the window is made")),
    );
    window.until("the engine", App::is_ready);
    let report = measure(&mut window, photos.path(), count, folder_bytes, profile, &csv);
    let report = serde_json::json!({
        "what": "FastTagger Gate A measurement: browsing, selection and thumbnails in the real window, without a display",
        "photos": {
            "count": count,
            "kind": profile.describe(),
            "folder_bytes": folder_bytes,
            "generated_in_ms": millis(generated),
        },
        "build": if cfg!(debug_assertions) { "debug" } else { "release" },
        "window": "1280x860, egui, each frame laid out and turned into triangles; what the graphics card draws is not in it",
        "measured": report,
    });
    println!("{report:#}");
    if let Some(file) = report_file {
        std::fs::write(&file, format!("{report:#}\n")).expect("the report can be written");
    }
    println!("\nscale result: ok ({count} photos)");
}

fn measure(
    window: &mut Window,
    folder: &Path,
    count: u32,
    folder_bytes: u64,
    profile: Profile,
    csv: &Path,
) -> serde_json::Value {
    let total = usize::try_from(count).unwrap();

    // Opening the folder: the listing, the first thumbnail, the first screen, the first panel.
    let process_before = process_reads();
    let opened = Instant::now();
    window.0.state_mut().open_folder(folder);
    window.until("the listing", |app| app.entries().len() == total);
    let listed = opened.elapsed();
    window.until("the first picture", |app| app.has_picture(0));
    let first_picture = opened.elapsed();
    // The first screen is complete when no further picture has arrived for a while; the panel shows
    // the first photo when its fields are there. Both are looked at after every frame.
    let mut pictures = window.app().picture_stats();
    let mut first_screen = opened.elapsed();
    let mut first_panel = None;
    while first_panel.is_none() || opened.elapsed() < first_screen + Duration::from_millis(500) {
        window.turn_for(Duration::from_millis(2));
        let now = window.app().picture_stats();
        if now != pictures {
            pictures = now;
            first_screen = opened.elapsed();
        }
        if first_panel.is_none() && window.app().is_read() {
            first_panel = Some(opened.elapsed());
        }
        assert!(opened.elapsed() < WAIT, "the panel shows no photo");
    }
    let first_panel = first_panel.unwrap_or_default();
    let read_on_open = read_since(process_reads, process_before);
    let (columns, rows_on_screen) = window.app().grid_shape();
    let on_screen = window.app().pictures_shown();
    // Pictures are made for the rows on screen and for one more screen below them, not for the
    // folder.
    assert!(on_screen >= columns, "{on_screen} pictures");
    assert!(
        on_screen <= 2 * (rows_on_screen + 1) * columns,
        "{on_screen} pictures for {rows_on_screen} rows of {columns}"
    );
    if total > 4 * on_screen {
        assert!(
            !window.app().has_picture(total - 1),
            "the last photo was decoded unasked"
        );
    }
    // No photo that is not near the screen is read: browsing never reads the folder's contents
    // (SPEC.md §11.1). With an embedded thumbnail the head is read first; the picture of the size of
    // the cell then takes the whole file. That is judged where read calls are counted: what came from
    // storage (macOS) leaves out the photos that the file cache still holds since they were made.
    if let (Profile::Camera, Some(read @ Reads { calls: Some(_), .. })) = (profile, read_on_open) {
        let largest = 2 * on_screen as u64 * (HEAD + folder_bytes / u64::from(count)) + 1024 * 1024;
        assert!(
            read.bytes <= largest,
            "{} bytes were read for {on_screen} pictures",
            read.bytes
        );
    }

    // The keywords of the folder's photos are suggested, as FPT's are when a folder opens (SPEC.md
    // §3.2). They are read when the pictures have had nothing to do for a while, so after the open and
    // not in it: how long that takes and what it reads.
    let collect_before = process_reads();
    let collecting = Instant::now();
    window.until("the keywords of the folder are collected", App::keywords_collected);
    let collected = collecting.elapsed();
    let collected_after_open = opened.elapsed();
    let read_collecting = read_since(process_reads, collect_before);
    let suggested = window.app().suggested().unwrap_or_default();
    let last = format!("serial {}", count / 10 * 10);
    for keyword in ["synthetic", "serial 10", &last] {
        assert!(
            suggested.iter().any(|known| known == keyword),
            "{keyword:?} is not suggested: {} keywords are",
            suggested.len()
        );
    }

    // Browsing with the keys. Each key press is timed until its frame is there, and the thread
    // of the window is watched for reads.
    window.key(Modifiers::NONE, Key::Escape);
    window.turn();
    let trace = IoTrace::start();
    let begin = |phase| trace.iter().for_each(|trace| trace.begin(phase));
    let end = |phase| trace.iter().for_each(|trace| trace.end(phase));
    let thread_before = thread_reads();
    begin("browsing");
    let mut frames = Vec::new();
    for step in 0..300 {
        frames.push(window.key(Modifiers::NONE, Key::ArrowDown));
        assert_eq!(window.app().selection().len(), 1);
        if step % 50 == 49 {
            // Now and then the user stops, and the pictures catch up.
            window.turn_for(Duration::from_millis(200));
        }
    }
    let at = window.app().selection()[0];
    assert_eq!(at, (300 * columns).min((total - 1) / columns * columns));
    for _ in 0..40 {
        frames.push(window.key(Modifiers::NONE, Key::PageDown));
    }
    for _ in 0..40 {
        frames.push(window.key(Modifiers::NONE, Key::PageUp));
    }
    let key_frames = spread(frames);
    // The end of the folder: the jump is at once, and its pictures follow.
    let jumped = Instant::now();
    window.key(Modifiers::NONE, Key::End);
    assert_eq!(window.app().selection(), [total - 1]);
    let end_selected = jumped.elapsed();
    window.until("the last picture", |app| app.has_picture(total - 1));
    let end_picture = jumped.elapsed();
    window.until("the panel follows", |app| {
        app.is_read() && app.selection() == [total - 1]
    });
    let end_panel = jumped.elapsed();
    end("browsing");
    let browsing_thread = read_since(thread_reads, thread_before);
    if let Some(read) = browsing_thread {
        assert_eq!(
            (read.calls, read.bytes),
            (Some(0), 0),
            "the thread of the window read from a file while browsing"
        );
    }

    // Everything selected: the selection is there at once; reading every photo takes its time
    // in the worker while the window keeps drawing.
    let thread_before = thread_reads();
    begin("selecting");
    let selected = Instant::now();
    window.key(Modifiers::COMMAND, Key::A);
    assert_eq!(window.app().selection().len(), total);
    let all_selected = selected.elapsed();
    let turns_while_reading = spread(window.until("every photo is read", App::is_read));
    let all_read = selected.elapsed();

    // A long read is given up for a newer selection: select everything again and move on.
    window.key(Modifiers::NONE, Key::Home);
    window.until("the first photo is read", App::is_read);
    window.key(Modifiers::COMMAND, Key::A);
    window.turn_for(Duration::from_millis(300));
    let moved_on = Instant::now();
    window.key(Modifiers::NONE, Key::Home);
    assert_eq!(window.app().selection(), [0]);
    window.until("the newer selection is read", App::is_read);
    let newer_selection = moved_on.elapsed();
    assert!(
        newer_selection < Duration::from_secs(20),
        "the newer selection waited for the long read"
    );
    end("selecting");
    let selecting_thread = read_since(thread_reads, thread_before);
    if let Some(read) = selecting_thread {
        assert_eq!(
            (read.calls, read.bytes),
            (Some(0), 0),
            "the thread of the window read from a file"
        );
    }

    // Another program adds a photo at the start of the folder: it is listed, and everything the
    // window holds moves by one place, while the window keeps drawing and reads nothing.
    let added = folder.join("IMG_00000.jpg");
    let scratch = folder.join("IMG_00000.tmp");
    std::fs::copy(folder.join("IMG_00001.jpg"), &scratch).unwrap();
    let thread_before = thread_reads();
    std::fs::rename(&scratch, &added).unwrap();
    begin("the folder changes");
    let came = Instant::now();
    let turns = window.until("the new photo", |app| {
        app.entries().len() == total + 1 && app.has_picture(0)
    });
    let change_shown = came.elapsed();
    assert_eq!(window.app().entries()[0].path, added);
    assert_eq!(
        window.app().selection(),
        [1],
        "the first photo of before is still selected"
    );
    let change_turns = spread(turns);
    end("the folder changes");
    let change_thread = read_since(thread_reads, thread_before);
    if let Some(read) = change_thread {
        assert_eq!(
            (read.calls, read.bytes),
            (Some(0), 0),
            "the thread of the window read from a file"
        );
    }

    // The work of the users: a keyword is ticked for some photos, Change stages it, and again.
    let thread_before = thread_reads();
    begin("tagging");
    let mut tagging = serde_json::Map::new();
    for (photos, word) in [
        (1, "word 3 1"),
        (12, "word 3 2"),
        (100, "word 3 3"),
        (total + 1, "word 3 4"),
    ] {
        if photos > total + 1 || tagging.contains_key(&photos.to_string()) {
            continue;
        }
        window.key(Modifiers::NONE, Key::Home);
        window.0.state_mut().select_first(photos);
        window.until("the photos are read", App::is_read);
        let ticked = Instant::now();
        window.0.state_mut().tick(word);
        window.turn();
        assert_eq!(window.app().difference().0.len(), 1);
        let tick_shown = ticked.elapsed();
        let pending = window.app().pending_count();
        let changed = Instant::now();
        window.key(Modifiers::COMMAND, Key::S);
        let change_shown = changed.elapsed();
        let wanted = pending + 2 * photos;
        let turns = window.until("it is staged", |app| {
            app.pending_count() == wanted && !app.is_staging() && app.is_read()
        });
        tagging.insert(
            photos.to_string(),
            serde_json::json!({
                "tick_to_its_frame_ms": millis(tick_shown),
                "change_to_its_frame_ms": millis(change_shown),
                "change_to_staged_and_read_again_ms": millis(changed.elapsed()),
                "frames_while_staging": spread(turns),
            }),
        );
    }
    end("tagging");
    let tagging_thread = read_since(thread_reads, thread_before);
    if let Some(read) = tagging_thread {
        assert_eq!(
            (read.calls, read.bytes),
            (Some(0), 0),
            "the thread of the window read from a file"
        );
    }
    // Inspect with every photo: one keyword is replaced everywhere, the table is sorted, and the changes
    // are staged. The thread of the window reads nothing, and the window keeps drawing.
    window.key(Modifiers::COMMAND, Key::A);
    window.until("every photo is read again", App::is_read);
    let thread_before = thread_reads();
    begin("inspecting");
    window.click("Menu");
    let opened = Instant::now();
    window.click("Inspect Metadata");
    let page_opened = opened.elapsed();
    let mut turns = window.until("the table", |app| {
        app.table_page().is_settled() && app.table_page().row_count() == total + 1
    });
    let table_shown = opened.elapsed();
    window.type_into("Search for", "synthetic;");
    window.type_into("Replace with", "replaced;");
    let keyworded = total / 10;
    let searched = window.click("Search");
    let replaced = window.click("Replace All");
    assert_eq!(window.app().table_page().changed(), keyworded);
    let sorted = window.click("Sort by Keywords");
    window.click("The table");
    let steps: Vec<Duration> = (0..100).map(|_| window.key(Modifiers::NONE, Key::ArrowDown)).collect();
    let key_frames_of_table = spread(steps);
    let changing = Instant::now();
    window.click("Stage the changed cells");
    turns.extend(window.until("the cells are staged", |app| {
        app.table_page().is_settled() && app.table_page().changed() == 0
    }));
    let cells_staged = changing.elapsed();
    turns.extend(window.until("the fresh table", |app| {
        let rows = app.table_page().rows();
        rows.iter().filter(|row| row[1].contains("replaced;")).count() == keyworded
    }));
    window.key(Modifiers::NONE, Key::Escape);
    window.until("the photos are back", App::is_read);
    end("inspecting");
    let inspecting_thread = read_since(thread_reads, thread_before);
    if let Some(read) = inspecting_thread {
        assert_eq!(
            (read.calls, read.bytes),
            (Some(0), 0),
            "the thread of the window read from a file"
        );
    }

    // The MultiTagger (SPEC.md §3.2) with every photo selected and five long lists: a box shows its
    // tick at once, and the tick is staged for every photo.
    let thread_before = thread_reads();
    begin("multitagger");
    window.key(Modifiers::NONE, Key::Home);
    window.until("the first photo is read", App::is_read);
    let opened = Instant::now();
    window.0.state_mut().open_multi_tagger();
    window.turn();
    window.key(Modifiers::COMMAND, Key::A);
    let boxes = |app: &App| app.multi_tagger().map(|multi| multi.boxes.len()).unwrap_or_default();
    let multi_turns = window.until("the boxes of every photo", |app| {
        app.selection().len() == total + 1
            && app.multi_tagger().is_some_and(|multi| multi.settled)
            && boxes(app) > 5 * LIST_VALUES
    });
    let multi_shown = opened.elapsed();
    let pending = window.app().pending_count();
    let ticked = Instant::now();
    window.0.state_mut().tick_box(0, "value 0 0");
    window.turn();
    let tick_of = |app: &App, value: &str| {
        let multi = app.multi_tagger().expect("the MultiTagger is open");
        let found = multi.boxes.into_iter().find(|shown| shown.1 == value);
        found.map(|shown| shown.2)
    };
    assert_eq!(
        tick_of(window.app(), "value 0 0"),
        Some(Tick::Checked),
        "the box shows the tick before it is staged"
    );
    let tick_shown = ticked.elapsed();
    window.0.state_mut().tick_box(1, "value 1 7");
    let wanted = pending + 2 * (total + 1);
    let staging_turns = window.until("both ticks are staged", |app| {
        app.pending_count() == wanted && app.multi_tagger().is_some_and(|multi| multi.settled)
    });
    let both_staged = ticked.elapsed();
    assert_eq!(tick_of(window.app(), "value 1 7"), Some(Tick::Checked));
    end("multitagger");
    let multi_thread = read_since(thread_reads, thread_before);
    if let Some(read) = multi_thread {
        assert_eq!(
            (read.calls, read.bytes),
            (Some(0), 0),
            "the thread of the window read from a file"
        );
    }

    // The Command Builder (SPEC.md §3.4) with every photo: each is checked to its end, all go into a CSV
    // file, a spreadsheet changes the keywords in it, they come back as pending changes, and the names by
    // the date taken are worked out (none is renamed: the photos have no date).
    let thread_before = thread_reads();
    begin("command builder");
    let photos = total + 1;
    let opened = Instant::now();
    window.key(Modifiers::COMMAND, Key::E);
    window.until("the Command Builder", |app| {
        app.page() == Page::Commands && !app.commands().fields().is_empty()
    });
    let builder_opened = opened.elapsed();
    assert_eq!(window.app().commands().photos().len(), photos);
    window.press("Validate");
    let started = Instant::now();
    window.press(&format!("Validate {photos} photos"));
    let mut builder_turns = window.until("every photo is checked", |app| {
        app.commands().validations().is_some() && !app.commands().is_busy()
    });
    let validated = started.elapsed();
    let checks = window.app().commands().validations().unwrap_or_default();
    assert_eq!(checks.len(), photos);
    let good = checks.iter().filter(|check| check.verdict == Verdict::Good).count();
    window.press("Export to CSV");
    let started = Instant::now();
    window.press(&format!("Export {photos} photos…"));
    builder_turns.extend(window.until("the file is written", |app| {
        !app.commands().is_busy() && app.commands().note(Operation::Export).contains("exported")
    }));
    let exported = started.elapsed();
    let said = format!("{photos} photos exported to {}.", csv.display());
    assert_eq!(window.app().commands().note(Operation::Export), said);
    // The export is not read here, and the file that a spreadsheet would make of it is written anew,
    // with other keywords for every tenth photo. A thread of its own does that: this thread is the
    // window's, whose reads are counted and whose file operations are traced.
    let mut text = String::from("SourceFile,Keywords\n");
    for i in 1..=count {
        let path = folder.join(format!("IMG_{i:05}.jpg"));
        let keywords = if i % 10 == 0 {
            format!("from a spreadsheet; serial {i}")
        } else {
            String::new()
        };
        text.push_str(&format!("\"{}\",{keywords}\n", path.display()));
    }
    let csv_bytes = std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let bytes = std::fs::metadata(csv).map(|found| found.len()).unwrap_or_default();
                std::fs::write(csv, text).expect("the spreadsheet's file is written");
                bytes
            })
            .join()
            .expect("the spreadsheet's file is written")
    });
    window.press("Import keywords from CSV");
    let started = Instant::now();
    window.press("Choose a CSV file…");
    builder_turns.extend(window.until("the file is read", |app| {
        app.commands().import().is_some() && !app.commands().is_busy()
    }));
    let import_read = started.elapsed();
    let named = window.app().commands().import().map_or(0, |import| import.photos.len());
    assert_eq!(named, total, "every photo that was generated has its row");
    let pending = window.app().pending_count();
    let started = Instant::now();
    window.press(&format!("Stage for {named} photos"));
    builder_turns.extend(window.until("the keywords of the file are staged", |app| {
        !app.commands().is_busy() && app.commands().note(Operation::Import).starts_with("Staged")
    }));
    let import_staged = started.elapsed();
    window.until("the indicators", |app| app.pending_count() > pending);
    let from_the_file = window.app().pending_count() - pending;
    assert!(from_the_file >= total / 10, "{from_the_file}");
    window.press("Rename by date taken");
    let started = Instant::now();
    builder_turns.extend(window.until("the names", |app| {
        app.commands().renames().is_some() && !app.commands().is_busy()
    }));
    let names_worked_out = started.elapsed();
    window.key(Modifiers::NONE, Key::Escape);
    window.until("the photos are back", App::is_read);
    end("command builder");
    let builder_thread = read_since(thread_reads, thread_before);
    if let Some(read) = builder_thread {
        assert_eq!(
            (read.calls, read.bytes),
            (Some(0), 0),
            "the thread of the window read from a file"
        );
    }
    let command_builder = serde_json::json!({
        "photos": photos,
        "page_opened_ms": millis(builder_opened),
        "validated_ms": millis(validated),
        "good": good,
        "exported_ms": millis(exported),
        "export_bytes": csv_bytes,
        "import_read_ms": millis(import_read),
        "import_staged_ms": millis(import_staged),
        "pending_changes_from_the_file": from_the_file,
        "names_worked_out_ms": millis(names_worked_out),
        "frames": spread(builder_turns),
        "note": "every photo is selected: the check reads each to its end; the export reads what the engine remembers of unchanged photos; the import reads a file of a row for each generated photo, with new keywords for every tenth, and stages them; the names read the head of each photo",
    });
    let inspect = serde_json::json!({
        "photos": total + 1,
        "page_opened_ms": millis(page_opened),
        "table_shown_ms": millis(table_shown),
        "search_ms": millis(searched),
        "replace_all_ms": millis(replaced),
        "cells_replaced": keyworded,
        "sort_ms": millis(sorted),
        "key_to_frame": key_frames_of_table,
        "staged_ms": millis(cells_staged),
        "frames": spread(turns),
        "note": "every photo was read before, so the table comes from what the engine remembers of unchanged photos; a click is a press and a release, each a frame of its own",
    });
    let judged = [
        "browsing",
        "selecting",
        "the folder changes",
        "tagging",
        "inspecting",
        "multitagger",
        "command builder",
    ];
    let traced = match trace {
        Some(trace) => trace.finish(&judged),
        // Where the system counts the reads of a thread, they were judged above.
        None if thread_reads().is_some() => serde_json::Value::Null,
        None => {
            let reason = "this system counts file operations by process only, and no trace of them was asked for (FASTTAGGER_SCALE_IO_TRACE: tools/wintest.sh --scale with an administrator on Windows, sudo tools/mactrace.sh <folder> on macOS)";
            println!("SCALE NOT_RUN: whether the thread of the window uses a file: {reason}");
            serde_json::json!({ "result": "NOT_RUN", "reason": reason })
        }
    };

    let reads = |read: Option<Reads>| match read {
        Some(read) => serde_json::json!({ "bytes": read.bytes, "calls": read.calls }),
        None => serde_json::Value::Null,
    };
    let (peak_kb, now_kb) = memory_kb();

    serde_json::json!({
        "multitagger": {
            "lists": 5,
            "values_per_list": LIST_VALUES,
            "every_photo_shown_ms": millis(multi_shown),
            "frames_until_shown": spread(multi_turns),
            "tick_to_its_frame_ms": millis(tick_shown),
            "two_ticks_staged_and_read_again_ms": millis(both_staged),
            "frames_while_staging": spread(staging_turns),
            "note": "the MultiTagger is opened and every photo selected: until the boxes show what all of them hold; then a box is ticked for all of them, and another one",
        },
        "tagging": {
            "keywords_in_the_list": LIST_KEYWORDS,
            "by_number_of_selected_photos": tagging,
            "note": "a keyword is ticked for so many selected photos and staged with Change: each time to the frame that shows it, and until it is staged (in SQLite) and the panel has read the photos again",
        },
        "inspect": inspect,
        "command_builder": command_builder,
        "open": {
            "listed_ms": millis(listed),
            "first_picture_ms": millis(first_picture),
            "first_screen_ms": millis(first_screen),
            "first_screen_pictures": on_screen,
            "panel_shows_first_photo_ms": millis(first_panel),
            "read_by_this_process": reads(read_on_open),
            "share_of_folder_bytes_read": read_on_open.map(|read| ((read.bytes as f64 / folder_bytes as f64) * 10_000.0).round() / 10_000.0),
            "note": "read_by_this_process is every read call of the application process (listing, thumbnails, and what SQLite reads of the store and of the disk cache of thumbnails), as the system counts it: /proc/self/io on Linux, GetProcessIoCounters on Windows. macOS counts no read calls (calls is null): there bytes is what came from the storage device (ri_diskio_bytesread of proc_pid_rusage), without what the file cache gave, which holds most of the photos that were made just before. The metadata of the selected photo is read by this process too: that one file, whole.",
        },
        "suggestions": {
            "collected_ms": millis(collected),
            "collected_after_open_ms": millis(collected_after_open),
            "read_by_this_process": reads(read_collecting),
            "share_of_folder_bytes_read": read_collecting.map(|read| ((read.bytes as f64 / folder_bytes as f64) * 10_000.0).round() / 10_000.0),
            "keywords_suggested": suggested.len(),
            "note": "the keywords of every photo of the folder, read for the suggestions after the open, as FPT does (SPEC.md §3.2): they are read once the pictures have had nothing to do for two seconds, a few photos at a time. collected_ms is from the end of the open to the moment the last of them is suggested, collected_after_open_ms from the open itself (on Windows it holds the seconds that each look at the counters takes); read_by_this_process is counted as for the open",
        },
        "grid": { "columns": columns, "rows_on_screen": rows_on_screen },
        "keys": {
            "key_to_frame": key_frames,
            "note": "300 times Down, 40 times Page Down, 40 times Page Up; each from the key event to the triangles of its frame",
            "end_selected_ms": millis(end_selected),
            "end_picture_ms": millis(end_picture),
            "end_panel_ms": millis(end_panel),
        },
        "select_all": {
            "selection_shown_ms": millis(all_selected),
            "every_photo_read_ms": millis(all_read),
            "photos_read_per_second": (f64::from(count) / all_read.as_secs_f64()).round(),
            "frames_while_reading": turns_while_reading,
            "newer_selection_shown_ms": millis(newer_selection),
        },
        "folder_change": {
            "new_photo_shown_ms": millis(change_shown),
            "frames": change_turns,
            "note": "a photo that another program adds as the first of the folder; the time is until its picture is there, and it includes the waits for a hint (looked for every 200 ms) and for the folder to be quiet (300 ms)",
        },
        "window_thread_reads": {
            "while_tagging": reads(tagging_thread),
            "while_inspecting": reads(inspecting_thread),
            "in_the_multitagger": reads(multi_thread),
            "in_the_command_builder": reads(builder_thread),
            "while_browsing": reads(browsing_thread),
            "while_selecting": reads(selecting_thread),
            "while_the_folder_changes": reads(change_thread),
            "note": "read calls and bytes of the thread that runs the window, from /proc/thread-self/io; null where the system has no such counter (Windows and macOS count by process only: see window_thread_file_io, which is null when the trace was not asked for)",
        },
        "window_thread_file_io": traced,
        "memory": {
            "peak_resident_kb": peak_kb,
            "resident_at_end_kb": now_kb,
            "note": "the resident set on Linux (/proc/self/status) and on macOS (getrusage's ru_maxrss and proc_pid_rusage's ri_resident_size), the working set on Windows",
            "pictures_shown_at_end": window.app().pictures_shown(),
        },
    })
}
