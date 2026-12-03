//! The performance measurement before the migration release (SPEC.md §17.6, "For a release"):
//! latency percentiles, the metrics of the caches and of the worker,
//! cancellation, and the throughput of verified transactions for batches of 1, 100 and 1,000 photos
//! with the time of each of their steps.
//!
//! `cargo test` runs this with small numbers, as a check that it works. The measurement for
//! the gate record is the same program in a release build with the full numbers:
//!
//! ```text
//! FASTTAGGER_PERF_SIZE=full FASTTAGGER_PERF_REPORT=<file.json> \
//!     cargo test --release -p fasttagger --test perf
//! ```
//!
//! The writes alone, of batches of 1 and 10 photos, in a new folder on a share (the round
//! trips of a write to a NAS); the folder and everything in it is removed at the end:
//!
//! ```text
//! FASTTAGGER_PERF_WRITES=1,10 FASTTAGGER_PERF_PHOTOS_IN=<a folder on the share> \
//!     cargo test --release -p fasttagger --test perf
//! ```
//!
//! On macOS the same with every call on the file system and the time it took, by the step of the
//! transaction that it belongs to (`calls_on_the_file_system`), traced by `fs_usage`, which
//! only root may run, in a second terminal:
//!
//! ```text
//! mkdir -p ~/fasttagger-io-trace && sudo tools/mactrace.sh ~/fasttagger-io-trace
//! FASTTAGGER_PERF_IO_TRACE=~/fasttagger-io-trace FASTTAGGER_PERF_WRITES=1,10 \
//!     FASTTAGGER_PERF_PHOTOS_IN=<a folder on the share> cargo test --release -p fasttagger --test perf
//! ```
//!
//! What is asserted holds on any machine: every write commits, a cancelled write finishes at most
//! the photos in flight, a superseded selection is never answered, and a newer request for pictures
//! is answered before the older one goes on.
//!
//! The budget (SPEC.md §17.6), a development target, is in `perf_budget.json` beside this program, and the
//! same limits are in the gate record ("performance", "budget"): each limit with its unit, the
//! item of the budget that it belongs to, and the baseline of each platform. A full run in a release build checks each figure against its limit (`PASS` or `FAIL`
//! in the report's "budget") and against the baseline of its platform: a figure more than 25 % worse
//! is printed as `perf result: regression ...`. The figures of a slower machine do not fail
//! `cargo test`: the budget is for the named hardware. The gate run on that hardware sets
//! `FASTTAGGER_PERF_ENFORCE=1`, and then a limit that is not kept, or a regression, ends the run
//! with exit status 1 and `perf result: not ok`.
//!
//! The parts:
//! - `writes`: `Engine::write` (what the worker calls for Write Changed Metadata) for a batch of new
//!   photos in a folder of their own, each time with a keyword staged for every photo. The time of
//!   each step of the transaction comes from the hook that the failure injection uses
//!   (`Engine::set_fault`, SPEC.md §17.3), which here only looks at the clock and lets each step go
//!   on. Then the batch is restored (Restore batch), measured the same way.
//! - `cancellation`: Cancel during a write, a selection that a newer one replaces while it is read,
//!   and pictures that a newer screen replaces, each several times.
//! - `pictures`: the thumbnail service with the window's number of decoding threads and budgets:
//!   pictures decoded, from the memory cache and from the disk cache, with the service's counters.
//! - `worker`: the worker thread of the window, through its commands and events: reading a photo's
//!   fields (cold and remembered), staging, and how long a read waits behind a write.

use fasttagger::worker::{Cmd, Evt, Stager, Worker, WorkerConfig};
use fasttagger_core::commit::{FileOutcome, Step};
use fasttagger_core::engine::{Engine, PHOTOS_IN_FLIGHT, Settings, StageRequest};
use fasttagger_core::synth;
use fasttagger_core::thumbs::{self, DiskBudget, Thumb, ThumbKey, ThumbnailService};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::ThreadId;
use std::time::{Duration, Instant, SystemTime};

/// The longest that one wait of the measurement may take.
const WAIT: Duration = Duration::from_secs(600);
/// The window's budgets of the thumbnail service (crates/fasttagger/src/app.rs).
const PICTURE_MEMORY: u64 = 128 * 1024 * 1024;
const PICTURE_DISK: u64 = 256 * 1024 * 1024;
/// The size of a cell's picture that the window asks for at its usual zoom.
const EDGE: u32 = 256;
/// How many cells a screen of the window shows (Gate A's 1280x860 window shows 30 of them).
const SCREEN: usize = 30;

/// How much is measured (`FASTTAGGER_PERF_SIZE`).
struct Size {
    batches: Vec<usize>,
    /// How many times each kind of cancellation is measured.
    rounds: usize,
    /// How many photos a selection that is replaced holds.
    selection: usize,
    /// How many screens of pictures are asked for, one after the other.
    screens: usize,
    /// How many single photos the worker reads and stages one by one.
    singles: usize,
}

impl Size {
    fn of(name: &str) -> Option<Size> {
        match name {
            "full" => Some(Size {
                batches: vec![1, 100, 1000],
                rounds: 20,
                selection: 90,
                screens: 10,
                singles: 100,
            }),
            "check" => Some(Size {
                batches: vec![1, 10],
                rounds: 3,
                selection: 60,
                screens: 2,
                singles: 5,
            }),
            _ => None,
        }
    }
}

fn millis(duration: Duration) -> f64 {
    (duration.as_secs_f64() * 10_000.0).round() / 10.0
}

/// Percentiles of some durations, in milliseconds, by the nearest rank.
fn spread(mut durations: Vec<Duration>) -> serde_json::Value {
    durations.sort();
    let at = |share: f64| {
        let rank = (durations.len() as f64 * share).ceil() as usize;
        durations.get(rank.max(1) - 1).copied().map_or(0.0, millis)
    };
    let total: Duration = durations.iter().sum();
    serde_json::json!({
        "count": durations.len(),
        "min_ms": durations.first().copied().map_or(0.0, millis),
        "p50_ms": at(0.5),
        "p90_ms": at(0.9),
        "p95_ms": at(0.95),
        "p99_ms": at(0.99),
        "max_ms": at(1.0),
        "mean_ms": if durations.is_empty() { 0.0 } else { millis(total / u32::try_from(durations.len()).unwrap_or(u32::MAX)) },
    })
}

/// Photos of a camera's size, with the embedded thumbnail and the orientation that a camera
/// writes (Gate A's camera profile), or small ones that are decoded whole (its plain profile). Their
/// times are set a minute back, so the disk cache keeps their pictures (it keeps no picture of a
/// file that changed less than three seconds ago).
fn photos(folder: &Path, count: usize, camera: bool) -> (Vec<PathBuf>, u64) {
    std::fs::create_dir_all(folder).expect("the folder of the photos");
    let mut bytes = 0;
    let made = (1..=count)
        .map(|i| {
            let seed = u32::try_from(i).unwrap_or(u32::MAX);
            let (width, height) = if camera { (4000, 3000) } else { (640, 480) };
            let mut spec = synth::JpegSpec {
                width,
                height,
                seed,
                ..synth::JpegSpec::default()
            };
            if camera {
                let thumbnail = synth::jpeg(&synth::JpegSpec {
                    width: 160,
                    height: 120,
                    seed,
                    ..synth::JpegSpec::default()
                })
                .unwrap();
                let orientation = 1 + u16::try_from(i % 8).unwrap_or(0);
                spec.segments
                    .push(synth::exif_segment(orientation, Some(&thumbnail)).unwrap());
            }
            if i % 10 == 0 {
                spec.segments
                    .push(synth::xmp_segment(&synth::xmp_packet(&["synthetic", &format!("serial {i}")])).unwrap());
            }
            let photo = folder.join(format!("IMG_{i:05}.jpg"));
            let made = synth::jpeg(&spec).unwrap();
            bytes += made.len() as u64;
            std::fs::write(&photo, made).unwrap();
            let file = std::fs::File::options().write(true).open(&photo).unwrap();
            file.set_modified(SystemTime::now() - Duration::from_secs(60)).unwrap();
            photo
        })
        .collect();
    (made, bytes)
}

fn describe(camera: bool) -> &'static str {
    if camera {
        "synthetic baseline JPEG, 4000x3000, with an EXIF block that holds a 160x120 thumbnail; every tenth with two XMP keywords"
    } else {
        "synthetic baseline JPEG, 640x480, no embedded thumbnail; every tenth with two XMP keywords"
    }
}

// ---- Writes ------------------------------------------------------------------------------

/// What the hook and the progress of a write saw, in their order.
enum Mark {
    /// A step of the transaction that runs on this thread: each photo in flight has a thread of its
    /// own.
    Step(Step, Instant, ThreadId),
    /// A photo is done (in the order of the photos).
    Done(Instant, bool),
}

/// What each part of the transaction is: the step that ends it, and what happens before it.
fn part_of(step: Step) -> &'static str {
    match step {
        Step::Recorded => {
            "1 preflight: the writer lock, the staged operations, reading and planning the photo, free space, the folder check, the reservation, and the journal's PREPARING"
        }
        Step::Prepared => "2 prepare: the backend writes the new file (a restore: the copy of the retained original)",
        Step::PreparedFlushed => "3 the prepared file gets the photo's attributes, is flushed and hashed",
        Step::PreparedRecorded => "4 the journal's PREPARED",
        Step::Verified => {
            "5 verify: the prepared file is read again, its structure and metadata compared with the plan, its attributes with the photo's"
        }
        Step::BackupCreated => "6 the copy of the photo is retained: copied, flushed, hashed, its folder synced",
        Step::CommittingRecorded => "7 the journal's COMMITTING",
        Step::BeforeReplace => "8 the last check: the photo's identity, its whole content hash, sidecars",
        Step::Replaced => "9 the replace",
        Step::StagingRemoved => {
            "10 the staging folder that the prepared file left is removed (on Windows through a handle that writes through)"
        }
        Step::PhotoFlushed => "11 the photo is flushed under its own name",
        Step::DestinationSynced => "12 the photo's folder is synced",
        Step::CommittedRecorded => "13 confirm: the files are looked at again, then the journal's COMMITTED",
        Step::ReplacedRemovalRecorded => {
            "14 (Windows) the journal says that the photo which the replace kept is removed next"
        }
        Step::ReplacedRemoved => "15 (Windows) the photo that the replace kept is removed",
        _ => "other steps",
    }
}

/// A transaction of a photo in flight, as its marks show it.
struct Transaction {
    begun: Instant,
    last: Instant,
    /// The first and the last step of its folder check, where it made one.
    folder: Option<(Instant, Instant)>,
}

