//! The window's sentences: what a write, a restore, a recovery or a space estimate amounts to,
//! in words. Pure functions, so that every wording is tested without a window.

use fasttagger_core::commit::{
    BackendDiagnostics, FileOutcome, Recovered, ReplacedPhoto, Retained, RetainedBatch, RetainedCopy,
};
use fasttagger_core::engine::{RemovalReport, RestoreReport, RetainedFolder, SpaceEstimate, WriteReport};
use fasttagger_core::files::{FileDone, FileOperation, FilesReport, RecoveredMove};
use fasttagger_core::keywords::{Diagnostic, KeywordFile};
use fasttagger_core::model::Reason;
use fasttagger_core::plan::{BatchImpact, Plan, PlanState, display};
use fasttagger_core::store::{StagedBy, TxState};
use std::path::Path;

pub fn photos(count: usize) -> String {
    if count == 1 {
        "1 photo".to_string()
    } else {
        format!("{count} photos")
    }
}

pub fn file_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map_or_else(|| path.to_string(), |name| name.to_string_lossy().into_owned())
}

/// Who staged a change, for its row of Pending Changes; nothing for the window itself. An agent's name
/// is what it says of itself, so it never stands alone.
pub fn staged_by(by: &StagedBy) -> String {
    match by {
        StagedBy::Window => String::new(),
        StagedBy::CommandLine => "the command line".to_string(),
        StagedBy::Agent(name) if name.is_empty() => "an agent".to_string(),
        StagedBy::Agent(name) => format!("an agent ({name})"),
    }
}

/// The status line once photos can be read and edited: the version of the app and of its metadata
/// backend (SPEC.md §18.1).
pub fn engine_status(backend: &BackendDiagnostics) -> String {
    format!(
        "FastTagger {} with {} {}: ready",
        env!("CARGO_PKG_VERSION"),
        backend.name,
        backend.version
    )
}

/// A journal note as a sentence for the window: "resolved: the photo is as it was" becomes
/// "The photo is as it was."
pub fn sentence(detail: &str) -> String {
    let text = detail
        .strip_prefix("resolved: ")
        .or_else(|| detail.strip_prefix("recovered: "))
        .unwrap_or(detail);
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => format!("{}{}.", first.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

/// A size with two significant digits, in decimal units.
pub fn size_text(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["bytes", "kB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit + 1 < UNITS.len() {
        value /= 1000.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} bytes")
    } else if value < 10.0 {
        format!("{value:.1} {}", UNITS[unit])
    } else if value < 100.0 {
        format!("{value:.0} {}", UNITS[unit])
    } else {
        format!("{:.0} {}", (value / 10.0).round() * 10.0, UNITS[unit])
    }
}

/// The space estimate before a write, next to the space there is (SPEC.md §8.8), and whether
/// it is a warning.
pub fn space_note(estimate: Option<&SpaceEstimate>) -> (String, bool) {
    let Some(estimate) = estimate.filter(|estimate| estimate.files > 0) else {
        return (String::new(), false);
    };
    let needed = size_text(estimate.needed_bytes);
    let free = estimate
        .free_bytes
        .map_or_else(|| "an unknown amount".to_string(), size_text);
    let copies = if estimate.clone_available {
        "a copy of each original"
    } else {
        "a full copy of each original"
    };
    if estimate.enough() {
        (
            format!(
                "Writing keeps {copies}: up to {needed} for {}; {free} is free.",
                photos(estimate.files)
            ),
            false,
        )
    } else {
        (
            format!(
                "There may not be enough room for this write. It keeps {copies}: up to {needed} for {}, and only \
                 {free} is free. A photo for which there is no room is refused and stays as it is.",
                photos(estimate.files)
            ),
            true,
        )
    }
}

/// What the reconciliation at the start found, for the Recovery view. Empty when the last run
/// ended cleanly.
pub fn recovered_note(result: &fasttagger_core::Result<Vec<Recovered>>) -> String {
    let list = match result {
        Ok(list) if list.is_empty() => return String::new(),
        Ok(list) => list,
        Err(e) => return format!("The work that was interrupted could not be checked: {}", e.message),
    };
    let count = |matches: fn(&Recovered) -> bool| list.iter().filter(|item| matches(item)).count();
    let complete = count(|item| item.state == TxState::Committed);
    let unchanged = count(|item| item.state == TxState::Failed);
    let busy = count(|item| item.decision.is_none());
    let review = list.len() - complete - unchanged - busy;
    let mut parts = vec![format!(
        "FastTagger was interrupted while it worked on {}.",
        photos(list.len())
    )];
    let verb = |n: usize, one: &'static str, many: &'static str| if n == 1 { one } else { many };
    if complete > 0 {
        parts.push(format!(
            "{} had already been replaced and {} complete.",
            photos(complete),
            verb(complete, "is", "are")
        ));
    }
    if unchanged > 0 {
        parts.push(format!(
            "{} {} as before: nothing was replaced, and what was pending still is.",
            photos(unchanged),
            verb(unchanged, "is", "are")
        ));
    }
    if review > 0 {
        parts.push(format!(
            "{} {} your decision.",
            photos(review),
            verb(review, "needs", "need")
        ));
    }
    if busy > 0 {
        parts.push(format!(
            "{} could not be checked now (another FastTagger may be working on {}); FastTagger looks again at its \
             next start.",
            photos(busy),
            verb(busy, "it", "them")
        ));
    }
    parts.join(" ")
}

/// What a restore did. Every photo counts on its own; nothing is said of the batch as a whole.
pub fn restore_summary(report: &RestoreReport) -> String {
    let mut parts = Vec::new();
    let mut add = |n: usize, one: &str, many: &str| {
        if n > 0 {
            parts.push(format!("{n} {}", if n == 1 { one } else { many }));
        }
    };
    add(report.restored(), "photo restored", "photos restored");
    add(report.skipped(), "already as before", "already as before");
    add(report.conflicted(), "conflict", "conflicts");
    add(report.failed(), "failed", "failed");
    add(report.not_started.len(), "not started", "not started");
    let mut text = if parts.is_empty() {
        "Nothing to restore.".to_string()
    } else {
        format!("{}.", parts.join(", "))
    };
    if let Some(reason) = report.files.iter().find_map(|(_, outcome)| reason_of(outcome)) {
        text.push(' ');
        text.push_str(&reason);
    }
    unrecorded(&mut text, report.unrecorded.as_ref());
    text
}

/// What keeps a keyword list file from being used, or how many of its lines cannot be chosen
/// from. Empty when nothing is wrong with the file. For the Settings page.
pub fn keyword_file_problem(read: &fasttagger_core::Result<KeywordFile>) -> String {
    let file = match read {
        Ok(file) => file,
        Err(e) => return format!("{}.", e.message),
    };
    let errors: Vec<&Diagnostic> = file.diagnostics.iter().filter(|found| found.error).collect();
    match errors.as_slice() {
        [] => String::new(),
        [first, ..] => format!(
            "{} of its lines cannot be chosen from. The first is line {}: {}.",
            errors.len(),
            first.line,
            first.cause.trim_end_matches('.')
        ),
    }
}

/// Why a photo was not written or restored, if it was not.
pub fn reason_of(outcome: &FileOutcome) -> Option<String> {
    match outcome {
        FileOutcome::Refused(refusal) => Some(refusal.message.clone()),
        FileOutcome::Conflict(conflict) => Some(conflict.message.clone()),
        FileOutcome::Failed(e) => Some(e.message.clone()),
        FileOutcome::NeedsRecovery { message, .. } => Some(message.clone()),
        FileOutcome::Committed { .. } | FileOutcome::NoOp => None,
    }
}

pub fn originals(count: usize) -> String {
    if count == 1 {
        "1 original".to_string()
    } else {
        format!("{count} originals")
    }
}

/// Photos that a Windows replace kept next to the new ones.
pub fn replaced_photos(count: usize) -> String {
    if count == 1 {
        "1 replaced photo".to_string()
    } else {
        format!("{count} replaced photos")
    }
}

/// How long ago something was, in the largest unit that fits.
pub fn age(then_ms: i64, now_ms: i64) -> String {
    let minutes = now_ms.saturating_sub(then_ms).max(0) / 60_000;
    let (count, unit) = match minutes {
        0 => return "just now".to_string(),
        1..60 => (minutes, "minute"),
        60..1_440 => (minutes / 60, "hour"),
        1_440..86_400 => (minutes / 1_440, "day"),
        86_400..1_051_200 => (minutes / 43_200, "month"),
        _ => (minutes / 525_600, "year"),
    };
    format!("{count} {unit}{} ago", if count == 1 { "" } else { "s" })
}

/// One line of the page "Retained Originals".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RetainedLine {
    /// What the line's button is for: `all` (the open folder), `batch:<ID>`, [`REPLACED`],
    /// `folder:<path>`; empty for a line without one.
    pub key: String,
    pub name: String,
    pub detail: String,
    pub size: String,
    pub heading: bool,
    /// Its originals can be removed, or at least one of them.
    pub can_remove: bool,
    /// The folder can be opened, to see and remove what it has.
    pub can_open: bool,
}

