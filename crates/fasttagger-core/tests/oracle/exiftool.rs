//! The oracle's ExifTool supervisor, and the backend on top of it (SPEC.md §10.11).
//!
//! Two long-lived ExifTool processes, each owned by one thread: the *read* lane and the
//! *prepare* lane. A lane runs exactly one command at a time. In the read lane a verification
//! read jumps the queue of interactive reads, with a bound so that interactive reads still move.
//!
//! The protocol is ExifTool's documented `-stay_open True -@ -`: arguments arrive one per line on
//! standard input and `-executeN` runs them. Markers frame each response, all carrying a random
//! number that only this command knows:
//!
//! - both streams start with `{ft-begin N}` (from `-echo` and `-echo2`, the first arguments),
//! - standard output ends with `{ft-out N status=S}` (from `-echo3`) and then `{readyN}`,
//! - standard error ends with `{ft-err N status=S}` (from `-echo4`).
//!
//! `{readyN}` only says that ExifTool stopped writing. Whether the command did what was asked
//! is decided by the caller from the status, the messages and the files (SPEC.md §10.11).
//!
//! Anything unexpected (a deadline, end of file, output outside a command, an oversized response,
//! markers that disagree) kills the process. It is never reused; the next command starts a new
//! one. So delayed output can never be taken for the answer to another request.

use super::runtime::RuntimeLayout;
use super::{Error, ErrorKind, Result};
use fasttagger_core::commit::{BackendDiagnostics, MetadataBackend, PrepareRequest, Reading};
use fasttagger_core::inspect::Structure;
use fasttagger_core::jpeg::{self, IptcText};
use fasttagger_core::model::{MetadataValue, Snapshot, TagId, TagOccurrence};
use fasttagger_core::plan::{self, PhysicalTag};
use serde::Serialize;
use std::collections::{BTreeSet, VecDeque};
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Bounds of the supervisor (SPEC.md §14.1: bounded queues, subprocess time and output).
#[derive(Debug, Clone)]
pub struct Limits {
    /// For the version check of a newly started process.
    pub startup_timeout: Duration,
    /// For one read command.
    pub read_timeout: Duration,
    /// For one preparation (ExifTool writes a new file).
    pub prepare_timeout: Duration,
    pub max_stdout_bytes: usize,
    pub max_stderr_bytes: usize,
    /// Waiting commands per lane; a full queue refuses the next one.
    pub queue_capacity: usize,
    /// After this many verification reads in a row, one waiting interactive read runs.
    pub verification_burst: u32,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            startup_timeout: Duration::from_secs(30),
            read_timeout: Duration::from_secs(30),
            prepare_timeout: Duration::from_secs(120),
            max_stdout_bytes: 64 << 20,
            max_stderr_bytes: 1 << 20,
            queue_capacity: 4096,
            verification_burst: 4,
        }
    }
}

/// Which process runs a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lane {
    Read,
    Prepare,
}

/// The order of commands inside the read lane. The prepare lane is strictly first in, first out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Priority {
    /// Selection and inspector reads. May be cancelled while waiting.
    Interactive,
    /// Reads that a transaction waits for. Never cancelled, never starved.
    Verification,
}

/// A complete, well-framed answer of ExifTool to one command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    /// Standard output without the framing markers.
    pub stdout: Vec<u8>,
    /// Standard error without the framing marker: ExifTool's warnings and errors.
    pub stderr: String,
    /// ExifTool's exit status for this command (`${status}`). Not proof of success.
    pub status: i32,
}

/// Counters of one lane.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct LaneStats {
    /// Processes started, the first one included.
    pub starts: u64,
    /// Processes killed because of a broken conversation.
    pub kills: u64,
    pub commands: u64,
    pub failures: u64,
    /// The class of the last failure. It never holds a file name or a metadata value.
    pub last_failure: Option<ErrorKind>,
    pub pid: Option<u32>,
    pub queued: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SupervisorStats {
    pub read: LaneStats,
    pub prepare: LaneStats,
}

/// A command that waits or runs. Dropping it does not cancel the command.
#[derive(Debug)]
pub struct Ticket {
    id: u64,
    lane: Lane,
    reply: Receiver<Result<Response>>,
}

impl Ticket {
    /// Blocks until the command has an answer. Never call it on the GUI thread.
    pub fn wait(self) -> Result<Response> {
        self.reply
            .recv()
            .unwrap_or_else(|_| Err(Error::protocol("the ExifTool worker stopped before it answered")))
    }
}

/// Refuses an argument that the line-based `-@` stream would change or split (SPEC.md §10.11):
/// a line break or NUL would end the argument early, a leading `#` makes the line a comment,
/// leading white space is stripped, and an empty line is skipped. The supervisor checks every
/// argument again just before it writes it; callers check early to give a better message.
pub fn check_arg(arg: &str) -> Result<()> {
    let problem = if arg.is_empty() {
        "an empty ExifTool argument"
    } else if arg.contains(['\r', '\n', '\0']) {
        "a line break or NUL inside an ExifTool argument"
    } else if arg.starts_with('#') {
        "an ExifTool argument that starts with '#'"
    } else if arg.starts_with(char::is_whitespace) {
        "an ExifTool argument that starts with white space"
    } else {
        return Ok(());
    };
    Err(Error::invalid(format!("refused: {problem}")))
}

struct Job {
    id: u64,
    args: Vec<String>,
    timeout: Duration,
    /// A read may run once more on a new process; a preparation never does (the transaction
    /// retries it at a fresh output path).
    retry: bool,
    reply: SyncSender<Result<Response>>,
}

#[derive(Default)]
struct Queues {
    verification: VecDeque<Job>,
    interactive: VecDeque<Job>,
    burst: u32,
    closed: bool,
}