/// Times a write or a restore from its marks: each photo, and each part of each photo's transaction.
/// The photos in flight beside one another ([`PHOTOS_IN_FLIGHT`]) each have a thread: a part is the
/// time from the step before it on the same thread, and a transaction is from its `Begun` to its last
/// step, with what it waited for beside the others (the store, the preparation, the folder check).
fn breakdown(marks: &[Mark], started: Instant, ended: Instant, photos: usize, bytes: u64) -> serde_json::Value {
    let mut per_photo = Vec::new();
    let mut transactions = Vec::new();
    let mut parts: BTreeMap<&'static str, Vec<Duration>> = BTreeMap::new();
    let mut folder_checks = Vec::new();
    let mut since = started;
    let mut committed = 0;
    let mut running: HashMap<ThreadId, Transaction> = HashMap::new();
    let mut ended_one = |transaction: Transaction| {
        transactions.push(transaction.last - transaction.begun);
        if let Some((first, latest)) = transaction.folder {
            folder_checks.push(latest - first);
        }
    };
    for mark in marks {
        match *mark {
            Mark::Step(Step::Begun, at, thread) => {
                // A transaction that is made anew begins again on the same thread.
                let begun = Transaction {
                    begun: at,
                    last: at,
                    folder: None,
                };
                if let Some(before) = running.insert(thread, begun) {
                    ended_one(before);
                }
            }
            Mark::Step(step, at, thread) => {
                let Some(transaction) = running.get_mut(&thread) else {
                    continue;
                };
                if matches!(step, Step::FolderCall(_) | Step::FolderLook(_)) {
                    transaction.folder = Some((transaction.folder.map_or(at, |(first, _)| first), at));
                    continue;
                }
                // Inside part 9, right before the replace call.
                if step == Step::ReplaceCall {
                    continue;
                }
                parts.entry(part_of(step)).or_default().push(at - transaction.last);
                transaction.last = at;
            }
            Mark::Done(at, ok) => {
                per_photo.push(at - since);
                committed += usize::from(ok);
                since = at;
            }
        }
    }
    running.into_values().for_each(ended_one);
    let total = ended - started;
    let summed: Duration = per_photo.iter().sum();
    let parts: serde_json::Map<String, serde_json::Value> = parts
        .into_iter()
        .map(|(part, durations)| {
            let all: Duration = durations.iter().sum();
            let share = (all.as_secs_f64() / total.as_secs_f64().max(1e-9) * 1000.0).round() / 1000.0;
            (
                part.to_string(),
                serde_json::json!({ "total_ms": millis(all), "share_of_the_batch": share, "per_photo": spread(durations) }),
            )
        })
        .collect();
    let seconds = total.as_secs_f64().max(1e-9);
    serde_json::json!({
        "photos": photos,
        "committed": committed,
        "total_ms": millis(total),
        "photos_per_second": (photos as f64 / seconds * 10.0).round() / 10.0,
        "megabytes_per_second": (bytes as f64 / 1e6 / seconds * 10.0).round() / 10.0,
        "per_photo": spread(per_photo),
        "outside_the_photos_ms": millis(total.saturating_sub(summed)),
        "photos_in_flight": PHOTOS_IN_FLIGHT,
        "transaction": spread(transactions),
        "parts": parts,
        "folder_check_within_preflight": spread(folder_checks),
        "note": "per_photo: from one photo done to the next, in their order (what each photo adds to the batch); transaction: each photo's, from its start to its last step, on its own thread beside the other photos in flight; parts: the steps of the transactions",
    })
}

fn is_committed(outcome: &FileOutcome) -> bool {
    matches!(outcome, FileOutcome::Committed { .. })
}

/// Writes a batch of `count` new photos and restores it, with the time of every step, and where
/// the calls on the file system are traced ([`CallTrace`]), with a mark of each step and batch.
fn write_batch(engine: &mut Engine, root: &Path, count: usize, trace: Option<&Arc<CallTrace>>) -> serde_json::Value {
    // The writes keep their copies, which the restore puts back (SPEC.md §8.8): the measured steps are
    // those of the budget, which was set with the copies kept.
    if !engine.settings().keep_originals {
        let settings = Settings {
            keep_originals: true,
            ..engine.settings().clone()
        };
        engine
            .save_configuration(engine.fields().to_vec(), settings, "user")
            .expect("the copies are kept");
    }
    let folder = root.join(format!("batch-{count}"));
    let (files, bytes) = photos(&folder, count, true);
    let staging = Instant::now();
    let staged = engine
        .stage(&StageRequest {
            files: files.clone(),
            field_id: "keywords".to_string(),
            text: "+++measured".to_string(),
        })
        .expect("the keyword is staged");
    let staged_in = staging.elapsed();
    assert_eq!(staged.staged.len(), count, "{:?}", staged.not_staged);

    let marks = Arc::new(Mutex::new(Vec::with_capacity(count * 16)));
    let seen = marks.clone();
    let traced = trace.cloned();
    engine.set_fault(Some(Box::new(move |step| {
        let mark = Mark::Step(step, Instant::now(), std::thread::current().id());
        seen.lock().unwrap().push(mark);
        if let Some(trace) = &traced {
            trace.step(step);
        }
        Ok(())
    })));
    let batch_mark = |what: &str| {
        if let Some(trace) = trace {
            trace.mark(&format!("{what}-{count}"));
        }
    };
    let cancel = AtomicBool::new(false);
    batch_mark("begin-write");
    let started = Instant::now();
    let written = engine
        .write(&cancel, &mut |_, outcome| {
            marks
                .lock()
                .unwrap()
                .push(Mark::Done(Instant::now(), is_committed(outcome)));
        })
        .expect("the write runs");
    let ended = Instant::now();
    batch_mark("end-write");
    let failures: Vec<&(String, FileOutcome)> = written.files.iter().filter(|(_, o)| !is_committed(o)).collect();
    assert!(failures.is_empty(), "not committed: {failures:?}");
    assert_eq!(written.files.len(), count);
    let write = breakdown(&marks.lock().unwrap(), started, ended, count, bytes);

    marks.lock().unwrap().clear();
    batch_mark("begin-restore");
    let started = Instant::now();
    let restored = engine
        .restore_batch(&written.batch_id, &cancel, &mut |_, outcome| {
            marks
                .lock()
                .unwrap()
                .push(Mark::Done(Instant::now(), is_committed(outcome)));
        })
        .expect("the restore runs");
    let ended = Instant::now();
    batch_mark("end-restore");
    assert!(
        restored.files.iter().all(|(_, outcome)| is_committed(outcome)),
        "{:?}",
        restored.files
    );
    assert_eq!(restored.files.len(), count);
    let restore = breakdown(&marks.lock().unwrap(), started, ended, count, bytes);
    engine.set_fault(None);
    serde_json::json!({
        "photo_bytes": bytes,
        "staged_ms": millis(staged_in),
        "write": write,
        "restore": restore,
    })
}

// ---- The calls of the writes on the file system (macOS) ----------------------------------

/// How long the trace may take to begin, and to end with what it held.
const TRACE_START: Duration = Duration::from_secs(60);
const TRACE_END: Duration = Duration::from_secs(600);

/// The calls of this process on the file system, with the time that each took, traced by an
/// administrator of the machine (`FASTTAGGER_PERF_IO_TRACE=<folder>`, with the writes alone): on
/// macOS `sudo tools/mactrace.sh <folder>` runs `fs_usage -w -f filesys` for the process that asks,
/// through files in that folder, as for the scale run (scale.rs `IoTrace`): `<process>.start` asks for
/// the trace and `<process>.started` says that it runs; `<process>.stop` ends it, and
/// `<process>.stopped` says that `fs_usage` has ended, with what it printed in `<process>.trace` and
/// `<process>.errors`; `<process>.failed` says what went wrong instead.
///
/// The trace has the thread of each call, not its name, so the threads show themselves: each step of
/// a transaction opens, on the thread of its photo, a file that is not there, whose name says the
/// thread and the step ([`CallTrace::step`]); the thread that writes a batch marks its beginning and
/// its end. The calls of a photo's thread up to the mark of a step are those of the part of the
/// transaction that the step ends ([`fs_usage_calls`]). Which calls a write makes on a Mac's share,
/// and how long each takes there, is what it is for.
struct CallTrace {
    folder: PathBuf,
    scratch: tempfile::TempDir,
}

impl CallTrace {
    /// Starts the trace, where the environment names a folder for it.
    fn start() -> Option<CallTrace> {
        let folder = std::env::var_os("FASTTAGGER_PERF_IO_TRACE").filter(|value| !value.is_empty())?;
        let trace = CallTrace {
            folder: PathBuf::from(folder),
            scratch: tempfile::tempdir().expect("a temporary folder"),
        };
        trace.ask("start", "started", TRACE_START);
        Some(trace)
    }