/// The copies that a line's "Remove" is about, and which of them can be removed now.
pub fn removable<'a>(retained: &'a Retained, key: &str) -> (Vec<&'a RetainedCopy>, Vec<&'a RetainedCopy>) {
    let copies: Vec<&RetainedCopy> = retained
        .batches
        .iter()
        .filter(|batch| key == "all" || key.strip_prefix("batch:") == Some(batch.batch_id.as_str()))
        .flat_map(|batch| &batch.copies)
        .collect();
    let free = copies.iter().copied().filter(|copy| !copy.needed).collect();
    (copies, free)
}

/// The key of the line for the photos that a Windows replace left next to the new ones.
pub const REPLACED: &str = "replaced";

/// The replaced photos that can be removed now. None in a folder whose file system keeps them
/// (`replaced_stay`): a removal there is always refused. Whether one really goes is decided when it
/// is asked for, by its content and that of its retained original.
pub fn removable_replaced(retained: &Retained) -> Vec<&ReplacedPhoto> {
    if retained.replaced_stay.is_some() {
        return Vec::new();
    }
    let free = |found: &&ReplacedPhoto| found.recorded && !found.needed;
    retained.replaced.iter().filter(free).collect()
}

/// The line for the photos that a Windows replace left, when there are any.
fn replaced_line(here: &Retained) -> Option<RetainedLine> {
    if here.replaced.is_empty() {
        return None;
    }
    let mut detail = format!(
        "{} left next to the photos by a write on Windows",
        replaced_photos(here.replaced.len())
    );
    let needed = here.replaced.iter().filter(|found| found.needed).count();
    if needed > 0 {
        detail.push_str(&format!("; {needed} needed by what waits under Recovery"));
    }
    let unknown = here.replaced.iter().filter(|found| !found.recorded).count();
    if unknown > 0 {
        detail.push_str(&format!("; {unknown} without a record, never removed"));
    }
    if let Some(why) = &here.replaced_stay {
        detail.push_str(&format!(
            ". FastTagger removes them only from a local disk with NTFS or exFAT of a computer with Windows, and {why}"
        ));
    }
    Some(RetainedLine {
        key: REPLACED.to_string(),
        name: "Replaced photos".to_string(),
        detail,
        size: size_text(here.replaced.iter().map(|found| found.bytes).sum()),
        can_remove: !removable_replaced(here).is_empty(),
        ..RetainedLine::default()
    })
}

/// The question before replaced photos are removed.
pub fn replaced_question(retained: &Retained, free: &[&ReplacedPhoto]) -> String {
    let bytes: u64 = free.iter().map(|found| found.bytes).sum();
    let mut text = format!(
        "Remove {} ({})? Each one goes only if its retained original is there with the same content. The photos stay as they are and can be restored as before.",
        replaced_photos(free.len()),
        size_text(bytes)
    );
    let rest = retained.replaced.len() - free.len();
    if rest > 0 {
        text.push_str(&format!(" {} will stay.", replaced_photos(rest)));
    }
    text
}