struct LaneShared {
    name: &'static str,
    layout: RuntimeLayout,
    limits: Limits,
    queues: Mutex<Queues>,
    wake: Condvar,
    stats: Mutex<LaneStats>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl LaneShared {
    fn next_job(&self) -> Option<Job> {
        let mut q = lock(&self.queues);
        loop {
            if q.closed {
                return None;
            }
            let interactive_turn =
                !q.interactive.is_empty() && (q.verification.is_empty() || q.burst >= self.limits.verification_burst);
            if interactive_turn {
                q.burst = 0;
                return q.interactive.pop_front();
            }
            if let Some(job) = q.verification.pop_front() {
                q.burst = q.burst.saturating_add(1);
                return Some(job);
            }
            q = self.wake.wait(q).unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn run(&self) {
        let mut process: Option<Process> = None;
        while let Some(job) = self.next_job() {
            let result = self.run_job(&mut process, &job);
            {
                let mut stats = lock(&self.stats);
                stats.commands += 1;
                if let Err(e) = &result {
                    stats.failures += 1;
                    stats.last_failure = Some(e.kind);
                }
                stats.pid = process.as_ref().map(|p| p.pid);
            }
            // The caller may have stopped waiting; that is not an error.
            let _ = job.reply.send(result);
        }
        if let Some(p) = process.take() {
            p.shut_down();
        }
        lock(&self.stats).pid = None;
    }

    fn run_job(&self, process: &mut Option<Process>, job: &Job) -> Result<Response> {
        let attempts = if job.retry { 2 } else { 1 };
        let mut last = Error::internal("no attempt ran");
        for _ in 0..attempts {
            let mut p = match process.take() {
                Some(p) => p,
                None => {
                    lock(&self.stats).starts += 1;
                    Process::start(self.name, &self.layout, &self.limits)?
                }
            };
            match p.execute(&job.args, job.timeout, &self.limits) {
                Ok(response) => {
                    *process = Some(p);
                    return Ok(response);
                }
                Err(e) => {
                    // The conversation is uncertain: this process never runs another command.
                    p.kill();
                    lock(&self.stats).kills += 1;
                    if e.kind == ErrorKind::InvalidInput {
                        return Err(e);
                    }
                    last = e;
                }
            }
        }
        Err(last)
    }
}

/// The two ExifTool lanes. Dropping it stops both processes.
pub struct Supervisor {
    read: Arc<LaneShared>,
    prepare: Arc<LaneShared>,
    threads: Vec<JoinHandle<()>>,
    next_id: AtomicU64,
}

impl Supervisor {
    /// Starts the lane threads. Each ExifTool process starts with the first command of its lane,
    /// and again after a failure.
    pub fn start(layout: &RuntimeLayout, limits: &Limits) -> Result<Supervisor> {
        let mut threads = Vec::new();
        let mut lanes = Vec::new();
        for name in ["read", "prepare"] {
            let shared = Arc::new(LaneShared {
                name,
                layout: layout.clone(),
                limits: limits.clone(),
                queues: Mutex::new(Queues::default()),
                wake: Condvar::new(),
                stats: Mutex::new(LaneStats::default()),
            });
            let worker = Arc::clone(&shared);
            let handle = std::thread::Builder::new()
                .name(format!("ft-exiftool-{name}"))
                .spawn(move || worker.run())
                .map_err(|e| Error::internal(format!("could not start the ExifTool {name} thread: {e}")))?;
            threads.push(handle);
            lanes.push(shared);
        }
        let prepare = lanes
            .pop()
            .ok_or_else(|| Error::internal("the prepare lane is missing"))?;
        let read = lanes.pop().ok_or_else(|| Error::internal("the read lane is missing"))?;
        Ok(Supervisor {
            read,
            prepare,
            threads,
            next_id: AtomicU64::new(1),
        })
    }

    fn lane(&self, lane: Lane) -> &Arc<LaneShared> {
        match lane {
            Lane::Read => &self.read,
            Lane::Prepare => &self.prepare,
        }
    }

    /// Queues one command and returns at once. `args` are ExifTool arguments without the
    /// `-execute`; every one is checked with [`check_arg`].
    pub fn submit(&self, lane: Lane, priority: Priority, args: Vec<String>) -> Result<Ticket> {
        for arg in &args {
            check_arg(arg)?;
        }
        let shared = self.lane(lane);
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (reply, receiver) = mpsc::sync_channel(1);
        let timeout = match lane {
            Lane::Read => shared.limits.read_timeout,
            Lane::Prepare => shared.limits.prepare_timeout,
        };
        let job = Job {
            id,
            args,
            timeout,
            retry: lane == Lane::Read,
            reply,
        };
        {
            let mut q = lock(&shared.queues);
            if q.closed {
                return Err(Error::protocol("the ExifTool supervisor is shutting down"));
            }
            if q.verification.len() + q.interactive.len() >= shared.limits.queue_capacity {
                return Err(Error::new(ErrorKind::Busy, "too many ExifTool commands are waiting"));
            }
            // The prepare lane has one queue; its order is the order of arrival.
            if lane == Lane::Read && priority == Priority::Interactive {
                q.interactive.push_back(job);
            } else {
                q.verification.push_back(job);
            }
        }
        shared.wake.notify_one();
        Ok(Ticket {
            id,
            lane,
            reply: receiver,
        })
    }

    /// Queues one command and waits for its answer. Never call it on the GUI thread.
    pub fn run(&self, lane: Lane, priority: Priority, args: Vec<String>) -> Result<Response> {
        self.submit(lane, priority, args)?.wait()
    }

    /// Takes a waiting interactive read out of the queue. Returns `false` when it already runs,
    /// has finished, or is not an interactive read; its answer is then simply not used.
    pub fn cancel(&self, ticket: &Ticket) -> bool {
        let mut q = lock(&self.lane(ticket.lane).queues);
        let before = q.interactive.len();
        q.interactive.retain(|job| job.id != ticket.id);
        q.interactive.len() != before
    }

    /// The version the read lane's ExifTool reports. A new process has already been checked
    /// against the pinned version when this returns.
    pub fn version(&self) -> Result<String> {
        let response = self.run(Lane::Read, Priority::Verification, vec!["-ver".to_string()])?;
        version_of(&response)
    }

    pub fn stats(&self) -> SupervisorStats {
        let of = |shared: &LaneShared| {
            let mut stats = lock(&shared.stats).clone();
            let q = lock(&shared.queues);
            stats.queued = q.verification.len() + q.interactive.len();
            stats
        };
        SupervisorStats {
            read: of(&self.read),
            prepare: of(&self.prepare),
        }
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        for shared in [&self.read, &self.prepare] {
            lock(&shared.queues).closed = true;
            shared.wake.notify_all();
        }
        for handle in self.threads.drain(..) {
            // A lane thread that panicked has nothing left to clean up.
            let _ = handle.join();
        }
    }
}

fn version_of(response: &Response) -> Result<String> {
    let text = String::from_utf8_lossy(&response.stdout);
    let version = text.trim();
    let plausible = !version.is_empty() && version.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    if response.status != 0 || !response.stderr.is_empty() || !plausible {
        return Err(Error::new(ErrorKind::Runtime, "ExifTool did not report a version"));
    }
    Ok(version.to_string())
}

enum Piece {
    Out(Vec<u8>),
    Err(Vec<u8>),
    OutEnd,
    ErrEnd,
}

/// The processes of every supervisor of this program that run now.
static RUNNING: Mutex<BTreeSet<u32>> = Mutex::new(BTreeSet::new());

/// The processes of every supervisor of this program that run now, by their numbers: for a test
/// that ends them behind the supervisor's back.
pub fn running() -> Vec<u32> {
    lock(&RUNNING).iter().copied().collect()
}

struct Process {
    child: Child,
    stdin: Option<ChildStdin>,
    pieces: Receiver<Piece>,
    readers: Vec<JoinHandle<()>>,
    pid: u32,
}

fn pump(mut source: impl Read, sink: &SyncSender<Piece>, data: fn(Vec<u8>) -> Piece, end: Piece) {
    let mut buffer = vec![0u8; 1 << 14];
    loop {
        match source.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let chunk = buffer.get(..n).unwrap_or(&[]).to_vec();
                if sink.send(data(chunk)).is_err() {
                    return;
                }
            }
        }
    }
    let _ = sink.send(end);
}

impl Process {
    /// Starts ExifTool from the pinned runtime with nothing inherited from the user's
    /// environment (SPEC.md §10.11 "launch hygiene"), and checks that it is the pinned version.
    fn start(lane: &str, layout: &RuntimeLayout, limits: &Limits) -> Result<Process> {
        let mut launch = Command::new(&layout.launcher);
        // The script and the configuration are named from the runtime's folder, in which the
        // process runs. On Windows, Perl gets its arguments in the system's code page, and
        // ExifTool reads the name after -config in that code page too: by its full path, a
        // runtime below a folder whose name is not in that code page does not start (observed).
        let from_root = |path: &Path| path.strip_prefix(&layout.root).unwrap_or(path).to_path_buf();
        if let Some(script) = &layout.script {
            launch.arg(from_root(script));
        }
        launch
            .arg("-config")
            .arg(from_root(&layout.config))
            .args(["-charset", "filename=utf8", "-stay_open", "True", "-@", "-"])
            .env_clear()
            .current_dir(&layout.root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // Windows needs these two to load system libraries; nothing else is passed on.
            for name in ["SystemRoot", "windir"] {
                if let Some(value) = std::env::var_os(name) {
                    launch.env(name, value);
                }
            }
            launch.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let mut child = launch.spawn().map_err(|e| {
            Error::runtime(format!("the pinned ExifTool could not be started: {e}")).at(&layout.launcher)
        })?;
        let pid = child.id();
        let (stdin, stdout, stderr) = match (child.stdin.take(), child.stdout.take(), child.stderr.take()) {
            (Some(i), Some(o), Some(e)) => (i, o, e),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Error::internal("the ExifTool process has no pipes"));
            }
        };
        let (sink, pieces) = mpsc::sync_channel(64);
        let mut process = Process {
            child,
            stdin: Some(stdin),
            pieces,
            readers: Vec::new(),
            pid,
        };
        lock(&RUNNING).insert(pid);
        let err_sink = sink.clone();
        let spawned = [
            std::thread::Builder::new()
                .name(format!("ft-exiftool-{lane}-out"))
                .spawn(move || pump(stdout, &sink, Piece::Out, Piece::OutEnd)),
            std::thread::Builder::new()
                .name(format!("ft-exiftool-{lane}-err"))
                .spawn(move || pump(stderr, &err_sink, Piece::Err, Piece::ErrEnd)),
        ];
        for reader in spawned {
            match reader {
                Ok(handle) => process.readers.push(handle),
                Err(e) => {
                    process.kill();
                    return Err(Error::internal(format!(
                        "could not start an ExifTool reader thread: {e}"
                    )));
                }
            }
        }
        let checked = process
            .execute(&["-ver".to_string()], limits.startup_timeout, limits)
            .and_then(|response| version_of(&response))
            .and_then(|version| {
                if version == layout.exiftool_version {
                    Ok(())
                } else {
                    Err(Error::runtime(format!(
                        "the ExifTool of the runtime reports version {version}, but the manifest pins {}",
                        layout.exiftool_version
                    )))
                }
            });
        match checked {
            Ok(()) => Ok(process),
            Err(e) => {
                process.kill();
                Err(e)
            }
        }
    }