    /// Leaves a request and waits for the answer to it. Meanwhile it looks for `<process>.failed`
    /// every 100 ms, which is how `tools/mactrace.sh` sees that the trace has begun.
    fn ask(&self, request: &str, answer: &str, limit: Duration) -> String {
        let process = std::process::id();
        std::fs::write(self.folder.join(format!("{process}.{request}")), "").expect("the trace can be asked for");
        let answer = self.folder.join(format!("{process}.{answer}"));
        let failed = self.folder.join(format!("{process}.failed"));
        let deadline = Instant::now() + limit;
        loop {
            let failure = std::fs::read_to_string(&failed).ok();
            assert_eq!(failure, None, "the trace of the calls on the file system failed");
            if answer.exists() {
                return std::fs::read_to_string(&answer).expect("the answer can be read");
            }
            assert!(
                Instant::now() < deadline,
                "no answer to {request:?} from the trace of the calls on the file system: is `sudo tools/mactrace.sh {}` running, and what do the errors in its terminal say?",
                self.folder.display()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// An open of a file that is not there, for the trace to hold its name, on this thread.
    fn mark(&self, what: &str) {
        let name = format!("fasttagger-perf-{}-{what}", std::process::id());
        assert!(
            std::fs::File::open(self.scratch.path().join(name)).is_err(),
            "a mark is a file that is not there"
        );
    }

    /// The mark of a step of the transaction that runs on this thread, as `photo-3.Prepared`.
    fn step(&self, step: Step) {
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("thread").replace(' ', "-");
        self.mark(&format!("{name}.{step:?}"));
    }

    /// Ends the trace and gives what it held, by batch ([`fs_usage_calls`]). What `fs_usage`
    /// reported (a buffer overrun loses calls) is given with it; nothing here fails the measurement.
    fn finish(self) -> serde_json::Value {
        let ended = self.ask("stop", "stopped", TRACE_END);
        let process = std::process::id();
        let trace = self.folder.join(format!("{process}.trace"));
        let errors = self.folder.join(format!("{process}.errors"));
        let printed = std::fs::File::open(&trace).expect("what fs_usage printed");
        let mut held = fs_usage_calls(std::io::BufReader::new(printed), process);
        let reported = std::fs::read_to_string(&errors).expect("what fs_usage reported");
        held["ended"] = ended.into();
        held["buffer_overruns"] = reported.matches("buffer overrun").count().into();
        held["reported"] = reported.lines().take(5).map(names_shaped).collect::<Vec<_>>().into();
        std::fs::remove_file(&trace).expect("the trace can be removed");
        std::fs::remove_file(&errors).expect("the trace can be removed");
        held
    }
}

/// A call of a thread as a line of `fs_usage -w` shows it: `HH:MM:SS.uuuuuu  <call> <its arguments>
/// <path> <elapsed> [W] <command>.<thread>`, with the seconds that it took where the line has them, and
/// whether the thread was off the processor in it (`W`).
struct TracedCall<'a> {
    call: &'a str,
    thread: u64,
    seconds: Option<f64>,
    waited: bool,
}

fn traced_call(line: &str) -> Option<TracedCall<'_>> {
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
    if !is_time || thread.is_empty() || !thread.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let mut before = words.next_back();
    let waited = before == Some("W");
    if waited {
        before = words.next_back();
    }
    let seconds = before
        .filter(|word| word.contains('.') && word.bytes().all(|byte| byte.is_ascii_digit() || byte == b'.'))
        .and_then(|word| word.parse().ok());
    Some(TracedCall {
        call,
        thread: thread.parse().ok()?,
        seconds,
        waited,
    })
}

/// The last part of the path in a line of `fs_usage`, where it has one.
fn file_of(line: &str) -> Option<&str> {
    let (_, file) = line.rsplit_once('/')?;
    file.split("  ").next().map(str::trim).filter(|file| !file.is_empty())
}

/// What kind of file a name is, with what only one file has left out: a run of 16 hex digits and
/// more is `<id>`, any other run of digits `#`, and a temporary folder `.tmp…`. A name of any other
/// shape than those that FastTagger and this measurement give their files is `other`: what else a
/// line names may be a folder of the user's.
fn shape_of(name: &str) -> String {
    const KNOWN: [&str; 26] = [
        "IMG_#.jpg",
        "prepared.jpg",
        "<id>.jpg",
        "<id>",
        "#",
        "batch-#",
        ".fasttagger",
        "staging",
        "originals",
        "check-<id>",
        ".fasttagger-check-<id>",
        ".fasttagger-check-<id>.old",
        ".fasttagger-check-<id>.new",
        "prepared",
        "kept",
        "._IMG_#.jpg",
        "._prepared.jpg",
        "._<id>.jpg",
        "._<id>",
        "._#",
        "locks",
        "<id>.lock",
        "fasttagger.sqlite#",
        "fasttagger.sqlite#-wal",
        "fasttagger.sqlite#-shm",
        "fasttagger.sqlite#-journal",
    ];
    if name.starts_with(".tmp") {
        return ".tmp…".to_string();
    }
    if let Some(mark) = name.strip_prefix("fasttagger-perf-") {
        return format!("mark {}", mark.split_once('-').map_or("", |(_, what)| what));
    }
    let mut shaped = String::new();
    let mut run = String::new();
    let end_run = |run: &mut String, shaped: &mut String| {
        if run.len() >= 16 {
            shaped.push_str("<id>");
        } else {
            let mut digits = false;
            for c in run.chars() {
                if c.is_ascii_digit() {
                    if !digits {
                        shaped.push('#');
                    }
                    digits = true;
                } else {
                    shaped.push(c);
                    digits = false;
                }
            }
        }
        run.clear();
    };
    for c in name.chars() {
        if c.is_ascii_hexdigit() {
            run.push(c);
        } else {
            end_run(&mut run, &mut shaped);
            shaped.push(c);
        }
    }
    end_run(&mut run, &mut shaped);
    // The process's own questions to the trace: `<process>.failed` and the like.
    let protocol = ["#.start", "#.started", "#.stop", "#.stopped", "#.failed"];
    if KNOWN.contains(&shaped.as_str()) || protocol.contains(&shaped.as_str()) {
        shaped
    } else {
        "other".to_string()
    }
}

/// A line with every path in it cut to the shape of its last part ([`shape_of`]).
fn names_shaped(line: &str) -> String {
    line.split_whitespace()
        .map(|word| match word.rsplit_once('/') {
            Some((_, name)) => shape_of(name),
            None => word.to_string(),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The sum of the calls of one kind.
#[derive(Default)]
struct CallSum {
    count: u64,
    /// Of those, the ones that show the time they took.
    timed: u64,
    seconds: f64,
    longest: f64,
    /// The ones in which the thread was off the processor (`W`).
    waited: u64,
    /// The ones that failed (an error number in brackets in place of a handle).
    failed: u64,
    files: BTreeMap<String, u64>,
}

/// Calls by their kind: the name of the call, with the command of an `fcntl` in angle brackets.
type Calls = BTreeMap<String, CallSum>;

fn add_call(calls: &mut Calls, line: &str, call: &TracedCall<'_>) {
    let command = line
        .split_whitespace()
        .skip(2)
        .find(|word| word.starts_with('<') && word.ends_with('>'));
    let kind = match command {
        Some(command) => format!("{} {command}", call.call),
        None => call.call.to_string(),
    };
    let sum = calls.entry(kind).or_default();
    sum.count += 1;
    if let Some(seconds) = call.seconds {
        sum.timed += 1;
        sum.seconds += seconds;
        sum.longest = sum.longest.max(seconds);
    }
    sum.waited += u64::from(call.waited);
    // `fs_usage` prints the error number of a failed call as `[%3d]`, in place of a handle or
    // after one: `[  2]`, `F=9[ 35]`.
    let arguments = line.split_once(call.call).map_or("", |(_, rest)| rest);
    let failed = arguments.split('[').skip(1).any(|after| {
        after.split_once(']').is_some_and(|(number, _)| {
            let number = number.trim_start();
            !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
        })
    });
    sum.failed += u64::from(failed);
    if let Some(file) = file_of(line) {
        *sum.files.entry(shape_of(file)).or_default() += 1;
    }
}

fn calls_json(calls: &Calls) -> serde_json::Value {
    let total: f64 = calls.values().map(|sum| sum.seconds).sum();
    let count: u64 = calls.values().map(|sum| sum.count).sum();
    let kinds: serde_json::Map<String, serde_json::Value> = calls
        .iter()
        .map(|(kind, sum)| {
            (
                kind.clone(),
                serde_json::json!({
                    "count": sum.count,
                    "timed": sum.timed,
                    "total_ms": (sum.seconds * 10_000.0).round() / 10.0,
                    "longest_ms": (sum.longest * 10_000.0).round() / 10.0,
                    "waited": sum.waited,
                    "failed": sum.failed,
                    "files": sum.files,
                }),
            )
        })
        .collect();
    serde_json::json!({
        "calls": count,
        "total_ms": (total * 10_000.0).round() / 10.0,
        "by_kind": kinds,
    })
}

/// What `fs_usage -w -f filesys <process>` printed during the writes, by batch (`write 10`, `restore
/// 10`, ...): for each step of the transactions the calls of the photos' threads up to its mark, summed
/// over the photos (`by_step`, named by the step as `Step` prints it); the calls of those threads after
/// their last mark (the staging folder's removal, `after_the_last_step`); and those of every other
/// thread (`other_threads`: the thread that writes the batch and gives the outcomes on). The time of a
/// call is the one that `fs_usage` shows, from its start to its end; the parts of photos in flight
/// beside one another overlap. `slowest` are the batch's longest calls. File names are given by their
/// shape only ([`shape_of`]).
fn fs_usage_calls(mut printed: impl std::io::BufRead, process: u32) -> serde_json::Value {
    #[derive(Default)]
    struct Batch {
        by_step: BTreeMap<String, Calls>,
        after_last_step: Calls,
        other_threads: Calls,
        /// The calls of each photo's thread since its last mark: (line, call).
        since_mark: HashMap<u64, Calls>,
        slowest: Vec<(f64, String)>,
    }
    let mark = format!("fasttagger-perf-{process}-");
    let opens = [
        "open",
        "openat",
        "open_extended",
        "open_dprotected",
        "guarded_open_np",
        "guarded_open_dprotected_np",
    ];
    let mut batches = serde_json::Map::new();
    let mut batch: Option<(String, Batch)> = None;
    let (mut lines, mut not_understood, mut first_not_understood, mut marks) = (0_u64, 0_u64, Vec::new(), 0_u64);
    let mut bytes = Vec::new();
    loop {
        bytes.clear();
        if printed.read_until(b'\n', &mut bytes).expect("the trace can be read") == 0 {
            break;
        }
        let text = String::from_utf8_lossy(&bytes);
        let line = text.trim_end();
        if line.is_empty() {
            continue;
        }
        lines += 1;
        let Some(call) = traced_call(line) else {
            not_understood += 1;
            if first_not_understood.len() < 5 {
                first_not_understood.push(names_shaped(line));
            }
            continue;
        };
        // The storage device's own work has its kind in brackets (RdData[S]); paging is the
        // program's memory. Neither is a call of the writes.
        if call.call.ends_with(']') || call.call.starts_with("PAGE_") {
            continue;
        }
        let marked = file_of(line)
            .filter(|_| opens.contains(&call.call))
            .and_then(|file| file.strip_prefix(&mark));
        if let Some(what) = marked {
            marks += 1;
            if let Some(name) = what.strip_prefix("begin-") {
                batch = Some((name.replace('-', " "), Batch::default()));
            } else if let Some(name) = what.strip_prefix("end-") {
                if let Some((begun, mut ended)) = batch.take() {
                    assert_eq!(begun, name.replace('-', " "), "a batch ends that has not begun");
                    for calls in std::mem::take(&mut ended.since_mark).into_values() {
                        for (kind, sum) in calls {
                            merge(ended.after_last_step.entry(kind).or_default(), sum);
                        }
                    }
                    ended.slowest.sort_by(|a, b| b.0.total_cmp(&a.0));
                    ended.slowest.truncate(40);
                    let by_step: serde_json::Map<String, serde_json::Value> = ended
                        .by_step
                        .iter()
                        .map(|(step, calls)| (step.clone(), calls_json(calls)))
                        .collect();
                    batches.insert(
                        begun,
                        serde_json::json!({
                            "by_step": by_step,
                            "after_the_last_step": calls_json(&ended.after_last_step),
                            "other_threads": calls_json(&ended.other_threads),
                            "slowest": ended.slowest.iter().map(|(_, what)| what.clone()).collect::<Vec<_>>(),
                        }),
                    );
                }
            } else if let (Some((_, batch)), Some((_, step))) = (batch.as_mut(), what.split_once('.')) {
                // The calls of this thread since its mark before are those of the part that this
                // step ends.
                let calls = batch.since_mark.remove(&call.thread).unwrap_or_default();
                let into = batch.by_step.entry(step.to_string()).or_default();
                for (kind, sum) in calls {
                    merge(into.entry(kind).or_default(), sum);
                }
                batch.since_mark.entry(call.thread).or_default();
            }
            continue;
        }
        let Some((_, batch)) = batch.as_mut() else {
            continue;
        };
        if let Some(seconds) = call.seconds {
            let file = file_of(line).map(shape_of).unwrap_or_default();
            batch
                .slowest
                .push((seconds, format!("{:.1} ms {} {file}", seconds * 1000.0, call.call)));
        }
        match batch.since_mark.get_mut(&call.thread) {
            Some(calls) => add_call(calls, line, &call),
            None => add_call(&mut batch.other_threads, line, &call),
        }
    }
    serde_json::json!({
        "lines": lines,
        "marks": marks,
        "lines_not_understood": not_understood,
        "first_lines_not_understood": first_not_understood,
        "batches": batches,
        "note": "every call that fs_usage -w -f filesys showed of this process during each batch (tools/mactrace.sh, run as root), with the time that it took as fs_usage shows it; by_step: the calls of the photos' threads up to the mark of each step of their transactions, summed over the photos; files: the shapes of the last parts of the names that the calls were about",
    })
}

/// [`fs_usage_calls`] on lines as `fs_usage -w -f filesys` prints them (the formats that scale.rs's
/// reader takes, which a Mac's trace has shown), so that what it sums is known before a Mac
/// relies on it: the marks of two batches and of the steps of two photos in flight, a thread that
/// waited, a failed call, an `fcntl` with its command, the storage device's work, a line that is no
/// call, and the name of a folder of the user's.
fn check_the_reader_of_fs_usage_calls() {
    let line = |call: &str, arguments: &str, path: &str, elapsed: &str, thread: u64| {
        format!("12:00:00.000123  {call:<17}{arguments:<24}   {path:<120}   {elapsed}   perf-1a2b3c4d.{thread}\n")
    };
    let folder = "/private/var/folders/xy/abc/T/.tmpQ1w2E3";
    let share = "/Volumes/Our Photos/2026 Holiday/.tmpZ9y8X7/batch-10";
    let mark = |what: &str, thread: u64| {
        line(
            "open",
            "      [  2] (R_____)",
            &format!("{folder}/fasttagger-perf-4242-{what}"),
            "0.000011",
            thread,
        )
    };
    let staging = format!("{share}/.fasttagger/staging/0123456789abcdef0123456789abcdef");
    let printed = [
        mark("begin-write-10", 70),
        mark("photo-1.Begun", 71),
        mark("photo-2.Begun", 72),
        line(
            "open",
            " F=4      (R_____)",
            &format!("{share}/IMG_00001.jpg"),
            "0.093000",
            71,
        ),
        line("read", " F=4  B=0x6a000", "", "0.280000 W", 71),
        line(
            "stat64",
            "      [  2]",
            &format!("{share}/._IMG_00002.jpg"),
            "0.094000",
            72,
        ),
        line("getattrlist", "", "/Volumes/Our Photos/2026 Holiday", "0.090000", 72),
        mark("photo-1.Recorded", 71),
        line("mkdir", " [ 17]", &staging, "0.700000", 71),
        line("fcntl", " F=5  <FULLFSYNC>", "", "0.200000", 72),
        line(
            "RdData[S]",
            " D=0x0012abcd  B=0x4000 /dev/disk3s5",
            &format!("{share}/IMG_00001.jpg"),
            "0.000500",
            71,
        ),
        mark("photo-2.Recorded", 72),
        line("write", " F=3  B=0x40", "", "0.000020", 70),
        mark("photo-1.Prepared", 71),
        line("rmdir", "", &staging, "0.300000", 71),
        mark("end-write-10", 70),
        line(
            "open",
            " F=6      (R_____)",
            &format!("{share}/IMG_00003.jpg"),
            "0.100000",
            71,
        ),
        "fs_usage: something that is no call\n".to_string(),
    ]
    .concat();
    let held = fs_usage_calls(printed.as_bytes(), 4242);
    let batch = &held["batches"]["write 10"];
    let kind = |of: &serde_json::Value, step: &str, kind: &str| of["by_step"][step]["by_kind"][kind].clone();
    let photo_1 = kind(batch, "Recorded", "read");
    assert_eq!(
        (&photo_1["count"], &photo_1["total_ms"], &photo_1["waited"]),
        (&1.into(), &280.0.into(), &1.into()),
        "{held:#}"
    );
    assert_eq!(kind(batch, "Recorded", "open")["files"]["IMG_#.jpg"], 1, "{held:#}");
    // Both photos' calls up to their own Recorded, summed: the user's folder is only "other".
    assert_eq!(kind(batch, "Recorded", "stat64")["failed"], 1, "{held:#}");
    assert_eq!(kind(batch, "Recorded", "stat64")["files"]["._IMG_#.jpg"], 1, "{held:#}");
    assert_eq!(kind(batch, "Recorded", "getattrlist")["files"]["other"], 1, "{held:#}");
    assert_eq!(batch["by_step"]["Recorded"]["calls"], 5, "{held:#}");
    assert_eq!(
        kind(batch, "Recorded", "fcntl <FULLFSYNC>")["total_ms"],
        200.0,
        "{held:#}"
    );
    let made = kind(batch, "Prepared", "mkdir");
    assert_eq!(
        (&made["failed"], &made["files"]["<id>"]),
        (&1.into(), &1.into()),
        "{held:#}"
    );
    assert_eq!(batch["by_step"]["Prepared"]["calls"], 1, "{held:#}");
    assert_eq!(batch["after_the_last_step"]["by_kind"]["rmdir"]["count"], 1, "{held:#}");
    assert_eq!(batch["other_threads"]["by_kind"]["write"]["count"], 1, "{held:#}");
    assert_eq!(batch["slowest"][0], "700.0 ms mkdir <id>", "{held:#}");
    assert_eq!(held["marks"], 7, "{held:#}");
    assert_eq!(held["lines_not_understood"], 1, "{held:#}");
    let text = held.to_string();
    for private in ["Our Photos", "Holiday", "2026"] {
        assert!(!text.contains(private), "{private:?} in {held:#}");
    }
}

/// What the trace held, in lines to post as they are (`perf calls: ...`): for each batch and each
/// part of it, its calls and their time, and the kinds of call that took most of it (each that took
/// a tenth of the part or more, the longest four at least), with their count and the shapes of
/// their files; then the batch's longest calls. Names are only shapes ([`shape_of`]).
fn call_summary(calls: &serde_json::Value) -> Vec<String> {
    let mut lines = vec![format!(
        "perf calls: trace of {} lines, {} marks, {} not understood, {} buffer overruns",
        calls["lines"], calls["marks"], calls["lines_not_understood"], calls["buffer_overruns"]
    )];
    let Some(batches) = calls["batches"].as_object() else {
        return lines;
    };
    let ms = |value: &serde_json::Value| value["total_ms"].as_f64().unwrap_or_default();
    for (batch, held) in batches {
        let mut parts: Vec<(String, &serde_json::Value)> = held["by_step"]
            .as_object()
            .map(|steps| steps.iter().map(|(step, sums)| (step.clone(), sums)).collect())
            .unwrap_or_default();
        parts.push(("after the last step".to_string(), &held["after_the_last_step"]));
        parts.push(("other threads".to_string(), &held["other_threads"]));
        for (part, sums) in parts {
            if sums["calls"].as_u64().unwrap_or_default() == 0 {
                continue;
            }
            let mut kinds: Vec<(&String, &serde_json::Value)> = sums["by_kind"]
                .as_object()
                .map(|kinds| kinds.iter().collect())
                .unwrap_or_default();
            kinds.sort_by(|a, b| ms(b.1).total_cmp(&ms(a.1)));
            let most: Vec<String> = kinds
                .iter()
                .enumerate()
                .filter(|(at, (_, sum))| *at < 4 || ms(sum) >= ms(sums) / 10.0)
                .map(|(_, (kind, sum))| {
                    format!(
                        "{kind} {}x {} ms{} {}",
                        sum["count"],
                        ms(sum),
                        match sum["failed"].as_u64() {
                            Some(failed) if failed > 0 => format!(" ({failed} failed)"),
                            _ => String::new(),
                        },
                        sum["files"]
                    )
                })
                .collect();
            lines.push(format!(
                "perf calls: {batch} | {part} | {} calls {} ms | {}",
                sums["calls"],
                ms(sums),
                most.join("; ")
            ));
        }
        let slowest: Vec<&str> = held["slowest"]
            .as_array()
            .map(|slowest| slowest.iter().take(12).filter_map(serde_json::Value::as_str).collect())
            .unwrap_or_default();
        lines.push(format!("perf calls: {batch} | longest | {}", slowest.join("; ")));
    }
    lines
}

/// Adds the calls of one kind to another sum of them.
fn merge(into: &mut CallSum, from: CallSum) {
    into.count += from.count;
    into.timed += from.timed;
    into.seconds += from.seconds;
    into.longest = into.longest.max(from.longest);
    into.waited += from.waited;
    into.failed += from.failed;
    for (file, count) in from.files {
        *into.files.entry(file).or_default() += count;
    }
}

// ---- The worker ----------------------------------------------------------------------------

/// The worker of the window, with what it tells and when that arrived.
struct Running {
    worker: Worker,
    events: Receiver<(Instant, Evt)>,
}

impl Running {
    fn start(data: &Path) -> Running {
        Running::start_with(data, || {})
    }

    /// The worker, with `after_photo` called on its own thread after each `Evt::Progress` is sent:
    /// what blocks there holds the worker before it starts its next photo.
    fn start_with(data: &Path, after_photo: impl Fn() + Send + 'static) -> Running {
        let (sender, events) = channel();
        let worker = Worker::start(
            WorkerConfig {
                data_dir: data.to_path_buf(),
                fpt_folder: None,
                home_trash: None,
                settings_file: None,
            },
            move |evt| {
                let photo = matches!(evt, Evt::Progress { .. });
                let _ = sender.send((Instant::now(), evt));
                if photo {
                    after_photo();
                }
            },
        )
        .expect("the worker starts");
        let running = Running { worker, events };
        running.until("the recovery at the start", |evt| matches!(evt, Evt::Recovered(_)));
        running
    }

    /// The first event that `wanted` says yes to, and when it arrived. What comes before it is
    /// handed to `others`.
    fn until_seeing(
        &self,
        what: &str,
        mut wanted: impl FnMut(&Evt) -> bool,
        mut others: impl FnMut(Instant, &Evt),
    ) -> (Instant, Evt) {
        let started = Instant::now();
        loop {
            // A wait that is over gives a timeout at once.
            let received = self.events.recv_timeout(WAIT.saturating_sub(started.elapsed()));
            assert!(received.is_ok(), "no {what}: {:?}", received.as_ref().err());
            let Ok((at, evt)) = received else { unreachable!() };
            if wanted(&evt) {
                return (at, evt);
            }
            others(at, &evt);
        }
    }

    fn until(&self, what: &str, wanted: impl FnMut(&Evt) -> bool) -> (Instant, Evt) {
        self.until_seeing(what, wanted, |_, _| {})
    }

    fn send(&self, cmd: Cmd) -> Instant {
        let sent = Instant::now();
        self.worker.send(cmd).expect("the worker takes the command");
        sent
    }

    fn view(&self, generation: u64, photo: &Path) -> Duration {
        let sent = self.send(Cmd::View {
            generation,
            photos: vec![photo.to_path_buf()],
        });
        let (at, evt) = self.until("the view", |evt| matches!(evt, Evt::View { .. }));
        let Evt::View {
            generation: of, result, ..
        } = evt
        else {
            unreachable!()
        };
        assert_eq!(of, generation);
        result.expect("the photo is read");
        at - sent
    }

    fn stage(&self, photos: &[PathBuf], keyword: &str) -> Duration {
        let sent = self.send(Cmd::Stage {
            from: Stager::Fields,
            photos: photos.to_vec(),
            entries: vec![("keywords".to_string(), format!("+++{keyword}"))],
        });
        let (at, evt) = self.until("the staging", |evt| matches!(evt, Evt::Staged { .. }));
        let Evt::Staged { results, .. } = evt else {
            unreachable!()
        };
        for (_, result) in results {
            let report = result.expect("staged");
            assert_eq!(report.staged.len(), photos.len(), "{:?}", report.not_staged);
        }
        at - sent
    }
}

fn worker_part(root: &Path, size: &Size) -> serde_json::Value {
    let data = root.join("worker-data");
    let folder = root.join("worker-photos");
    let count = size.singles * 2 + size.rounds * (size.selection + 1) + size.singles;
    let (files, _) = photos(&folder, count, true);
    let running = Running::start(&data);
    let mut generation = 0;
    let mut next = files.iter();

    // A photo's fields, read for the Metadata panel: never read before, and then again.
    let singles: Vec<&PathBuf> = next.by_ref().take(size.singles).collect();
    let cold: Vec<Duration> = singles
        .iter()
        .map(|photo| {
            generation += 1;
            running.view(generation, photo)
        })
        .collect();
    let warm: Vec<Duration> = singles
        .iter()
        .map(|photo| {
            generation += 1;
            running.view(generation, photo)
        })
        .collect();
    // A keyword typed for one photo: from Change to the answer that it is in SQLite.
    let staging: Vec<Duration> = singles
        .iter()
        .enumerate()
        .map(|(i, photo)| running.stage(&[(*photo).clone()], &format!("single {i}")))
        .collect();

    // A read while those are written: the worker does one command at a time.
    let reading_while_writing = {
        let other = next.next().expect("a photo").clone();
        let sent = running.send(Cmd::Write);
        let waiting = Instant::now();
        generation += 1;
        let asked = generation;
        running.send(Cmd::View {
            generation: asked,
            photos: vec![other],
        });
        let mut written_at = None;
        let (viewed, _) = running.until_seeing(
            "the view after the write",
            |evt| matches!(evt, Evt::View { .. }),
            |at, evt| {
                if let Evt::Written(report) = evt {
                    let report = report.as_ref().expect("the write runs");
                    assert!(report.files.iter().all(|(_, outcome)| is_committed(outcome)));
                    written_at = Some(at);
                }
            },
        );
        let written_at = written_at.expect("the write ended before the view");
        serde_json::json!({
            "photos_written": singles.len(),
            "write_ms": millis(written_at - sent),
            "view_answered_ms": millis(viewed - waiting),
            "view_after_the_write_ended_ms": millis(viewed.saturating_duration_since(written_at)),
        })
    };

    // Cancel: a selection is read, and a newer one replaces it after the first progress.
    let mut replaced = Vec::new();
    for _ in 0..size.rounds {
        let selection: Vec<PathBuf> = next.by_ref().take(size.selection).cloned().collect();
        let newer = next.next().expect("a photo").clone();
        generation += 1;
        let older = generation;
        running.send(Cmd::View {
            generation: older,
            photos: selection,
        });
        running.until(
            "the progress of the older selection",
            |evt| matches!(evt, Evt::ViewProgress { generation, .. } if *generation == older),
        );
        generation += 1;
        let asked = generation;
        let sent = running.send(Cmd::View {
            generation: asked,
            photos: vec![newer],
        });
        let (at, evt) = running.until("the newer selection", |evt| matches!(evt, Evt::View { .. }));
        let Evt::View { generation: of, .. } = evt else {
            unreachable!()
        };
        assert_eq!(of, asked, "the older selection was answered");
        replaced.push(at - sent);
    }
    serde_json::json!({
        "photo_kind": describe(true),
        "view_of_one_photo_read_first": spread(cold),
        "view_of_one_photo_remembered": spread(warm),
        "stage_one_keyword_for_one_photo": spread(staging),
        "a_view_sent_after_a_write": reading_while_writing,
        "selection_replaced_while_it_is_read": {
            "older_selection_photos": size.selection,
            "newer_view_answered": spread(replaced),
            "note": "the older selection is replaced once the worker said that 20 of its photos are read; the time is from the newer View to its answer. The older one is never answered (asserted)",
        },
        "note": "the worker thread of the window (fasttagger::worker), driven by its commands; each time is from the command to the event that answers it. The engine remembers what it read of photos that did not change: that is the remembered view",
    })
}

/// Where the worker is in a round of the cancelled write. The test decides the order, not the clock:
/// the worker waits after its `at`-th photo of the round until the test lets it go on, and after any
/// later photo until the cancel is given. So the cancel always comes before a further photo starts,
/// however loaded the host is.
#[derive(Default)]
struct Round {
    photos: usize,
    at: usize,
    go_on: bool,
    cancelled: bool,
}

/// The rounds of the cancelled write, shared by the test and the worker's thread.
#[derive(Default)]
struct Rounds {
    round: Mutex<Round>,
    changed: Condvar,
}

impl Rounds {
    /// On the worker's thread, after a photo of the write is done.
    fn photo_done(&self) {
        let mut round = self.round.lock().unwrap();
        round.photos += 1;
        let (photos, at) = (round.photos, round.at);
        if photos >= at {
            let wait = |round: &mut Round| if photos == at { !round.go_on } else { !round.cancelled };
            let _ = self.changed.wait_timeout_while(round, WAIT, wait).unwrap();
        }
    }

    fn set(&self, change: impl FnOnce(&mut Round)) {
        change(&mut self.round.lock().unwrap());
        self.changed.notify_all();
    }
}

/// Lets a worker that a failed round still holds go on, so that it can end.
struct LetGo(Arc<Rounds>);

impl Drop for LetGo {
    fn drop(&mut self) {
        if let Ok(mut round) = self.0.round.lock() {
            round.go_on = true;
            round.cancelled = true;
        }
        self.0.changed.notify_all();
    }
}

/// Cancel during a write: after a few photos the worker is told to cancel, at a different moment of
/// the photos in flight each time. Measured: from the cancel to the end of the write.
fn write_cancellation(root: &Path, size: &Size, transaction: Duration) -> serde_json::Value {
    let data = root.join("cancel-data");
    let per_round = 4;
    // Each round: the photos done before the cancel, those in flight then, and one that is not started.
    let (files, _) = photos(
        &root.join("cancel-photos"),
        size.rounds * (per_round + PHOTOS_IN_FLIGHT + 1),
        true,
    );
    let rounds = Arc::new(Rounds::default());
    let held = rounds.clone();
    let running = Running::start_with(&data, move || held.photo_done());
    // Dropped before the worker.
    let _let_go = LetGo(rounds.clone());
    running.stage(&files, "cancelled");
    let mut latencies = Vec::new();
    let mut in_flight = Vec::new();
    let mut tails = Vec::new();
    let mut finished_after = Vec::new();
    for round in 0..size.rounds {
        rounds.set(|state| {
            *state = Round {
                at: per_round,
                ..Round::default()
            };
        });
        running.send(Cmd::Write);
        let mut done = 0;
        let mut cancelled = None;
        let mut after = 0;
        let mut last_photo = None;
        let (ended, evt) = running.until_seeing(
            "the end of the cancelled write",
            |evt| matches!(evt, Evt::Written(_)),
            |at, evt| {
                if let Evt::Progress { .. } = evt {
                    done += 1;
                    last_photo = Some(at);
                    // A photo counts when it was done after the cancel, not when its event is read.
                    if let Some(cancelled) = cancelled {
                        after += usize::from(at > cancelled);
                    } else if done == per_round {
                        // The worker waits after this photo: it goes on now, with the photos in flight
                        // and one more where there is room. A fifth more of a transaction each round,
                        // the cancel falls at another step of them; if the next photo is done first,
                        // the worker waits for the cancel before it starts another.
                        rounds.set(|state| state.go_on = true);
                        std::thread::sleep(transaction * u32::try_from(round % 5).unwrap_or(0) / 5);
                        cancelled = Some(Instant::now());
                        running.worker.cancel();
                        rounds.set(|state| state.cancelled = true);
                    }
                }
            },
        );
        let cancelled = cancelled.expect("the write was cancelled");
        let Evt::Written(report) = evt else { unreachable!() };
        let report = report.expect("the write runs");
        // SPEC.md §8.10, Cancel: no photo is started after it, and the photos in flight are finished.
        // Up to the cancel, the worker gave on `per_round` photos and was held after the next one: no
        // more than PHOTOS_IN_FLIGHT were started and not done by then.
        let started = report.files.len();
        assert!(
            started <= per_round + PHOTOS_IN_FLIGHT,
            "{started} photos were started, more than {per_round} done and {PHOTOS_IN_FLIGHT} in flight"
        );
        assert!(
            after <= PHOTOS_IN_FLIGHT,
            "{after} photos were finished after the cancel"
        );
        assert!(!report.not_started.is_empty(), "the cancel left no photo pending");
        assert!(report.files.iter().all(|(_, outcome)| is_committed(outcome)));
        let last_photo = last_photo.expect("a photo was written");
        latencies.push(ended - cancelled);
        in_flight.push(last_photo.saturating_duration_since(cancelled));
        tails.push(ended - last_photo.max(cancelled));
        finished_after.push(after);
    }
    serde_json::json!({
        "rounds": size.rounds,
        "cancel_to_end_of_write": spread(latencies.clone()),
        "of_it_the_rest_of_the_photos_in_flight": spread(in_flight),
        "of_it_after_the_last_photo": spread(tails),
        "each_round_ms": latencies.into_iter().map(millis).collect::<Vec<f64>>(),
        "photos_finished_after_the_cancel": finished_after,
        "photos_in_flight": PHOTOS_IN_FLIGHT,
        "photo_kind": describe(true),
        "note": "through the worker of the window: Write, and after its fourth photo Cancel, a fifth of a median transaction later each round (0 to 4 fifths), counted from the moment that the worker, held after its fourth photo, goes on with the photos in flight and starts another where there is room; a worker that finishes the fifth first waits for the Cancel before it could start another, so the place of the Cancel never depends on the host's load (it then counts as 0 ms in flight); the time is from Cancel to the end of the write (Evt::Written): the rest of the photos in flight, then what the write does after its last photo (the batch's record, the indicators). The photos in flight are finished, no further one is started (asserted: no more than photos_in_flight beyond the fourth were started, and no more were finished after the Cancel), and the next round writes on from there",
    })
}

// ---- Pictures ------------------------------------------------------------------------------

/// The thumbnail service, as the window starts it, with what it delivers and when.
struct Pictures {
    service: ThumbnailService,
    gate: Arc<Gate>,
    delivered: Receiver<Delivered>,
}

/// A picture that the service delivered, when, and how many requests it had been given by then.
struct Delivered {
    at: Instant,
    requests: u64,
    thumb: Thumb,
}

/// Puts each delivery of the service on one side of each request: a delivery that comes while a
/// request is being given waits until the service has it. What a delivery counts as after a
/// request is so exactly what the service delivered after it took the request, not what a decoding
/// thread delivered between the test's look at the clock and the service's taking of the request.
#[derive(Default)]
struct Gate {
    state: Mutex<GateState>,
    changed: Condvar,
}

#[derive(Default)]
struct GateState {
    /// The thread that is giving the service a request.
    closed_by: Option<ThreadId>,
    /// How many requests have been given (or are being given).
    requests: u64,
    /// How many deliveries wait for a request to be given.
    waiting: usize,
}

impl Gate {
    /// On the thread that delivers: the time and the requests, once no other thread gives one.
    fn pass(&self) -> (Instant, u64) {
        let me = std::thread::current().id();
        let other = |state: &GateState| state.closed_by.is_some_and(|by| by != me);
        let mut state = self.state.lock().unwrap();
        if other(&state) {
            state.waiting += 1;
            self.changed.notify_all();
            state = self.changed.wait_while(state, |state| other(state)).unwrap();
            state.waiting -= 1;
        }
        (Instant::now(), state.requests)
    }

    /// Before a request is given: the time it is asked at.
    fn close(&self) -> Instant {
        let mut state = self.state.lock().unwrap();
        state.closed_by = Some(std::thread::current().id());
        state.requests += 1;
        Instant::now()
    }

    fn open(&self) {
        self.state.lock().unwrap().closed_by = None;
        self.changed.notify_all();
    }

    /// Until this many deliveries wait at the closed gate.
    fn until_waiting(&self, count: usize) {
        let state = self.state.lock().unwrap();
        let (state, _) = self
            .changed
            .wait_timeout_while(state, WAIT, |state| state.waiting < count)
            .unwrap();
        assert_eq!(state.waiting, count, "deliveries wait at the gate");
    }
}

fn decoders() -> usize {
    std::thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 6) - 1)
}

impl Pictures {
    fn start(disk: Option<&Path>) -> Pictures {
        Pictures::with(decoders(), disk)
    }

    fn with(workers: usize, disk: Option<&Path>) -> Pictures {
        let (sender, delivered) = channel();
        let sender = Mutex::new(sender);
        let gate = Arc::new(Gate::default());
        let passing = gate.clone();
        let service = ThumbnailService::start(
            workers,
            PICTURE_MEMORY,
            disk.map(|folder| DiskBudget {
                folder: folder.to_path_buf(),
                bytes: PICTURE_DISK,
            }),
            move |thumb| {
                let (at, requests) = passing.pass();
                let _ = sender.lock().unwrap().send(Delivered { at, requests, thumb });
            },
        )
        .expect("the service starts");
        Pictures {
            service,
            gate,
            delivered,
        }
    }

    /// Gives the service a request behind the gate: the time it was asked at.
    fn request(&self, generation: u64, keys: &[(usize, ThumbKey)]) -> Instant {
        let asked = self.gate.close();
        self.service.request(generation, keys.to_vec());
        self.gate.open();
        asked
    }

    fn next(&self) -> Delivered {
        self.delivered.recv_timeout(WAIT).expect("a picture")
    }

    /// Until every picture that was asked for is delivered or dropped.
    fn settle(&self) {
        let deadline = Instant::now() + WAIT;
        while !self.service.is_idle() {
            assert!(Instant::now() < deadline, "the service does not settle");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Asks for these pictures and waits until each is there: the time from the request to each.
    fn screen(&self, generation: u64, keys: &[(usize, ThumbKey)]) -> (Vec<Duration>, Duration) {
        let asked = self.request(generation, keys);
        let mut left = keys.len();
        let mut times = Vec::new();
        while left > 0 {
            let Delivered { at, thumb, .. } = self.next();
            if thumb.generation != generation {
                continue;
            }
            thumb.picture.as_ref().expect("the picture is made");
            times.push(at - asked);
            left -= 1;
        }
        let whole = asked.elapsed();
        (times, whole)
    }
}

fn keys_of(files: &[PathBuf]) -> Vec<(usize, ThumbKey)> {
    let listing = thumbs::list_photos(files);
    listing
        .entries
        .into_iter()
        .enumerate()
        .map(|(index, entry)| {
            (
                index,
                ThumbKey {
                    path: entry.path,
                    revision: entry.revision.expect("the revision"),
                    edge: EDGE,
                },
            )
        })
        .collect()
}

fn stats(pictures: &Pictures) -> serde_json::Value {
    serde_json::to_value(pictures.service.stats()).unwrap()
}

/// Screens of pictures one after the other: decoded, from memory, and from the disk cache of a new
/// service (the next start of the window).
fn screens(root: &Path, size: &Size, camera: bool) -> serde_json::Value {
    let name = if camera { "camera" } else { "plain" };
    let (files, _) = photos(&root.join(format!("pictures-{name}")), size.screens * SCREEN, camera);
    let keys = keys_of(&files);
    let data = root.join(format!("pictures-{name}-data"));
    std::fs::create_dir_all(&data).unwrap();
    let pass = |pictures: &Pictures, first: u64| {
        let mut each = Vec::new();
        let mut whole = Vec::new();
        for (screen, keys) in keys.chunks(SCREEN).enumerate() {
            let (times, all) = pictures.screen(first + screen as u64, keys);
            each.extend(times);
            whole.push(all);
        }
        serde_json::json!({ "each_picture": spread(each), "whole_screen": spread(whole) })
    };
    let first = Pictures::start(Some(&data));
    let decoded = pass(&first, 1);
    let decoded_stats = stats(&first);
    let remembered = pass(&first, 1000);
    let remembered_stats = stats(&first);
    drop(first);
    let again = Pictures::start(Some(&data));
    let from_disk = pass(&again, 1);
    let disk_stats = stats(&again);
    serde_json::json!({
        "photo_kind": describe(camera),
        "screens": size.screens,
        "pictures_per_screen": SCREEN,
        "first_time": { "times": decoded, "counters": decoded_stats },
        "again_from_memory": { "times": remembered, "counters": remembered_stats },
        "next_start_from_the_disk_cache": { "times": from_disk, "counters": disk_stats },
    })
}

/// A picture of the first request (generation 1) that the service delivered after it had the
/// second.
fn is_old_after_new(delivered: &Delivered) -> bool {
    delivered.thumb.generation == 1 && delivered.requests >= 2
}

/// [`picture_cancellation`]'s count of old pictures, on one decoding thread whose order of events
/// the check decides through the service's hook on starts and the gate, with no load.
///
/// First the order that failed the count once in the Windows VM under a high host load (4 old
/// pictures for 3 threads): after the test looked at the clock, and before the service took the
/// new request, the thread delivered an old picture and started the next. By the clock, that is two
/// old pictures after the new request for one thread, though the service did what it should: it
/// finished the one picture that it had started and dropped the rest. By the gate, it is one.
///
/// Then a delivery that comes while the request is given: it waits at the gate, and counts as after
/// the request, as it is.
fn check_the_count_of_old_pictures(root: &Path) {
    let (files, _) = photos(&root.join("pictures-order"), 4, false);
    let keys = keys_of(&files);
    let (old, new) = keys.split_at(3);
    let path = |keys: &[(usize, ThumbKey)], at: usize| keys[at].1.path.clone();
    // Each start of the decoding thread is told, and waits for its go.
    let held = |pictures: &Pictures| {
        let (started, starts) = channel();
        let (go, goes) = channel::<()>();
        let (started, goes) = (Mutex::new(started), Mutex::new(goes));
        pictures.service.watch_starts(move |key| {
            let _ = started.lock().unwrap().send(key.path.clone());
            let _ = goes.lock().unwrap().recv_timeout(WAIT);
        });
        (starts, go)
    };
    let start = |starts: &Receiver<PathBuf>| starts.recv_timeout(WAIT).expect("a start");

    {
        let pictures = Pictures::with(1, None);
        let (starts, go) = held(&pictures);
        pictures.request(1, old);
        assert_eq!(start(&starts), path(old, 0));
        let looked = Instant::now();
        go.send(()).unwrap();
        let first = pictures.next();
        assert_eq!((first.thumb.generation, first.requests), (1, 1));
        assert_eq!(start(&starts), path(old, 1), "the next old picture is started");
        pictures.request(2, new);
        go.send(()).unwrap();
        assert_eq!(start(&starts), path(new, 0));
        go.send(()).unwrap();
        let all = [first, pictures.next(), pictures.next()];
        pictures.settle();
        assert!(pictures.delivered.try_recv().is_err(), "nothing else is delivered");
        let by_clock = all
            .iter()
            .filter(|delivered| delivered.thumb.generation == 1 && delivered.at > looked)
            .count();
        let by_gate = all.iter().filter(|delivered| is_old_after_new(delivered)).count();
        assert_eq!(
            (by_clock, by_gate, pictures.service.stats().dropped),
            (2, 1, 1),
            "old pictures after the new request by the clock and by the gate, and old ones dropped"
        );
    }

    {
        let pictures = Pictures::with(1, None);
        let (starts, go) = held(&pictures);
        pictures.request(1, old);
        assert_eq!(start(&starts), path(old, 0));
        pictures.gate.close();
        go.send(()).unwrap();
        pictures.gate.until_waiting(1);
        pictures.service.request(2, new.to_vec());
        pictures.gate.open();
        let first = pictures.next();
        assert_eq!(first.thumb.key.path, path(old, 0));
        assert!(
            is_old_after_new(&first),
            "a delivery held by the gate counts as after the request"
        );
        assert_eq!(start(&starts), path(new, 0));
        go.send(()).unwrap();
        assert_eq!(pictures.next().thumb.generation, 2);
        pictures.settle();
        assert!(pictures.delivered.try_recv().is_err(), "nothing else is delivered");
        assert_eq!(
            pictures.service.stats().dropped,
            2,
            "the old pictures not started are dropped"
        );
    }
}

/// A screen of pictures is asked for while many others are still being made, as when the user
/// scrolls far: how long the new screen takes, and how much of the old work still ran.
fn picture_cancellation(root: &Path, size: &Size) -> serde_json::Value {
    let older = 20 * SCREEN;
    let (files, _) = photos(&root.join("pictures-cancel"), older + SCREEN, false);
    let keys = keys_of(&files);
    let (old, new) = keys.split_at(older);
    let mut latencies = Vec::new();
    let mut late = Vec::new();
    let mut dropped = Vec::new();
    let workers = decoders();
    for _ in 0..size.rounds {
        // A new service each time: nothing is in its memory, and it has no disk cache.
        let pictures = Pictures::start(None);
        pictures.request(1, old);
        let mut early = 0;
        while early < SCREEN / 3 {
            early += usize::from(pictures.next().thumb.generation == 1);
        }
        let asked = pictures.request(2, new);
        let mut left = new.len();
        let mut old_after = 0;
        // An old picture counts when the service delivered it after it had the new request (the
        // gate decides; check_the_count_of_old_pictures), not when it is taken from the channel.
        let mut count_old = |delivered: &Delivered| {
            old_after += usize::from(is_old_after_new(delivered));
        };
        while left > 0 {
            let delivered = pictures.next();
            if delivered.thumb.generation == 2 {
                left -= 1;
            } else {
                count_old(&delivered);
            }
        }
        latencies.push(asked.elapsed());
        pictures.settle();
        while let Ok(delivered) = pictures.delivered.try_recv() {
            count_old(&delivered);
        }
        // What a decoding thread had taken already is finished; nothing else of the old request.
        assert!(old_after <= workers, "{old_after} old pictures after the new request");
        late.push(old_after);
        dropped.push(pictures.service.stats().dropped);
    }
    serde_json::json!({
        "rounds": size.rounds,
        "older_request_pictures": older,
        "decoding_threads": workers,
        "new_screen_complete": spread(latencies),
        "old_pictures_delivered_after_the_new_request": late,
        "old_requests_dropped_unstarted": dropped,
        "photo_kind": describe(false),
        "note": "the older request asks for 20 screens; once 10 of its pictures are there, a screen of other photos is asked for. What a decoding thread had started is finished (at most one per thread, asserted); the rest is dropped",
    })
}

// ---- The whole -----------------------------------------------------------------------------

fn peak_memory_kb() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))
        .and_then(|value| value.trim().trim_end_matches("kB").trim().parse().ok())
}

/// The writes and their restores alone (`FASTTAGGER_PERF_WRITES`, batch sizes with commas between
/// them), with the photos in a new folder in `FASTTAGGER_PERF_PHOTOS_IN` where that is given: a
/// share of a NAS, whose round trips are what is measured. The data folder stays in the
/// temporary folder of this computer (`root`), as the window keeps it on a disk of its own.
fn writes_only(batches: &str, root: &Path, started: Instant) -> serde_json::Value {
    let sizes: Vec<usize> = batches
        .split(',')
        .map(|size| {
            size.trim().parse().unwrap_or_else(|_| {
                eprintln!("FASTTAGGER_PERF_WRITES holds batch sizes with commas between them, not \"{batches}\"");
                std::process::exit(2);
            })
        })
        .collect();
    let photos_in = std::env::var_os("FASTTAGGER_PERF_PHOTOS_IN")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    // Removed with everything in it at the end, retained originals too.
    let photos = match &photos_in {
        Some(folder) => tempfile::tempdir_in(folder).expect("a new folder in FASTTAGGER_PERF_PHOTOS_IN"),
        None => tempfile::tempdir().expect("a temporary folder"),
    };
    std::fs::create_dir_all(root.join("data")).expect("a data folder");
    let mut engine = Engine::open(&root.join("data")).expect("the store is made");
    let trace = CallTrace::start().map(Arc::new);
    let mut writes = serde_json::Map::new();
    for &count in &sizes {
        writes.insert(
            count.to_string(),
            write_batch(&mut engine, photos.path(), count, trace.as_ref()),
        );
    }
    // The hook holds the trace too, until the engine lets it go.
    drop(engine);
    let calls = trace.map(|trace| Arc::try_unwrap(trace).ok().expect("nothing holds the trace").finish());
    serde_json::json!({
        "calls_on_the_file_system": calls,
        "what": "FastTagger writes and restores alone (FASTTAGGER_PERF_WRITES): verified-transaction throughput with the per-component breakdown",
        "photos_in": photos.path().display().to_string(),
        "build": if cfg!(debug_assertions) { "debug" } else { "release" },
        "system": {
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
        },
        "writes": {
            "batches": writes,
            "photo_kind": describe(true),
            "edit": "the keyword \"measured\" added to the Keywords field of every photo",
        },
        "measured_in_ms": millis(started.elapsed()),
    })
}

/// The performance budget (SPEC.md §17.6), a development target.
/// `perf_budget.json` beside this program holds the limits and the baseline figures. It is built
/// into the program, so the program in the Windows test VM has it too, and the public tree
/// still builds. The gate record holds the same limits, and a test keeps the two equal.
const BUDGET: &str = include_str!("perf_budget.json");

/// The name of this platform in `perf_budget.json`.
fn platform_name() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Some("linux-x86_64"),
        ("windows", "x86_64") => Some("windows-x64"),
        ("macos", "aarch64") => Some("macos-arm64"),
        _ => None,
    }
}