/// What a batch retained: the first photo by name and how many more, and what is special.
fn batch_detail(batch: &RetainedBatch) -> String {
    let first = batch
        .copies
        .first()
        .map_or_else(String::new, |copy| file_name(&copy.photo));
    let mut parts = vec![match batch.copies.len() {
        0 | 1 => first,
        n => format!("{first} and {} more", n - 1),
    }];
    let count = |matches: fn(&RetainedCopy) -> bool| batch.copies.iter().filter(|copy| matches(copy)).count();
    let needed = count(|copy| copy.needed);
    if needed > 0 {
        parts.push(format!("{needed} needed by what waits under Recovery"));
    }
    let missing = count(|copy| copy.photo_missing);
    if missing > 0 {
        parts.push(format!("{} not there any more", photos(missing)));
    }
    let interrupted = count(|copy| copy.removal_interrupted);
    if interrupted > 0 {
        parts.push(format!("{interrupted} left by an interrupted removal"));
    }
    parts.join("; ")
}

/// The page "Retained Originals": the open folder with its batches and its copies without a
/// record, as they are on disk, and the other folders as the records have them.
pub fn retained_lines(here: Option<&Retained>, others: &[RetainedFolder], now_ms: i64) -> Vec<RetainedLine> {
    let mut lines = Vec::new();
    if let Some(here) = here {
        let (copies, free) = removable(here, "all");
        let bytes: u64 = copies.iter().map(|copy| copy.bytes).sum();
        let mut different: Vec<&str> = copies.iter().map(|copy| copy.photo.as_str()).collect();
        different.sort_unstable();
        different.dedup();
        lines.push(RetainedLine {
            key: "all".to_string(),
            name: here.folder.clone(),
            detail: if copies.is_empty() {
                "nothing is retained here".to_string()
            } else {
                format!(
                    "{} of {}, in {}",
                    originals(copies.len()),
                    photos(different.len()),
                    batches(here.batches.len())
                )
            },
            size: if copies.is_empty() {
                String::new()
            } else {
                size_text(bytes)
            },
            heading: true,
            can_remove: !free.is_empty(),
            can_open: false,
        });
        for batch in &here.batches {
            let kind = if batch.kind == "restore" { "Restore" } else { "Write" };
            lines.push(RetainedLine {
                key: format!("batch:{}", batch.batch_id),
                name: format!("{kind}, {}", age(batch.created_ms, now_ms)),
                detail: format!("{}: {}", originals(batch.copies.len()), batch_detail(batch)),
                size: size_text(batch.copies.iter().map(|copy| copy.bytes).sum()),
                can_remove: batch.copies.iter().any(|copy| !copy.needed),
                ..RetainedLine::default()
            });
        }
        lines.extend(replaced_line(here));
        if !here.unrecorded.is_empty() {
            lines.push(RetainedLine {
                name: "Without a record".to_string(),
                detail: match here.unrecorded.len() {
                    1 => "1 copy: FastTagger does not know what it belongs to, and never removes it".to_string(),
                    n => format!("{n} copies: FastTagger does not know what they belong to, and never removes them"),
                },
                size: size_text(here.unrecorded.iter().map(|copy| copy.bytes).sum()),
                heading: true,
                ..RetainedLine::default()
            });
            for copy in &here.unrecorded {
                let path = Path::new(&copy.path);
                lines.push(RetainedLine {
                    name: path
                        .strip_prefix(&here.folder)
                        .unwrap_or(path)
                        .to_string_lossy()
                        .into_owned(),
                    size: size_text(copy.bytes),
                    ..RetainedLine::default()
                });
            }
        }
    }
    if !others.is_empty() {
        lines.push(RetainedLine {
            name: "Other folders".to_string(),
            detail: "by FastTagger's records; open a folder to see what is there and to remove it".to_string(),
            heading: true,
            ..RetainedLine::default()
        });
    }
    for folder in others {
        let there = if folder.there { "" } else { "; not there now" };
        lines.push(RetainedLine {
            key: format!("folder:{}", folder.folder),
            name: folder.folder.clone(),
            detail: format!(
                "{} of {}, in {}{there}",
                originals(folder.copies),
                photos(folder.photos),
                batches(folder.batches)
            ),
            size: size_text(folder.bytes),
            can_open: folder.there,
            ..RetainedLine::default()
        });
    }
    lines
}

fn batches(count: usize) -> String {
    if count == 1 {
        "1 batch".to_string()
    } else {
        format!("{count} batches")
    }
}

/// The question before retained originals are removed: how many, what that means, and which
/// stay. `copies` is what was asked about, `free` what can be removed of it.
pub fn removal_question(copies: &[&RetainedCopy], free: &[&RetainedCopy]) -> String {
    let bytes: u64 = free.iter().map(|copy| copy.bytes).sum();
    let mut text = format!(
        "Remove {} ({}) for good? The photos stay as they are. They cannot be restored to what these originals hold.",
        originals(free.len()),
        size_text(bytes)
    );
    let missing = free.iter().filter(|copy| copy.photo_missing).count();
    if missing > 0 {
        text.push_str(&format!(
            " {} {} not there any more: the retained original may be the only copy that is left.",
            photos(missing),
            if missing == 1 { "is" } else { "are" }
        ));
    }
    let needed = copies.len() - free.len();
    if needed > 0 {
        text.push_str(&format!(
            " {} {} needed by what waits under Recovery and will stay.",
            originals(needed),
            if needed == 1 { "is" } else { "are" }
        ));
    }
    text
}

/// What a removal did: of retained [`originals`] or of [`replaced_photos`].
pub fn removal_summary(report: &RemovalReport, of: fn(usize) -> String) -> String {
    let mut text = match report.removed {
        0 => "Nothing was removed.".to_string(),
        n => format!("{} removed; {} freed.", of(n), size_text(report.bytes)),
    };
    if report.not_started > 0 {
        text.push_str(&format!(" Stopped: {} left as before.", of(report.not_started)));
    }
    if let Some((photo, reason)) = report.kept.first() {
        text.push_str(&format!(
            " {} kept. {}: {reason}.",
            of(report.kept.len()),
            file_name(photo)
        ));
    }
    text
}