    /// Runs one command and returns its framed answer. Every error means the conversation is
    /// uncertain and the caller must kill this process.
    fn execute(&mut self, args: &[String], timeout: Duration, limits: &Limits) -> Result<Response> {
        // Nothing may have arrived since the last answer: output outside a command means that
        // the two sides no longer agree on where they are.
        match self.pieces.try_recv() {
            Err(TryRecvError::Empty) => {}
            Ok(Piece::OutEnd | Piece::ErrEnd) | Err(TryRecvError::Disconnected) => {
                return Err(Error::protocol("the ExifTool process ended while it was idle"));
            }
            Ok(Piece::Out(_) | Piece::Err(_)) => {
                return Err(Error::protocol("ExifTool wrote output outside a command"));
            }
        }

        let mut number = [0u8; 8];
        getrandom::fill(&mut number)
            .map_err(|e| Error::internal(format!("no random bytes for a command number: {e}")))?;
        let n = u64::from_le_bytes(number) % 1_000_000_000_000_000;
        let begin = format!("{{ft-begin {n}}}");
        let mut text = format!("-echo\n{begin}\n-echo2\n{begin}\n");
        for arg in args {
            check_arg(arg)?;
            text.push_str(arg);
            text.push('\n');
        }
        text.push_str(&format!(
            "-echo3\n{{ft-out {n} status=${{status}}}}\n-echo4\n{{ft-err {n} status=${{status}}}}\n-execute{n}\n"
        ));
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| Error::protocol("the ExifTool process has no input"))?;
        stdin
            .write_all(text.as_bytes())
            .and_then(|()| stdin.flush())
            .map_err(|e| Error::protocol(format!("writing a command to ExifTool failed: {e}")))?;