/// Each limit of the budget against the figure that the report holds for it, and against the
/// baseline of `platform` (a figure that is more than `regression_percent` worse, and by more than
/// the limit's own `regression_min_change`, is a regression). `PASS` and `FAIL` are for the limit
/// alone; a figure that the report does not hold is a `FAIL`.
fn judge_budget(report: &serde_json::Value, budget: &serde_json::Value, platform: Option<&str>) -> serde_json::Value {
    let percent = budget["regression_percent"].as_f64().unwrap_or(25.0);
    let mut limits = Vec::new();
    let (mut failed, mut regressions) = (0, 0);
    for limit in budget["limits"].as_array().into_iter().flatten() {
        let wants_max = limit["kind"] == "max";
        let bound = limit["limit"].as_f64().unwrap_or(f64::NAN);
        let measured = report
            .pointer(limit["path"].as_str().unwrap_or(""))
            .and_then(serde_json::Value::as_f64);
        let baseline = platform.and_then(|name| limit["baseline"][name].as_f64());
        let within = measured.is_some_and(|figure| if wants_max { figure <= bound } else { figure >= bound });
        let min_change = limit["regression_min_change"].as_f64().unwrap_or(0.0);
        let worse_by = match (measured, baseline) {
            (Some(figure), Some(base)) if wants_max => Some((figure - base, (figure - base) / base * 100.0)),
            (Some(figure), Some(base)) => Some((base - figure, (base - figure) / base * 100.0)),
            _ => None,
        };
        let regression = worse_by.is_some_and(|(by, share)| by > min_change && share > percent);
        failed += usize::from(!within);
        regressions += usize::from(regression);
        limits.push(serde_json::json!({
            "id": limit["id"],
            "item": limit["item"],
            "what": limit["what"],
            "unit": limit["unit"],
            "kind": limit["kind"],
            "limit": limit["limit"],
            "measured": measured,
            "baseline": baseline,
            "worse_than_baseline_percent": worse_by.map(|(_, share)| (share * 10.0).round() / 10.0),
            "result": if within { "PASS" } else { "FAIL" },
            "regression": regression,
        }));
    }
    serde_json::json!({
        "approved": budget["approved"],
        "platform": platform,
        "regression_percent": percent,
        "limits_failed": failed,
        "regressions": regressions,
        "result": if failed == 0 { "PASS" } else { "FAIL" },
        "limits": limits,
    })
}