/// The batch impact of the pending changes (SPEC.md §5.7): what a write would do,
/// counted from the per-photo plans, with the tags it would write and the space it would take.
pub fn impact_summary(impact: &BatchImpact, free_bytes: Option<u64>) -> String {
    let mut parts = Vec::new();
    let mut add = |n: usize, one: &str, many: &str| {
        if n > 0 {
            parts.push(format!("{n} {}", if n == 1 { one } else { many }));
        }
    };
    add(impact.will_change, "photo will be written", "photos will be written");
    add(
        impact.no_op,
        "already holds what is asked",
        "already hold what is asked",
    );
    add(impact.conflict, "conflict", "conflicts");
    add(impact.unsupported, "cannot be edited", "cannot be edited");
    add(
        impact.invalid,
        "has a value that cannot be written",
        "have a value that cannot be written",
    );
    let mut text = if parts.is_empty() {
        "Nothing is pending.".to_string()
    } else {
        format!("{}.", parts.join(", "))
    };
    if !impact.targets.is_empty() {
        let tags: Vec<String> = impact
            .targets
            .iter()
            .map(|(tag, count)| format!("{tag} in {}", photos(*count)))
            .collect();
        text.push_str(&format!(" Tags written: {}.", tags.join(", ")));
    }
    if impact.at_risk > 0 {
        let is_are = if impact.at_risk == 1 { "holds" } else { "hold" };
        text.push_str(&format!(
            " {} {is_are} something that the write may make wrong; the details of each say what.",
            photos(impact.at_risk)
        ));
    }
    if impact.will_change > 0 {
        text.push_str(&format!(
            " The write keeps up to {} of originals; {} is free.",
            size_text(impact.peak_bytes()),
            free_bytes.map_or_else(|| "an unknown amount".to_string(), size_text)
        ));
    }
    text
}

/// What the check found for one photo, for its rows of the Pending Changes table, and whether
/// it keeps the photo from being written.
pub fn plan_status(plan: &Plan) -> (String, bool) {
    match &plan.state {
        PlanState::Change if plan.footprint.risks.is_empty() => ("will be written".to_string(), false),
        PlanState::Change => (
            "will be written; it may make something wrong, see the details".to_string(),
            false,
        ),
        PlanState::NoOp => ("the photo already holds this".to_string(), false),
        PlanState::Conflict(conflict) => (format!("conflict: {}", conflict.message), true),
        PlanState::Refused(refusal) => (format!("not written: {}", refusal.message), true),
    }
}

/// What one photo holds and would hold after the write: each field, and each physical tag
/// (SPEC.md §3.2 "a per-file before/after view of the physical targets").
pub fn plan_lines(plan: &Plan) -> Vec<String> {
    let shown = |text: String| if text.is_empty() { "(empty)".to_string() } else { text };
    let mut lines = Vec::new();
    for change in &plan.changes {
        if change.before == change.after {
            // The edit changes another tag of the field; its effect follows.
            let value = shown(display(&change.before));
            lines.push(format!("{}: {value}  (its first tag stays as it is)", change.label));
            continue;
        }
        lines.push(format!(
            "{}: {}  →  {}",
            change.label,
            shown(display(&change.before)),
            shown(display(&change.after))
        ));
    }
    let items = |value: &Option<Vec<String>>| match value {
        Some(items) => items.join("; "),
        None => "(not there)".to_string(),
    };
    for effect in &plan.footprint.effects {
        lines.push(format!(
            "    {}: {}  →  {}",
            effect.tag,
            items(&effect.before),
            items(&effect.value)
        ));
    }
    lines.extend(plan.footprint.side_effects.iter().map(|note| format!("    {note}")));
    let risks = plan.footprint.risks.iter().map(|risk| format!("    Note: {risk}"));
    lines.extend(risks);
    lines
}

/// What a write did, in the words of the status line. Atomicity is per file: the line counts
/// outcomes and never speaks of a batch as a whole.
pub fn write_summary(report: &WriteReport) -> String {
    let count = |matches: fn(&FileOutcome) -> bool| report.count(matches);
    let mut parts = Vec::new();
    let mut add = |n: usize, one: &str, many: &str| {
        if n > 0 {
            parts.push(format!("{n} {}", if n == 1 { one } else { many }));
        }
    };
    add(
        count(|o| matches!(o, FileOutcome::Committed { .. })),
        "photo written",
        "photos written",
    );
    add(
        count(|o| matches!(o, FileOutcome::NoOp)),
        "already as wanted",
        "already as wanted",
    );
    add(count(|o| matches!(o, FileOutcome::Refused(_))), "refused", "refused");
    add(
        count(|o| matches!(o, FileOutcome::Conflict(_))),
        "conflict",
        "conflicts",
    );
    add(count(|o| matches!(o, FileOutcome::Failed(_))), "failed", "failed");
    add(
        count(|o| matches!(o, FileOutcome::NeedsRecovery { .. })),
        "needs recovery",
        "need recovery",
    );
    add(report.not_started.len(), "not started", "not started");
    let mut text = if parts.is_empty() {
        "Nothing to write.".to_string()
    } else {
        format!("{}.", parts.join(", "))
    };
    // The first photo that was not written says why.
    if let Some(reason) = report.files.iter().find_map(|(_, outcome)| reason_of(outcome)) {
        text.push(' ');
        text.push_str(&reason);
    }
    unrecorded(&mut text, report.unrecorded.as_ref());
    text
}

/// The store failed at the end of a write or restore: what was said of the photos stands.
fn unrecorded(text: &mut String, error: Option<&fasttagger_core::Error>) {
    if let Some(e) = error {
        text.push_str(&format!(" The store could not record the end of it: {}.", e.message));
    }
}

/// One photo of a finished write or restore, for the result list (SPEC.md §11.4, §17.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResultEntry {
    /// The photo's path: the list is kept by path, never by row.
    pub path: String,
    /// What happened, in one or two words: "Written", "Already as wanted", "Refused", ...
    pub outcome: &'static str,
    /// Why it was not written or restored; empty when it was, or when nothing needed doing.
    pub reason: String,
    /// The photo is as the user asked (written, or already so). The others need a look.
    pub ok: bool,
}