        let ready = format!("{{ready{n}}}");
        let out_mark = format!("{{ft-out {n} status=");
        let err_mark = format!("{{ft-err {n} status=");
        let deadline = Instant::now() + timeout;
        let mut out = Vec::new();
        let mut err = Vec::new();
        let mut out_status = None;
        let mut err_status = None;
        while out_status.is_none() || err_status.is_none() {
            let left = deadline
                .checked_duration_since(Instant::now())
                .ok_or_else(|| Error::new(ErrorKind::Timeout, "ExifTool did not answer in time"))?;
            match self.pieces.recv_timeout(left) {
                Ok(Piece::Out(chunk)) => {
                    if out_status.is_some() {
                        return Err(Error::protocol("ExifTool wrote output after its ready marker"));
                    }
                    out.extend_from_slice(&chunk);
                    if out.len() > limits.max_stdout_bytes {
                        return Err(Error::protocol("ExifTool's output is larger than the limit"));
                    }
                    if let Some((start, end)) = find_line(&out, &ready) {
                        if end != out.len() {
                            return Err(Error::protocol("ExifTool wrote output after its ready marker"));
                        }
                        let (payload, status) =
                            split_status(out.get(..start).unwrap_or(&[]), &out_mark).ok_or_else(|| {
                                Error::protocol("ExifTool's output has a ready marker but no status marker")
                            })?;
                        out.truncate(payload);
                        out_status = Some(status);
                    }
                }
                Ok(Piece::Err(chunk)) => {
                    if err_status.is_some() {
                        return Err(Error::protocol("ExifTool wrote messages after its status marker"));
                    }
                    err.extend_from_slice(&chunk);
                    if err.len() > limits.max_stderr_bytes {
                        return Err(Error::protocol("ExifTool's messages are larger than the limit"));
                    }
                    if let Some((payload, status)) = split_status(&err, &err_mark) {
                        err.truncate(payload);
                        err_status = Some(status);
                    }
                }
                Ok(Piece::OutEnd | Piece::ErrEnd) | Err(RecvTimeoutError::Disconnected) => {
                    return Err(Error::protocol("the ExifTool process ended in the middle of a command"));
                }
                Err(RecvTimeoutError::Timeout) => {
                    return Err(Error::new(ErrorKind::Timeout, "ExifTool did not answer in time"));
                }
            }
        }
        // Each stream must open with this command's begin marker. Anything before it was written
        // outside the command, however late it arrived.
        let (Some(out), Some(err)) = (strip_first_line(&out, &begin), strip_first_line(&err, &begin)) else {
            return Err(Error::protocol("ExifTool wrote output outside a command"));
        };
        match (out_status, err_status) {
            (Some(a), Some(b)) if a == b => Ok(Response {
                stdout: out.to_vec(),
                stderr: String::from_utf8_lossy(err).into_owned(),
                status: a,
            }),
            _ => Err(Error::protocol("ExifTool's two status markers disagree")),
        }
    }

    /// Kills the process and waits until the operating system confirms that it has ended
    /// (SPEC.md §10.11: confirmed dead before a retry).
    fn kill(mut self) {
        lock(&RUNNING).remove(&self.pid);
        self.stdin = None;
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.join_readers();
    }

    /// Asks ExifTool to end, and kills it if it has not done so shortly after.
    fn shut_down(mut self) {
        lock(&RUNNING).remove(&self.pid);
        if let Some(mut stdin) = self.stdin.take() {
            let _ = stdin.write_all(b"-stay_open\nFalse\n").and_then(|()| stdin.flush());
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if Instant::now() < deadline => {
                    // Keep the pipes drained so that the process is not blocked on a full one.
                    let _ = self.pieces.recv_timeout(Duration::from_millis(20));
                }
                _ => {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    break;
                }
            }
        }
        self.join_readers();
    }

    fn join_readers(&mut self) {
        // The readers end when the pipes close. Their last sends must not block on a full
        // channel, so it is drained until both have gone.
        while self.readers.iter().any(|r| !r.is_finished()) {
            let _ = self.pieces.recv_timeout(Duration::from_millis(10));
        }
        for reader in self.readers.drain(..) {
            let _ = reader.join();
        }
    }
}

/// If `buffer` starts with the line `line` (LF or CR LF), returns what is after that line.
fn strip_first_line<'a>(buffer: &'a [u8], line: &str) -> Option<&'a [u8]> {
    let rest = buffer.strip_prefix(line.as_bytes())?;
    rest.strip_prefix(b"\r\n").or_else(|| rest.strip_prefix(b"\n"))
}