/// The lines of the budget's table, then one `perf result: regression` line for each regression and
/// one `perf result: limit exceeded` line for each limit that is not kept.
fn budget_lines(verdict: &serde_json::Value) -> Vec<String> {
    let figure =
        |value: &serde_json::Value, unit: &str| value.as_f64().map_or("none".to_string(), |v| format!("{v} {unit}"));
    let mut lines = vec![format!(
        "perf budget ({}, regression above {} % worse than the baseline):",
        verdict["platform"].as_str().unwrap_or("platform without a baseline"),
        verdict["regression_percent"]
    )];
    let mut verdicts = Vec::new();
    for limit in verdict["limits"].as_array().into_iter().flatten() {
        let unit = limit["unit"].as_str().unwrap_or("");
        let sign = if limit["kind"] == "max" { "<=" } else { ">=" };
        let id = limit["id"].as_str().unwrap_or("");
        let what = limit["what"].as_str().unwrap_or("");
        let result = limit["result"].as_str().unwrap_or("");
        lines.push(format!(
            "  {id:<4} {result:<4} measured {:<12} limit {sign} {:<12} baseline {:<12} {what}",
            figure(&limit["measured"], unit),
            figure(&limit["limit"], unit),
            figure(&limit["baseline"], unit),
        ));
        if limit["regression"] == true {
            verdicts.push(format!(
                "perf result: regression {id} {what}: {} against the baseline {} ({} % worse)",
                figure(&limit["measured"], unit),
                figure(&limit["baseline"], unit),
                limit["worse_than_baseline_percent"]
            ));
        }
        if result == "FAIL" {
            verdicts.push(format!(
                "perf result: limit exceeded {id} {what}: {} against {sign} {}",
                figure(&limit["measured"], unit),
                figure(&limit["limit"], unit)
            ));
        }
    }
    lines.extend(verdicts);
    lines
}