/// Every photo of a write (`restore` false) or of a restore, in the order of the batch: the
/// photos that were handled, then the ones that were not started.
pub fn result_entries(files: &[(String, FileOutcome)], not_started: &[String], restore: bool) -> Vec<ResultEntry> {
    let handled = files.iter().map(|(path, outcome)| {
        let (label, ok) = match outcome {
            FileOutcome::Committed { .. } if restore => ("Restored", true),
            FileOutcome::Committed { .. } => ("Written", true),
            FileOutcome::NoOp if restore => ("Already as before", true),
            FileOutcome::NoOp => ("Already as wanted", true),
            FileOutcome::Refused(_) => ("Refused", false),
            FileOutcome::Conflict(_) => ("Conflict", false),
            FileOutcome::Failed(_) => ("Failed", false),
            FileOutcome::NeedsRecovery { .. } => ("Needs recovery", false),
        };
        ResultEntry {
            path: path.clone(),
            outcome: label,
            reason: reason_of(outcome).unwrap_or_default(),
            ok,
        }
    });
    let skipped = not_started.iter().map(|path| ResultEntry {
        path: path.clone(),
        outcome: "Not started",
        reason: "The write was cancelled before this photo. It is still pending.".to_string(),
        ok: false,
    });
    let mut entries: Vec<ResultEntry> = handled.chain(skipped).collect();
    if restore {
        for entry in entries.iter_mut().filter(|entry| entry.outcome == "Not started") {
            entry.reason = "The restore was cancelled before this photo.".to_string();
        }
    }
    entries
}

/// What a file operation is called: while it runs, when it is done with some photos, and of a photo
/// that it was not done with.
fn files_words(operation: &FileOperation) -> (&'static str, &'static str, &'static str) {
    match operation {
        FileOperation::Rename { .. } => ("Renaming", "renamed", "Renamed"),
        FileOperation::Copy { .. } => ("Copying", "copied", "Copied"),
        FileOperation::Move { .. } => ("Moving", "moved", "Moved"),
        FileOperation::Trash { .. } => ("Moving to the trash", "moved to the trash", "In the trash"),
    }
}

/// A message as a sentence, whether it ends as one or not.
fn ended(message: &str) -> String {
    sentence(message.trim_end_matches('.'))
}

/// While a file operation runs.
pub fn files_busy(operation: &FileOperation) -> String {
    let (busy, ..) = files_words(operation);
    format!("{busy} {}…", photos(operation.photos().len()))
}

/// What a file operation did. Every photo counts on its own.
pub fn files_summary(operation: &FileOperation, report: &FilesReport) -> String {
    let (_, done, _) = files_words(operation);
    let verb = |n: usize| if n == 1 { "was" } else { "were" };
    let count = |matches: fn(&FileDone) -> bool| report.files.iter().filter(|(_, done)| matches(done)).count();
    let good = count(|done| matches!(done, FileDone::At { .. } | FileDone::InTrash));
    let interrupted = count(|done| matches!(done, FileDone::Interrupted { .. }));
    let not = report.files.len() - good - interrupted;
    let mut parts = Vec::new();
    // Of one photo everything there is to say has room.
    if let [(_, only)] = report.files.as_slice()
        && report.not_started.is_empty()
    {
        match only {
            FileDone::At { note, .. } if !note.is_empty() => parts.push(note.clone()),
            FileDone::NotDone { why } => return format!("Not {done}: {}", ended(why.message())),
            FileDone::Interrupted { message } => return format!("Interrupted: {}", ended(message)),
            _ => {}
        }
    }
    if good > 0 {
        parts.insert(0, format!("{} {} {done}.", photos(good), verb(good)));
    }
    if not > 0 {
        parts.push(format!("{} {} not: see the result per photo.", photos(not), verb(not)));
    }
    if interrupted > 0 {
        parts.push(format!(
            "{} {} interrupted, which is settled at the next start.",
            photos(interrupted),
            verb(interrupted)
        ));
    }
    if !report.not_started.is_empty() {
        parts.push(format!(
            "Stopped: {} {} not started.",
            photos(report.not_started.len()),
            verb(report.not_started.len())
        ));
    }
    parts.join(" ")
}

/// Every photo of a file operation, for the result list.
pub fn files_entries(operation: &FileOperation, report: &FilesReport) -> Vec<ResultEntry> {
    let (.., label) = files_words(operation);
    let handled = report.files.iter().map(|(path, done)| {
        let (outcome, reason, ok) = match done {
            FileDone::At { path, note } if note.is_empty() => (label, path.clone(), true),
            FileDone::At { path, note } => (label, format!("{path}. {note}"), true),
            FileDone::InTrash => (label, String::new(), true),
            FileDone::NotDone {
                why: Reason::Refused(refusal),
            } => ("Refused", refusal.message.clone(), false),
            FileDone::NotDone {
                why: Reason::Conflict(conflict),
            } => ("Conflict", conflict.message.clone(), false),
            FileDone::NotDone { why } => ("Failed", ended(why.message()), false),
            FileDone::Interrupted { message } => ("Interrupted", ended(message), false),
        };
        ResultEntry {
            path: path.clone(),
            outcome,
            reason,
            ok,
        }
    });
    let skipped = report.not_started.iter().map(|path| ResultEntry {
        path: path.clone(),
        outcome: "Not started",
        reason: "It was stopped before this photo, which is as it was.".to_string(),
        ok: false,
    });
    handled.chain(skipped).collect()
}