/// Finds the first complete line that is exactly `line` (ended by LF or CR LF) and returns where
/// it starts and where the text after it starts.
pub fn find_line(buffer: &[u8], line: &str) -> Option<(usize, usize)> {
    let line = line.as_bytes();
    let mut from = 0;
    while let Some(found) = buffer.get(from..)?.windows(line.len()).position(|w| w == line) {
        let start = from + found;
        let after = buffer.get(start + line.len()..)?;
        let ending = if after.starts_with(b"\r\n") {
            Some(2)
        } else if after.starts_with(b"\n") {
            Some(1)
        } else {
            None
        };
        let at_line_start = start == 0 || buffer.get(start - 1) == Some(&b'\n');
        if let (true, Some(ending)) = (at_line_start, ending) {
            return Some((start, start + line.len() + ending));
        }
        from = start + 1;
    }
    None
}

/// If `buffer` ends with the line `<mark><digits>}`, returns the length of what is before the
/// marker and the status. The marker need not start a line: a payload may lack a final line
/// break, and the number in the marker is unknown to anything but this command.
pub fn split_status(buffer: &[u8], mark: &str) -> Option<(usize, i32)> {
    let body = buffer.strip_suffix(b"\n")?;
    let body = body.strip_suffix(b"\r").unwrap_or(body);
    let body = body.strip_suffix(b"}")?;
    let at = body.windows(mark.len()).rposition(|w| w == mark.as_bytes())?;
    let digits = body.get(at + mark.len()..)?;
    if digits.is_empty() || digits.len() > 9 || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let status = std::str::from_utf8(digits).ok()?.parse().ok()?;
    Some((at, status))
}

// ---------------------------------------------------------------------------------------------
// The ExifTool backend: typed reads and preparation on top of the supervisor.

/// How ExifTool is told to read IPTC text where it does not know the declared character set, and that
/// is every one but UTF-8 (observed): as UTF-8 (FPT's default, "Read IPTC as UTF8", and what FastTagger
/// writes), or as Windows Latin 1, where the inspector found the block to be in an older code page or
/// to declare ISO 8859-1.
fn iptc_charset(structure: &Structure) -> &'static str {
    match structure.iptc_text() {
        Some(IptcText::Legacy8Bit | IptcText::DeclaredLatin1) => "iptc=latin",
        _ => "iptc=utf8",
    }
}

/// The name that ExifTool writes a tag under: the default language of a text with language
/// alternatives is written by its own name, because its write without a language deletes the other
/// languages (observed).
fn write_name(tag: &PhysicalTag) -> String {
    if tag.lang_alt {
        format!("{}-x-default", tag.name)
    } else if tag.container == jpeg::Container::Exif {
        // The number, not its meaning (observed: without `#`, ExifTool refuses "6").
        format!("{}#", tag.name)
    } else {
        tag.name.to_string()
    }
}

/// The directory part of a path that ExifTool's output format would rewrite even when it is
/// only inserted through `%d` (observed with the pinned version): a percent sign that starts a
/// copy-number code.
pub fn has_copy_number_code(folder: &str) -> bool {
    let bytes = folder.as_bytes();
    bytes.iter().enumerate().any(|(i, b)| {
        *b == b'%' && {
            let rest = bytes.get(i + 1..).unwrap_or(&[]);
            let code = rest
                .iter()
                .find(|c| !matches!(c, b'-' | b'+' | b'.' | b':' | b'0'..=b'9' | b'l' | b'u'));
            matches!(code, Some(b'c' | b'C'))
        }
    })
}

/// `MetadataBackend` for the pinned ExifTool (SPEC.md §10.11, §13).
///
/// It never loads ExifTool's MWG module: a loaded MWG changes every later read of the same
/// process (non-standard locations are ignored, EXIF text is read as UTF-8). Reads are purely
/// physical; composites are FastTagger's business (`plan.rs`).
pub struct ExifToolBackend {
    supervisor: Supervisor,
    version: String,
}

impl ExifToolBackend {
    pub fn start(layout: &RuntimeLayout, limits: &Limits) -> Result<ExifToolBackend> {
        Ok(ExifToolBackend {
            supervisor: Supervisor::start(layout, limits)?,
            version: layout.exiftool_version.clone(),
        })
    }

    pub fn supervisor(&self) -> &Supervisor {
        &self.supervisor
    }

    fn read_file(&self, reading: &Reading) -> Result<Snapshot> {
        let file = reading.path.as_path();
        // -a: every occurrence; -U: unknown tags too; -n: no print conversion; -struct with
        // StructFormat=JSONQ: structures as JSON, and every value as a string, so that a keyword
        // like "2024" or "true" stays text; -G0:1:4:5: general and specific location, copy number
        // and the path of the tag inside the file. Of a HEIC also whose metadata it is (family 3).
        let is_heic = matches!(reading.structure, Structure::Heic(_));
        let mut args: Vec<String> = [
            "-j",
            "-a",
            "-U",
            "-n",
            "-struct",
            "-api",
            "StructFormat=JSONQ",
            if is_heic { "-G0:1:3:4:5" } else { "-G0:1:4:5" },
            "-charset",
        ]
        .iter()
        .map(|a| a.to_string())
        .collect();
        args.push(iptc_charset(&reading.structure).to_string());
        args.push(path_text(file)?.to_string());
        let response = self.supervisor.run(Lane::Read, Priority::Verification, args)?;
        if response.status != 0 || !response.stderr.trim().is_empty() {
            return Err(Error::new(
                ErrorKind::Backend,
                format!("ExifTool could not read the file: {}", brief(&response.stderr)),
            )
            .at(file));
        }
        let own = |key: &str| {
            if is_heic {
                of_the_picture(key)
            } else {
                Some(key.to_string())
            }
        };
        let mut read = parse_own(&response.stdout, &own).map_err(|e| e.at(file))?;
        if is_heic {
            // Where the media data is and how long is no metadata: an edit of the packet changes both.
            let is_place = |o: &TagOccurrence| o.family0 == "QuickTime" && o.tag.name.starts_with("MediaData");
            read.occurrences.retain(|o| !is_place(o));
            for occurrence in &mut read.occurrences {
                occurrence.path = place_in_heic(&occurrence.path);
            }
        }
        if matches!(reading.structure, Structure::Png(_)) {
            for occurrence in &mut read.occurrences {
                occurrence.path = place_in_png(&occurrence.path);
            }
            // ImageMagick stores one block in two profiles. The oracle has another group for the second
            // one's tags; where they are the same, it is one block.
            let block = |group: &str| -> BTreeSet<(String, String)> {
                let of_group = |o: &&TagOccurrence| o.family0 == "IPTC" && o.tag.group == group;
                let tags = read.occurrences.iter().filter(of_group);
                tags.map(|o| (o.tag.name.clone(), format!("{:?}", o.value))).collect()
            };
            if block("IPTC") == block("IPTC2") {
                read.occurrences.retain(|o| o.tag.group != "IPTC2");
            }
        }
        Ok(read)
    }