/// The budget's own check: the file of the budget is complete, and the judging says `PASS`, `FAIL`
/// and a regression where it must (no machine is slow enough to matter here: the figures are made
/// up).
fn check_the_budget() {
    let budget: serde_json::Value = serde_json::from_str(BUDGET).expect("perf_budget.json is JSON");
    let limits = budget["limits"].as_array().expect("the budget has limits");
    assert!(!limits.is_empty(), "the budget has limits");
    let mut ids = std::collections::BTreeSet::new();
    for limit in limits {
        assert!(
            ids.insert(limit["id"].as_str().expect("an id")),
            "{}: twice",
            limit["id"]
        );
        assert!(limit["kind"] == "max" || limit["kind"] == "min", "{}", limit["id"]);
        assert!(
            limit["limit"].is_number() && limit["unit"].is_string(),
            "{}",
            limit["id"]
        );
        assert!(
            limit["path"].as_str().is_some_and(|path| path.starts_with('/')),
            "{}",
            limit["id"]
        );
        for platform in ["linux-x86_64", "windows-x64"] {
            assert!(
                limit["baseline"][platform].is_number(),
                "{}: no baseline for {platform}",
                limit["id"]
            );
        }
    }
    // A made-up budget: a maximum of 100 and a minimum of 10 (a figure per second), the baseline 50
    // and 20, regression above 25 % and above 2 units.
    let made = serde_json::json!({
        "regression_percent": 25.0,
        "limits": [
            {"id": "a", "kind": "max", "limit": 100.0, "unit": "ms", "path": "/a", "regression_min_change": 2.0, "baseline": {"here": 50.0}},
            {"id": "b", "kind": "min", "limit": 10.0, "unit": "/s", "path": "/b", "regression_min_change": 2.0, "baseline": {"here": 20.0}},
            {"id": "c", "kind": "max", "limit": 100.0, "unit": "ms", "path": "/c", "regression_min_change": 2.0, "baseline": {"here": 1.0}},
        ]
    });
    let judged = |a: f64, b: f64, c: f64| {
        let verdict = judge_budget(&serde_json::json!({"a": a, "b": b, "c": c}), &made, Some("here"));
        let each = |id: usize| {
            let limit = &verdict["limits"][id];
            (
                limit["result"].as_str().unwrap().to_string(),
                limit["regression"].as_bool().unwrap(),
            )
        };
        (each(0), each(1), each(2))
    };
    let pass = |regression| ("PASS".to_string(), regression);
    let fail = |regression| ("FAIL".to_string(), regression);
    // At the baseline: nothing. 62 ms is 24 % worse than 50: no regression; 63 ms is 26 %: one.
    assert_eq!(judged(50.0, 20.0, 1.0), (pass(false), pass(false), pass(false)));
    assert_eq!(judged(62.0, 16.0, 1.0), (pass(false), pass(false), pass(false)));
    assert_eq!(judged(63.0, 14.0, 1.0), (pass(true), pass(true), pass(false)));
    // 1 ms to 2.9 ms is far above 25 %, but by less than 2 units: noise, no regression.
    assert_eq!(judged(50.0, 20.0, 2.9), (pass(false), pass(false), pass(false)));
    assert_eq!(judged(50.0, 20.0, 3.1), (pass(false), pass(false), pass(true)));
    // Outside the limits.
    assert_eq!(judged(100.0, 10.0, 1.0), (pass(true), pass(true), pass(false)));
    assert_eq!(judged(100.1, 9.9, 100.1), (fail(true), fail(true), fail(true)));
    // A figure that the report does not hold is a failure, and a platform without a baseline has no regression.
    let missing = judge_budget(&serde_json::json!({}), &made, Some("elsewhere"));
    assert_eq!(missing["limits_failed"], 3);
    assert_eq!(missing["regressions"], 0);
    let elsewhere = judge_budget(
        &serde_json::json!({"a": 99.0, "b": 11.0, "c": 99.0}),
        &made,
        Some("elsewhere"),
    );
    assert_eq!(
        (elsewhere["limits_failed"].as_u64(), elsewhere["regressions"].as_u64()),
        (Some(0), Some(0))
    );
    let lines = budget_lines(&judge_budget(
        &serde_json::json!({"a": 63.0, "b": 20.0, "c": 101.0}),
        &made,
        Some("here"),
    ));
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.starts_with("perf result: regression a "))
            .count(),
        1
    );
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.starts_with("perf result: limit exceeded c "))
            .count(),
        1
    );
}