/// What the start-up reconciliation found of renames and moves; empty when there was nothing.
pub fn moves_note(result: &fasttagger_core::Result<Vec<RecoveredMove>>) -> String {
    match result {
        Ok(list) => list
            .iter()
            .map(|found| format!("{}: {}", file_name(&found.from), ended(&found.detail)))
            .collect::<Vec<_>>()
            .join(" "),
        Err(e) => format!("The moves that were interrupted could not be checked: {}", e.message),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_operation_is_summarised_and_listed_photo_by_photo() {
        let operation = FileOperation::Move {
            photos: vec!["/a/1.jpg".into(), "/a/2.jpg".into(), "/a/3.jpg".into()],
            folder: "/b".into(),
        };
        assert_eq!(files_busy(&operation), "Moving 3 photos…");
        let refused = FileDone::NotDone {
            why: fasttagger_core::model::Refusal::new(
                fasttagger_core::model::RefusalCode::NameTaken,
                "A file of the name 2.jpg is there already. Nothing is overwritten.",
            )
            .into(),
        };
        let at = |path: &str| FileDone::At {
            path: path.to_string(),
            note: String::new(),
        };
        let report = FilesReport {
            files: vec![
                ("/a/1.jpg".to_string(), at("/b/1.jpg")),
                ("/a/2.jpg".to_string(), refused.clone()),
            ],
            not_started: vec!["/a/3.jpg".to_string()],
        };
        assert_eq!(
            files_summary(&operation, &report),
            "1 photo was moved. 1 photo was not: see the result per photo. Stopped: 1 photo was not started."
        );
        let entries = files_entries(&operation, &report);
        let shown: Vec<(&str, &str, bool)> = entries
            .iter()
            .map(|entry| (entry.outcome, entry.reason.as_str(), entry.ok))
            .collect();
        assert_eq!(shown[0], ("Moved", "/b/1.jpg", true));
        assert_eq!((shown[1].0, shown[2].0), ("Refused", "Not started"));
        let one = FilesReport {
            files: vec![("/a/2.jpg".to_string(), refused)],
            not_started: Vec::new(),
        };
        assert_eq!(
            files_summary(&operation, &one),
            "Not moved: A file of the name 2.jpg is there already. Nothing is overwritten."
        );
        assert_eq!(moves_note(&Ok(Vec::new())), "");
        let found = RecoveredMove {
            from: "/a/1.jpg".to_string(),
            to: "/a/2.jpg".to_string(),
            state: fasttagger_core::store::MoveState::Failed,
            detail: "interrupted before it was done: the photo is in its old place".to_string(),
        };
        let note = moves_note(&Ok(vec![found]));
        assert!(note.starts_with("1.jpg: "), "{note}");
    }

    #[test]
    fn journal_notes_become_sentences() {
        assert_eq!(sentence("resolved: the photo is as it was"), "The photo is as it was.");
        assert_eq!(sentence("plain"), "Plain.");
        assert_eq!(sentence(""), "");
    }

    #[test]
    fn sizes_have_two_significant_digits() {
        let shown: Vec<String> = [0, 999, 1_000, 15_300, 17_000_000, 187_300_000_000, 4_000_000_000_000]
            .into_iter()
            .map(size_text)
            .collect();
        assert_eq!(
            shown,
            ["0 bytes", "999 bytes", "1.0 kB", "15 kB", "17 MB", "190 GB", "4.0 TB"]
        );
        assert_eq!(photos(1), "1 photo");
        assert_eq!(photos(12), "12 photos");
        assert_eq!(file_name("/a/b/IMG_1.jpg"), "IMG_1.jpg");
    }

    #[test]
    fn the_space_note_names_what_is_needed_and_what_is_free() {
        assert_eq!(space_note(None), (String::new(), false));
        let estimate = SpaceEstimate {
            files: 2,
            needed_bytes: 40_000_000,
            free_bytes: Some(500_000_000_000),
            clone_available: false,
        };
        let (note, warning) = space_note(Some(&estimate));
        assert_eq!(
            note,
            "Writing keeps a full copy of each original: up to 40 MB for 2 photos; 500 GB is free."
        );
        assert!(!warning);
        let tight = SpaceEstimate {
            free_bytes: Some(1_000_000),
            ..estimate
        };
        let (note, warning) = space_note(Some(&tight));
        assert!(warning && note.contains("only 1.0 MB is free"), "{note}");
        let nothing = SpaceEstimate { files: 0, ..estimate };
        assert_eq!(space_note(Some(&nothing)).0, "");
    }

    #[test]
    fn an_age_is_said_in_the_largest_unit_that_fits() {
        const MINUTE: i64 = 60_000;
        let shown: Vec<String> = [
            0,
            MINUTE - 1,
            MINUTE,
            59 * MINUTE,
            60 * MINUTE,
            24 * 60 * MINUTE,
            59 * 24 * 60 * MINUTE,
            60 * 24 * 60 * MINUTE,
            3 * 365 * 24 * 60 * MINUTE,
        ]
        .into_iter()
        .map(|since| age(1_000, 1_000 + since))
        .collect();
        assert_eq!(
            shown,
            [
                "just now",
                "just now",
                "1 minute ago",
                "59 minutes ago",
                "1 hour ago",
                "1 day ago",
                "59 days ago",
                "2 months ago",
                "3 years ago"
            ]
        );
        assert_eq!(age(5_000, 1_000), "just now", "a clock that was set back");
    }

    fn copy(id: &str, photo: &str, bytes: u64) -> RetainedCopy {
        RetainedCopy {
            backup_id: id.to_string(),
            photo: photo.to_string(),
            bytes,
            needed: false,
            photo_missing: false,
            removal_interrupted: false,
        }
    }

    #[test]
    fn retained_originals_are_listed_by_folder_and_batch() {
        use fasttagger_core::commit::UnrecordedCopy;
        assert_eq!(retained_lines(None, &[], 0), []);
        let nothing = Retained {
            folder: "/a".to_string(),
            ..Retained::default()
        };
        let lines = retained_lines(Some(&nothing), &[], 0);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].detail, "nothing is retained here");
        assert!(!lines[0].can_remove);

        let here = Retained {
            folder: "/a".to_string(),
            batches: vec![
                RetainedBatch {
                    batch_id: "two".to_string(),
                    kind: "restore".to_string(),
                    created_ms: 0,
                    copies: vec![RetainedCopy {
                        needed: true,
                        photo_missing: true,
                        ..copy("3", "/a/1.jpg", 1_000)
                    }],
                },
                RetainedBatch {
                    batch_id: "one".to_string(),
                    kind: "write".to_string(),
                    created_ms: 0,
                    copies: vec![
                        copy("1", "/a/1.jpg", 2_000_000),
                        RetainedCopy {
                            removal_interrupted: true,
                            ..copy("2", "/a/2.jpg", 3_000_000)
                        },
                    ],
                },
            ],
            unrecorded: vec![UnrecordedCopy {
                path: "/a/.fasttagger/originals/x/y.jpg".to_string(),
                bytes: 7,
            }],
            replaced: Vec::new(),
            replaced_stay: None,
        };
        let others = [RetainedFolder {
            folder: "/b".to_string(),
            batches: 1,
            photos: 2,
            copies: 2,
            bytes: 9_000,
            there: false,
        }];
        let lines = retained_lines(Some(&here), &others, 2 * 60 * 60_000);
        let shown: Vec<(&str, &str, &str, &str, bool)> = lines
            .iter()
            .map(|line| {
                (
                    line.key.as_str(),
                    line.name.as_str(),
                    line.detail.as_str(),
                    line.size.as_str(),
                    line.can_remove,
                )
            })
            .collect();
        assert_eq!(
            shown,
            [
                ("all", "/a", "3 originals of 2 photos, in 2 batches", "5.0 MB", true),
                (
                    "batch:two",
                    "Restore, 2 hours ago",
                    "1 original: 1.jpg; 1 needed by what waits under Recovery; 1 photo not there any more",
                    "1.0 kB",
                    false
                ),
                (
                    "batch:one",
                    "Write, 2 hours ago",
                    "2 originals: 1.jpg and 1 more; 1 left by an interrupted removal",
                    "5.0 MB",
                    true
                ),
                (
                    "",
                    "Without a record",
                    "1 copy: FastTagger does not know what it belongs to, and never removes it",
                    "7 bytes",
                    false
                ),
                ("", ".fasttagger/originals/x/y.jpg", "", "7 bytes", false),
                (
                    "",
                    "Other folders",
                    "by FastTagger's records; open a folder to see what is there and to remove it",
                    "",
                    false
                ),
                (
                    "folder:/b",
                    "/b",
                    "2 originals of 2 photos, in 1 batch; not there now",
                    "9.0 kB",
                    false
                ),
            ]
        );
        assert!(!lines[6].can_open, "a folder that is not there is not opened");

        // The question names what goes and what stays.
        let (asked, free) = removable(&here, "all");
        assert_eq!((asked.len(), free.len()), (3, 2));
        let question = removal_question(&asked, &free);
        assert!(
            question.starts_with("Remove 2 originals (5.0 MB) for good?"),
            "{question}"
        );
        assert!(
            question.ends_with("1 original is needed by what waits under Recovery and will stay."),
            "{question}"
        );
        assert!(!question.contains("not there"), "only of what is removed: {question}");
        let (asked, free) = removable(&here, "batch:one");
        assert_eq!((asked.len(), free.len()), (2, 2));
        assert_eq!(removable(&here, "batch:another").0.len(), 0);
        let gone = RetainedCopy {
            photo_missing: true,
            ..copy("4", "/a/4.jpg", 5)
        };
        assert!(
            removal_question(&[&gone], &[&gone])
                .ends_with("1 photo is not there any more: the retained original may be the only copy that is left.")
        );
    }

    #[test]
    fn a_removal_says_what_went_and_what_stayed() {
        use fasttagger_core::{Error, ErrorKind};
        let done = RemovalReport {
            removed: 2,
            bytes: 5_000_000,
            ..RemovalReport::default()
        };
        assert_eq!(removal_summary(&done, originals), "2 originals removed; 5.0 MB freed.");
        let mixed = RemovalReport {
            kept: vec![("/a/1.jpg".to_string(), Error::new(ErrorKind::Io, "it is in use").into())],
            not_started: 3,
            ..done
        };
        assert_eq!(
            removal_summary(&mixed, originals),
            "2 originals removed; 5.0 MB freed. Stopped: 3 originals left as before. 1 original kept. 1.jpg: it is in use."
        );
        assert_eq!(
            removal_summary(&mixed, replaced_photos),
            "2 replaced photos removed; 5.0 MB freed. Stopped: 3 replaced photos left as before. 1 replaced photo kept. 1.jpg: it is in use."
        );
        assert_eq!(
            removal_summary(&RemovalReport::default(), originals),
            "Nothing was removed."
        );
    }

    #[test]
    fn photos_that_a_windows_replace_left_have_one_line_and_their_own_question() {
        let found = |id: &str, recorded, needed| ReplacedPhoto {
            transaction_id: id.to_string(),
            photo: "/a/1.jpg".to_string(),
            bytes: 1_000_000,
            recorded,
            needed,
        };
        let here = |replaced| Retained {
            folder: "/a".to_string(),
            replaced,
            ..Retained::default()
        };
        // Without any, and so on every system but Windows, there is no such line.
        assert!(
            retained_lines(Some(&here(Vec::new())), &[], 0)
                .iter()
                .all(|line| line.key != REPLACED)
        );
        let some = here(vec![
            found("1", true, false),
            found("2", true, false),
            found("3", true, true),
            found("4", false, false),
        ]);
        let lines = retained_lines(Some(&some), &[], 0);
        let line = lines.iter().find(|line| line.key == REPLACED).unwrap();
        assert_eq!(
            (
                line.name.as_str(),
                line.detail.as_str(),
                line.size.as_str(),
                line.can_remove
            ),
            (
                "Replaced photos",
                "4 replaced photos left next to the photos by a write on Windows; 1 needed by what waits under Recovery; 1 without a record, never removed",
                "4.0 MB",
                true
            )
        );
        let free = removable_replaced(&some);
        assert_eq!(
            free.iter()
                .map(|found| found.transaction_id.as_str())
                .collect::<Vec<_>>(),
            ["1", "2"]
        );
        let question = replaced_question(&some, &free);
        assert!(
            question.starts_with("Remove 2 replaced photos (2.0 MB)?")
                && question.ends_with("2 replaced photos will stay."),
            "{question}"
        );
        // They are not originals: no button for originals removes them, and the other way round.
        assert_eq!(removable(&some, "all").0.len(), 0);
        assert_eq!(removable(&some, REPLACED).0.len(), 0);
        let none_free = here(vec![found("4", false, false)]);
        let lines = retained_lines(Some(&none_free), &[], 0);
        assert!(lines.iter().any(|line| line.key == REPLACED && !line.can_remove));
        // Where the file system keeps them, the line says why, and no "Remove" is offered that
        // would always be refused.
        let kept = Retained {
            replaced_stay: Some("this folder is on a disk with FAT32".to_string()),
            ..some.clone()
        };
        assert!(removable_replaced(&kept).is_empty());
        let lines = retained_lines(Some(&kept), &[], 0);
        let line = lines.iter().find(|line| line.key == REPLACED).unwrap();
        assert!(!line.can_remove);
        assert!(
            line.detail.ends_with(
                "without a record, never removed. FastTagger removes them only from a local disk with NTFS or exFAT of a computer with Windows, and this folder is on a disk with FAT32"
            ),
            "{}",
            line.detail
        );
    }

    /// SPEC.md §5.7: what an edit may make wrong is in the summary of the batch, in the
    /// row of the photo and in its details, before anything is written.
    #[test]
    fn what_an_edit_may_make_wrong_is_said_before_the_write() {
        use fasttagger_core::model::{FileIdentity, VerifiedRevision};
        use fasttagger_core::plan::{Footprint, impact};
        let plan = |risks: &[&str]| Plan {
            path: "/a/1.jpg".to_string(),
            source: VerifiedRevision {
                identity: FileIdentity {
                    volume: 1,
                    file: 2,
                    links: 1,
                    size: 1000,
                    mtime_ns: 5,
                    mode: 0o100644,
                    regular: true,
                },
                sha256: "00".repeat(32),
            },
            operation_ids: vec!["1".to_string()],
            changes: vec![],
            footprint: Footprint {
                side_effects: vec!["An IPTC block is created.".to_string()],
                risks: risks.iter().map(|risk| risk.to_string()).collect(),
                ..Footprint::nothing()
            },
            state: PlanState::Change,
        };
        let sound = plan(&[]);
        let warned = plan(&["The photo holds content credentials."]);
        assert_eq!(plan_status(&sound), ("will be written".to_string(), false));
        let (status, problem) = plan_status(&warned);
        assert!(status.contains("may make something wrong") && !problem, "{status}");
        assert_eq!(plan_lines(&sound), ["    An IPTC block is created."]);
        assert_eq!(
            plan_lines(&warned),
            [
                "    An IPTC block is created.",
                "    Note: The photo holds content credentials."
            ]
        );
        // A field of which another tag than the shown one changes (each tag's own list, SPEC.md §3.6).
        use fasttagger_core::model::FieldValue;
        let keywords = |after: &str| {
            let change = fasttagger_core::plan::FieldChange {
                field_id: "keywords".to_string(),
                label: "Keywords".to_string(),
                before: FieldValue::List(vec!["a".to_string()]),
                after: FieldValue::List(vec![after.to_string()]),
            };
            let changed = Plan {
                changes: vec![change],
                ..sound.clone()
            };
            plan_lines(&changed).remove(0)
        };
        assert_eq!(keywords("b"), "Keywords: a;  →  b;");
        assert_eq!(keywords("a"), "Keywords: a;  (its first tag stays as it is)");
        let said = |plans: &[Plan]| impact_summary(&impact(plans), None);
        assert!(!said(std::slice::from_ref(&sound)).contains("may make wrong"));
        assert!(
            said(&[sound.clone(), warned.clone()]).contains("1 photo holds something that the write may make wrong")
        );
        assert!(said(&[warned.clone(), warned]).contains("2 photos hold something that the write may make wrong"));
    }

    #[test]
    fn every_photo_of_a_batch_has_its_outcome_and_reason() {
        use fasttagger_core::model::{Conflict, ConflictCode, Error, ErrorKind, Refusal, RefusalCode};
        let files = vec![
            (
                "/a/1.jpg".to_string(),
                FileOutcome::Committed {
                    transaction_id: "t".into(),
                    backup_id: "b".into(),
                },
            ),
            ("/a/2.jpg".to_string(), FileOutcome::NoOp),
            (
                "/a/3.jpg".to_string(),
                FileOutcome::Refused(Refusal::new(RefusalCode::UnsupportedProfile, "read-only")),
            ),
            (
                "/a/4.jpg".to_string(),
                FileOutcome::Conflict(Conflict::new(ConflictCode::SourceChanged, "changed")),
            ),
            (
                "/a/5.jpg".to_string(),
                FileOutcome::Failed(Error::new(ErrorKind::Backend, "backend failed")),
            ),
            (
                "/a/6.jpg".to_string(),
                FileOutcome::NeedsRecovery {
                    transaction_id: "t2".into(),
                    message: "interrupted".into(),
                },
            ),
        ];
        let entries = result_entries(&files, &["/a/7.jpg".to_string()], false);
        let shown: Vec<(&str, &str, &str, bool)> = entries
            .iter()
            .map(|e| (e.path.as_str(), e.outcome, e.reason.as_str(), e.ok))
            .collect();
        assert_eq!(shown[0], ("/a/1.jpg", "Written", "", true));
        assert_eq!(shown[1], ("/a/2.jpg", "Already as wanted", "", true));
        assert_eq!(shown[2], ("/a/3.jpg", "Refused", "read-only", false));
        assert_eq!(shown[3], ("/a/4.jpg", "Conflict", "changed", false));
        assert_eq!(shown[4], ("/a/5.jpg", "Failed", "backend failed", false));
        assert_eq!(shown[5], ("/a/6.jpg", "Needs recovery", "interrupted", false));
        assert_eq!(shown[6].0, "/a/7.jpg");
        assert_eq!(shown[6].1, "Not started");
        assert!(!shown[6].2.is_empty() && !shown[6].3);
        let restored = result_entries(&files[..2], &[], true);
        assert_eq!(restored[0].outcome, "Restored");
        assert_eq!(restored[1].outcome, "Already as before");
    }
}