    fn prepare_file(&self, request: &PrepareRequest<'_>) -> Result<()> {
        let source = path_text(request.source)?;
        let staging = request.staging_folder();
        let output = request.output();
        // Paths inside ExifTool arguments are written relative to "%d", the folder of the
        // source file: ExifTool's file-name format codes would otherwise rewrite a folder name
        // that holds a percent sign. The relative part is made by FastTagger and holds none.
        let relative = format!("%d{}", request.staging);
        if request.staging.contains('%') || request.output_name.contains('%') {
            return Err(Error::internal("a staging name holds a percent sign"));
        }
        if has_copy_number_code(source.rsplit_once(['/', '\\']).map_or("", |(folder, _)| folder)) {
            return Err(
                Error::invalid("the folder's name holds a code that ExifTool would rewrite").at(request.source),
            );
        }
        // The values are written in the character set that the block's text is read in, unless the
        // plan makes the block one that declares UTF-8.
        let photo = std::fs::read(request.source).map_err(|e| Error::io("reading", request.source, &e))?;
        let charset = match request.footprint.declare_utf8 {
            true => "iptc=utf8",
            false => iptc_charset(&Structure::of(&photo)),
        };
        let mut args: Vec<String> = vec!["-charset".to_string(), charset.to_string()];
        let mut value_files = Vec::new();
        // Of several IPTC blocks, ExifTool writes an `IPTC:` tag into each (observed): what each of them is to
        // hold is said once, for all of them.
        let changes = self.iptc_changes(request, &Structure::of(&photo))?;
        let mut said: BTreeSet<&str> = BTreeSet::new();
        for (i, effect) in request.footprint.effects.iter().enumerate() {
            // Only tags with a known footprint are ever written, each under its write name.
            let Some(known) = plan::physical(&effect.tag) else {
                return Err(Error::invalid(format!(
                    "the tag {} has no verified write footprint",
                    effect.tag
                )));
            };
            let of_iptc = known.container == jpeg::Container::Iptc;
            let (change, values) = match changes.iter().find(|(name, _, _)| of_iptc && *name == known.name) {
                Some(_) if !said.insert(known.name) => continue,
                Some((_, change, values)) => (*change, values.as_deref()),
                None => (Change::Set, effect.value.as_deref()),
            };
            let tag = format!("-{}:{}", known.group, write_name(known));
            // A `#` at its end asks for the number.
            if !tag
                .strip_suffix('#')
                .unwrap_or(&tag)
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b':'))
            {
                return Err(Error::invalid(format!(
                    "the tag {} is not a plain tag name",
                    effect.tag
                )));
            }
            let operator = match change {
                Change::Set => "",
                Change::Add => "+",
                Change::Remove => "-",
            };
            match values {
                None | Some([]) => args.push(format!("{tag}=")),
                Some(items) => {
                    for (j, item) in items.iter().enumerate() {
                        // The value itself travels in a private file, never in an argument.
                        let name = format!("v{i}_{j}");
                        let file = staging.join(&name);
                        std::fs::write(&file, item.as_bytes())
                            .map_err(|e| Error::io("writing a value file", &file, &e))?;
                        if known.lang_alt || known.container == jpeg::Container::Exif {
                            // A tag with a language suffix, or with the `#` of a number, does not take
                            // the `%d` form (observed with the pinned version), so the file is named by its full path,
                            // which must then hold nothing that ExifTool would rewrite.
                            let full = path_text(&file)?;
                            if full.contains('%') {
                                return Err(Error::invalid("the path of a value file holds a percent sign").at(&file));
                            }
                            args.push(format!("{tag}{operator}<={full}"));
                        } else {
                            args.push(format!("{tag}{operator}<={relative}/{name}"));
                        }
                        value_files.push(file);
                    }
                }
            }
        }
        if request.footprint.renew_digest {
            args.push("-Photoshop:IPTCDigest=new".to_string());
        }
        args.push("-o".to_string());
        args.push(format!("{relative}/{}", request.output_name));
        args.push(source.to_string());
        let outcome = self.supervisor.run(Lane::Prepare, Priority::Verification, args);
        // The value files hold the user's text; they are not needed any more, whatever happened.
        for file in &value_files {
            let _ = std::fs::remove_file(file);
        }
        let response = outcome?;
        // Neither the exit status nor the ready marker says that the file is right. This only
        // rejects what ExifTool itself reports as not clean; the transaction verifies the rest. What
        // it says of every PNG that gets an IPTC block, or that has a text behind its image data
        // (which it moves), is no fault of the file.
        let created = String::from_utf8_lossy(&response.stdout).trim() == "1 image files created";
        let is_clean = response.stderr.lines().all(|line| {
            const OF_A_PNG: [&str; 2] = [
                "Warning: [minor] Creating non-standard IPTC in PNG - ",
                "Warning: [minor] Text/EXIF chunk(s) found after PNG IDAT (fixed) - ",
            ];
            line.trim().is_empty() || OF_A_PNG.iter().any(|known| line.starts_with(known))
        });
        if response.status != 0 || !is_clean || !created {
            return Err(Error::new(
                ErrorKind::Backend,
                format!(
                    "ExifTool did not prepare the file cleanly: {}",
                    brief(&format!(
                        "{} {}",
                        response.stderr,
                        String::from_utf8_lossy(&response.stdout)
                    ))
                ),
            )
            .at(request.source));
        }
        match std::fs::symlink_metadata(&output) {
            Ok(meta) if meta.is_file() => Ok(()),
            _ => Err(Error::new(
                ErrorKind::Backend,
                "ExifTool reported a prepared file that is not there",
            )
            .at(&output)),
        }
    }
}