fn main() {
    check_the_reader_of_fs_usage_calls();
    check_the_budget();
    let name = std::env::var("FASTTAGGER_PERF_SIZE").unwrap_or_else(|_| "check".to_string());
    let Some(size) = Size::of(&name) else {
        eprintln!("FASTTAGGER_PERF_SIZE is \"check\" or \"full\", not \"{name}\"");
        std::process::exit(2);
    };
    let report_file = std::env::var_os("FASTTAGGER_PERF_REPORT").filter(|value| !value.is_empty());
    let root = tempfile::tempdir().expect("a temporary folder");
    check_the_count_of_old_pictures(root.path());
    let started = Instant::now();

    if let Some(batches) = std::env::var("FASTTAGGER_PERF_WRITES")
        .ok()
        .filter(|value| !value.is_empty())
    {
        let report = writes_only(&batches, root.path(), started);
        println!("{report:#}");
        if let Some(file) = report_file {
            std::fs::write(&file, format!("{report:#}\n")).expect("the report can be written");
        }
        if !report["calls_on_the_file_system"].is_null() {
            println!();
            for line in call_summary(&report["calls_on_the_file_system"]) {
                println!("{line}");
            }
        }
        println!("\nperf result: ok (writes only: {batches})");
        return;
    }

    for data in ["data", "worker-data", "cancel-data"] {
        std::fs::create_dir_all(root.path().join(data)).expect("a data folder");
    }
    let mut engine = Engine::open(&root.path().join("data")).expect("the store is made");
    let mut writes = serde_json::Map::new();
    for &count in &size.batches {
        writes.insert(count.to_string(), write_batch(&mut engine, root.path(), count, None));
    }
    drop(engine);
    // The median transaction of the largest batch: the cancels fall at fifths of it.
    let largest = size.batches.iter().max().copied().unwrap_or(1).to_string();
    let median = writes[&largest]["write"]["transaction"]["p50_ms"]
        .as_f64()
        .unwrap_or(10.0);
    let transaction = Duration::from_secs_f64(median / 1000.0);

    let worker = worker_part(root.path(), &size);
    let cancel_writes = write_cancellation(root.path(), &size, transaction);
    let cancel_pictures = picture_cancellation(root.path(), &size);
    let plain = screens(root.path(), &size, false);
    let camera = screens(root.path(), &size, true);

    let mut report = serde_json::json!({
        "what": "FastTagger performance before the migration release (SPEC.md §17.6): latency percentiles, cache and worker metrics, cancellation, verified-transaction throughput",
        "size": name,
        "build": if cfg!(debug_assertions) { "debug" } else { "release" },
        "system": {
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "logical_processors": std::thread::available_parallelism().map_or(0, std::num::NonZero::get),
        },
        "writes": {
            "batches": writes,
            "photo_kind": describe(true),
            "edit": "the keyword \"measured\" added to the Keywords field of every photo (XMP dc:subject, IPTC Keywords and the MWG places that the field writes)",
            "note": "Engine::write, one verified transaction per photo (SPEC.md §9), each batch in a new folder of its own with one engine; then Restore batch of the same batch. Each part of a transaction is timed from the step before it to its own step through the failure-injection hook, which only looks at the clock. A photo's time is from the end of the photo before (the first: from the call); outside_the_photos_ms is what the batch spends before the first photo and after the last. The folder check runs for the first photo of each folder only; it is part of the preflight, and folder_check_within_preflight is from its first platform call to its last look",
        },
        "cancellation": {
            "write": cancel_writes,
            "selection": worker["selection_replaced_while_it_is_read"],
            "pictures": cancel_pictures,
        },
        "pictures": {
            "decoding_threads": decoders(),
            "memory_budget_bytes": PICTURE_MEMORY,
            "disk_budget_bytes": PICTURE_DISK,
            "edge": EDGE,
            "plain": plain,
            "camera": camera,
            "note": "the counters are the service's own (ThumbStats): decoded, from_memory, from_disk, failed, dropped, and what each cache holds. The disk cache keeps only pictures that are made from the whole photo; at this edge the camera photos' embedded 160x120 thumbnail is too small, so theirs are made from the whole photo too. Each screen is asked for once its previous one is complete; a picture's time is from its screen's request to its delivery",
        },
        "worker": worker,
        "peak_resident_kb": peak_memory_kb(),
        "measured_in_ms": millis(started.elapsed()),
    });
    // The budget is for the full numbers in a release build (on named hardware: the baselines are
    // those of the machines in perf_budget.json). A run of any other kind is not judged against it.
    let judged = name == "full" && !cfg!(debug_assertions);
    let verdict = if judged {
        let budget: serde_json::Value = serde_json::from_str(BUDGET).expect("perf_budget.json is JSON");
        judge_budget(&report, &budget, platform_name())
    } else {
        serde_json::json!({"checked": false, "why": "the budget is for FASTTAGGER_PERF_SIZE=full in a release build"})
    };
    report["budget"] = verdict.clone();
    println!("{report:#}");
    if let Some(file) = report_file {
        std::fs::write(&file, format!("{report:#}\n")).expect("the report can be written");
    }
    let (failed, regressions) = (
        verdict["limits_failed"].as_u64().unwrap_or(0),
        verdict["regressions"].as_u64().unwrap_or(0),
    );
    if judged {
        println!();
        for line in budget_lines(&verdict) {
            println!("{line}");
        }
    }
    // Slower hardware is not a failure of `cargo test`: the budget is for the named hardware.
    // FASTTAGGER_PERF_ENFORCE=1 (the gate run on that hardware) makes a limit that is not kept, and a
    // regression, fail the run.
    let enforce = std::env::var("FASTTAGGER_PERF_ENFORCE").is_ok_and(|value| !value.is_empty() && value != "0");
    if enforce && !judged {
        eprintln!("FASTTAGGER_PERF_ENFORCE needs FASTTAGGER_PERF_SIZE=full in a release build");
        std::process::exit(2);
    }
    if enforce && (failed > 0 || regressions > 0) {
        println!("\nperf result: not ok ({name}): {failed} limits not kept, {regressions} regressions");
        std::process::exit(1);
    }
    println!("\nperf result: ok ({name})");
}