/// How ExifTool is told to change a tag: to these values, or by these that each copy gets more (`+=`) or
/// loses (`-=`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Set,
    Add,
    Remove,
}

/// What ExifTool is told of each IPTC tag of a footprint in a photo with several blocks.
type IptcChanges = Vec<(&'static str, Change, Option<Vec<String>>)>;

/// The items of a list or of a text.
fn items_of(value: &MetadataValue) -> Option<Vec<String>> {
    match value {
        MetadataValue::Scalar(text) => Some(vec![text.clone()]),
        MetadataValue::OrderedList(items) => Some(items.clone()),
        MetadataValue::Structured(_) | MetadataValue::Unsupported(_) => None,
    }
}

impl ExifToolBackend {
    /// For a photo with several IPTC blocks: what ExifTool is told of each IPTC tag of the footprint, which it
    /// writes into every block (observed with the pinned version): the values that each block is planned to
    /// hold, where they are the same; or, of a list, the items that each block's own gets more or loses, where
    /// those are the same (`+=` appends, also an item that is there; `-=` takes out every copy; both together
    /// put the new where the old was, so they are never given together). Where the plan asks for neither,
    /// ExifTool's arguments cannot say it, and the preparation is refused. Empty for a photo with one block.
    fn iptc_changes(&self, request: &PrepareRequest<'_>, structure: &Structure) -> Result<IptcChanges> {
        let blocks = structure.iptc_blocks();
        let iptc = || {
            let effects = request.footprint.effects.iter();
            effects.filter(|e| e.container == jpeg::Container::Iptc)
        };
        if blocks < 2 || iptc().next().is_none() {
            return Ok(Vec::new());
        }
        let read = self.read_file(&Reading::of(request.source)?)?;
        let mut names: Vec<&'static PhysicalTag> = Vec::new();
        for tag in iptc().filter_map(|effect| plan::physical(&effect.tag)) {
            if !names.iter().any(|known| known.name == tag.name) {
                names.push(tag);
            }
        }
        let mut changes = Vec::new();
        for tag in names {
            let of_block = |number: usize| TagId::new(&plan::iptc_group(number), tag.name);
            let now: Vec<Vec<String>> = (1..=blocks)
                .map(|number| {
                    let found = read.first(&of_block(number)).and_then(|o| items_of(&o.value));
                    found.unwrap_or_default()
                })
                .collect();
            let planned: Vec<Vec<String>> = (1..=blocks)
                .map(|number| match iptc().find(|e| e.tag == of_block(number)) {
                    Some(effect) => effect.value.clone().unwrap_or_default(),
                    None => now[number - 1].clone(),
                })
                .collect();
            let pairs = || now.iter().zip(&planned);
            let added: Option<Vec<String>> = planned[0].strip_prefix(now[0].as_slice()).map(<[String]>::to_vec);
            let is_added =
                |added: &[String]| pairs().all(|(now, planned)| [now.as_slice(), added].concat() == *planned);
            let removed: Vec<String> = pairs()
                .flat_map(|(now, planned)| now.iter().filter(|i| !planned.contains(i)))
                .cloned()
                .collect();
            let is_removed = pairs().all(|(now, planned)| {
                let left: Vec<String> = now.iter().filter(|item| !removed.contains(item)).cloned().collect();
                left == *planned
            });
            let is_list = tag.kind == plan::TagKind::List;
            let change = if planned.windows(2).all(|pair| pair[0] == pair[1]) {
                (Change::Set, Some(planned[0].clone()).filter(|items| !items.is_empty()))
            } else if let Some(added) = added.filter(|added| is_list && !added.is_empty() && is_added(added)) {
                (Change::Add, Some(added))
            } else if is_list && !removed.is_empty() && is_removed {
                (Change::Remove, Some(removed))
            } else {
                return Err(Error::new(
                    ErrorKind::Backend,
                    format!(
                        "ExifTool's arguments cannot give each IPTC block of this photo its planned values of {}",
                        tag.name
                    ),
                )
                .at(request.source));
            };
            changes.push((tag.name, change.0, change.1));
        }
        Ok(changes)
    }
}

/// The place of a tag inside a PNG: the container that holds it, whichever chunk that is in. ExifTool names
/// the kind of the chunk too, which an edit may change.
fn place_in_png(path: &str) -> String {
    let in_profile = || path.split_once("_Profile-Photoshop").map(|(_, rest)| rest);
    match path.starts_with("PNG-") {
        true if path.ends_with("-XMP") => "PNG-InternationalText-XMP".to_string(),
        true if path.ends_with("_Profile-IPTC") => "PNG-IPTC_Profile-Photoshop-IPTC".to_string(),
        true => match (in_profile(), path.find("-IFD")) {
            (Some(rest), _) => format!("PNG-IPTC_Profile-Photoshop{rest}"),
            (None, Some(at)) => format!("PNG-EXIF{}", &path[at..]),
            (None, None) => path.to_string(),
        },
        false => path.to_string(),
    }
}

/// The place of a tag inside a HEIC, as the native reader has it: the EXIF block and the packet.
fn place_in_heic(path: &str) -> String {
    match path.strip_prefix("MOV-Meta-ItemInformation-") {
        Some(rest) if rest.starts_with("EXIF") || rest == "XMP" => format!("HEIC-{rest}"),
        _ if path == "MOV-XMP" => "HEIC-XMP".to_string(),
        _ => path.to_string(),
    }
}

/// A key of `-G0:1:3:4:5` output without its family 3, where that is the file's own picture. `None` for a tag of
/// another picture in it (`Doc1`), which a HEIC shows as one entry with its size.
fn of_the_picture(key: &str) -> Option<String> {
    let is_other = |part: &&str| {
        let number = part.strip_prefix("Doc").unwrap_or("");
        number.starts_with(|c: char| c.is_ascii_digit())
    };
    let parts: Vec<&str> = key.split(':').collect();
    if parts.iter().any(is_other) {
        return None;
    }
    let mut own = parts;
    if let Some(at) = own.iter().position(|part| *part == "Main") {
        own.remove(at);
    }
    Some(own.join(":"))
}

fn path_text(path: &Path) -> Result<&str> {
    path.to_str()
        .filter(|_| path.is_absolute())
        .ok_or_else(|| Error::invalid("a path given to ExifTool must be absolute and valid Unicode").at(path))
}

impl MetadataBackend for ExifToolBackend {
    fn read(&self, reading: &Reading) -> fasttagger_core::Result<Snapshot> {
        Ok(self.read_file(reading)?)
    }

    fn prepare(&self, request: &PrepareRequest<'_>) -> fasttagger_core::Result<()> {
        Ok(self.prepare_file(request)?)
    }

    fn rewrites_whole_packets(&self) -> Option<String> {
        Some(format!("Image::ExifTool {}", self.version))
    }

    fn diagnostics(&self) -> BackendDiagnostics {
        BackendDiagnostics {
            name: "ExifTool".to_string(),
            version: self.version.clone(),
        }
    }
}

/// ExifTool's message, shortened, on one line.
fn brief(message: &str) -> String {
    let line: String = message.split_whitespace().collect::<Vec<_>>().join(" ");
    line.chars().take(300).collect()
}

/// Parses the JSON of a physical read of one file into a snapshot.
pub fn parse_read(stdout: &[u8]) -> Result<Snapshot> {
    parse_own(stdout, &|key| Some(key.to_string()))
}

/// The same for the keys that `own` gives, as it gives them.
fn parse_own(stdout: &[u8], own: &dyn Fn(&str) -> Option<String>) -> Result<Snapshot> {
    let malformed =
        |what: &str| Error::protocol(format!("ExifTool's answer to a read is not what was asked for: {what}"));
    let json: serde_json::Value = serde_json::from_slice(stdout).map_err(|e| malformed(&e.to_string()))?;
    let files = json.as_array().ok_or_else(|| malformed("not a list"))?;
    let [file] = files.as_slice() else {
        return Err(malformed("not exactly one file"));
    };
    let tags = file.as_object().ok_or_else(|| malformed("not an object"))?;
    let mut occurrences = Vec::with_capacity(tags.len());
    for (key, value) in tags {
        let Some((family0, group, copy, path, name)) = own(key).as_deref().and_then(parse_key) else {
            continue;
        };
        occurrences.push(TagOccurrence {
            family0,
            tag: TagId { group, name },
            copy,
            path,
            value: value_of(value),
            note_of: None,
        });
    }
    Ok(Snapshot { occurrences })
}

/// Splits a key of `-G0:1:4:5` output: `Family0[:Family1][:CopyN]:Path:Name`. ExifTool leaves
/// family 1 out where it equals family 0, and the copy number out for a first occurrence.
pub fn parse_key(key: &str) -> Option<(String, String, u32, String, String)> {
    let mut parts: Vec<&str> = key.split(':').collect();
    if parts.len() < 2 {
        // "SourceFile" and anything else without a group is not a tag.
        return None;
    }
    let name = parts.pop()?.to_string();
    let family0 = parts.remove(0).to_string();
    let mut copy = 0;
    parts.retain(
        |part| match part.strip_prefix("Copy").and_then(|n| n.parse::<u32>().ok()) {
            Some(n) => {
                copy = n;
                false
            }
            None => true,
        },
    );
    // ExifTool prints a group name only once where neighbouring families have the same name:
    // `File:System:FileName` is family 0 "File", family 1 "System" and path "System". The path
    // of a tag inside a JPEG file always starts with "JPEG", and of most inside a PNG with "PNG-" and
    // inside a HEIC with "MOV-".
    let is_path = |part: &str| ["JPEG", "PNG-", "MOV-"].iter().any(|start| part.starts_with(start));
    let (group, path) = match parts.as_slice() {
        [] => (family0.clone(), String::new()),
        [only] if is_path(only) => (family0.clone(), only.to_string()),
        [only] => (only.to_string(), only.to_string()),
        [group, rest @ ..] => (group.to_string(), rest.join(":")),
    };
    Some((family0, group, copy, path, name))
}

pub fn value_of(value: &serde_json::Value) -> MetadataValue {
    use serde_json::Value;
    match value {
        Value::String(text) => match text
            .strip_prefix("(Binary data ")
            .and_then(|rest| rest.split_once(" bytes"))
        {
            Some((bytes, _)) if bytes.bytes().all(|b| b.is_ascii_digit()) => {
                MetadataValue::Unsupported(format!("binary data, {bytes} bytes"))
            }
            _ => MetadataValue::Scalar(text.clone()),
        },
        Value::Array(items) => match items
            .iter()
            .map(|i| i.as_str().map(str::to_string))
            .collect::<Option<Vec<String>>>()
        {
            Some(texts) => MetadataValue::OrderedList(texts),
            None => MetadataValue::Structured(value.to_string()),
        },
        Value::Object(_) => MetadataValue::Structured(value.to_string()),
        other => MetadataValue::Scalar(other.to_string()),
    }
}
