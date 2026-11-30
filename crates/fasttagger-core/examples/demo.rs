//! The scripted end-to-end demonstration: JPEG tagging through the real
//! pipeline, on photos that this program generates. No window, no mock: the same core calls as
//! the application's, with the application's metadata backend.
//!
//! ```text
//! cargo run -p fasttagger-core --example demo
//! ```
//!
//! Every step says what it did and checks it. The program ends with `DEMO PASS` and status 0,
//! or with the step that did not hold and status 1. It works in temporary folders and removes
//! them.

use fasttagger_core::commit::FileOutcome;
use fasttagger_core::engine::{Engine, StageRequest};
use fasttagger_core::fsops::sha256_file;
use fasttagger_core::{synth, thumbs};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;

fn main() -> ExitCode {
    match run() {
        Ok(()) => {
            println!("\nDEMO PASS");
            ExitCode::SUCCESS
        }
        Err(why) => {
            println!("\nDEMO FAIL: {why}");
            ExitCode::FAILURE
        }
    }
}

/// Ends the demonstration unless `holds`.
fn check(holds: bool, what: &str) -> Result<(), String> {
    if holds {
        println!("      ok: {what}");
        Ok(())
    } else {
        Err(what.to_string())
    }
}

fn hash(photo: &Path) -> Result<String, String> {
    sha256_file(photo).map(|(hash, _)| hash).map_err(|e| e.message)
}

fn name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

fn outcome_text(outcome: &FileOutcome) -> String {
    match outcome {
        FileOutcome::Committed { .. } => "written".to_string(),
        FileOutcome::NoOp => "already as wanted".to_string(),
        FileOutcome::Refused(refusal) => format!("refused: {}", refusal.message),
        FileOutcome::Conflict(conflict) => format!("conflict: {}", conflict.message),
        FileOutcome::Failed(e) => format!("failed: {}", e.message),
        FileOutcome::NeedsRecovery { message, .. } => format!("needs recovery: {message}"),
    }
}

fn run() -> Result<(), String> {
    let failed = |e: fasttagger_core::Error| e.message;
    let work = tempfile::tempdir().map_err(|e| e.to_string())?;
    let folder = work.path().join("photos");
    std::fs::create_dir(&folder).map_err(|e| e.to_string())?;

    println!("1. Four generated photos");
    let write = |file: &str, spec: synth::JpegSpec| -> Result<PathBuf, String> {
        let path = folder.join(file);
        std::fs::write(&path, synth::jpeg(&spec).map_err(failed)?).map_err(|e| e.to_string())?;
        Ok(path)
    };
    let size = |seed| synth::JpegSpec {
        width: 320,
        height: 240,
        seed,
        ..synth::JpegSpec::default()
    };
    let plain = write("plain.jpg", size(1))?;
    let tagged = write(
        "tagged.jpg",
        synth::JpegSpec {
            segments: vec![
                synth::xmp_segment(&synth::xmp_packet(&["river"])).map_err(failed)?,
                synth::iptc_segment(&["river"]).map_err(failed)?,
            ],
            ..size(2)
        },
    )?;
    // A photo with data after the end of the picture, as a phone's motion photo has.
    let motion = write(
        "motion.jpg",
        synth::JpegSpec {
            trailer: b"a film that follows the picture".to_vec(),
            ..size(3)
        },
    )?;
    // A photo that cannot be verified after an edit: it has two XMP segments, and FastTagger does
    // not know which one is the photo's (SPEC.md §6.2).
    let twice = write(
        "twice.jpg",
        synth::JpegSpec {
            segments: vec![
                synth::xmp_segment(&synth::xmp_packet(&["lake"])).map_err(failed)?,
                synth::xmp_segment(&synth::xmp_packet(&["hill"])).map_err(failed)?,
            ],
            ..size(4)
        },
    )?;
    println!("      plain.jpg (no metadata), tagged.jpg (keyword \"river\" in XMP and IPTC),");
    println!("      motion.jpg (data after the end of the picture),");
    println!("      twice.jpg (two XMP segments)");
    let photos = [plain.clone(), tagged.clone(), motion.clone(), twice.clone()];
    let originals: Vec<String> = photos.iter().map(|photo| hash(photo)).collect::<Result<_, _>>()?;
    let picture_before = thumbs::picture(&tagged, 320).map_err(failed)?;

    println!("2. The engine starts, with its metadata backend");
    let engine = Engine::open(&work.path().join("data")).map_err(failed)?;
    println!(
        "      {} {}",
        engine.backend().diagnostics().name,
        engine.backend().diagnostics().version
    );

    println!("3. Read");
    let before = engine.view(&tagged).map_err(failed)?;
    println!("      tagged.jpg, Keywords: {}", before.text("keywords"));
    check(
        before.text("keywords") == "river;",
        "the keyword is read from the photo",
    )?;

    println!("4. Stage \"+++glacier\" in Keywords for all four photos");
    let staged = engine
        .stage(&StageRequest {
            files: photos.to_vec(),
            field_id: "keywords".to_string(),
            text: "+++glacier".to_string(),
        })
        .map_err(failed)?;
    for op in &staged.staged {
        println!("      staged for {}", name(&op.path));
    }
    // Staging records what the user wants, also for a photo that cannot be written: that edit
    // stays visible as unsupported (SPEC.md §3.7) until the user deletes it.
    check(
        staged.staged.len() == 4 && staged.not_staged.is_empty(),
        "the intent is persisted for each photo",
    )?;
    let after_staging: Vec<String> = photos.iter().map(|photo| hash(photo)).collect::<Result<_, _>>()?;
    check(
        after_staging == originals,
        "staging left every photo byte for byte as it was",
    )?;

    println!("5. Stage a title for plain.jpg");
    let title = engine
        .stage(&StageRequest {
            files: vec![plain.clone()],
            field_id: "title".to_string(),
            text: "A generated photo".to_string(),
        })
        .map_err(failed)?;
    check(title.staged.len() == 1, "the title is staged")?;

    println!("6. Pending Changes, and what a write would do");
    for op in engine.pending().map_err(failed)? {
        println!(
            "      {}: {} {}",
            name(&op.path),
            op.field_label,
            fasttagger_core::plan::entry_text(&op.action)
        );
    }
    let review = engine.review().map_err(failed)?;
    println!(
        "      {} photos would be written; tags: {}",
        review.impact.will_change,
        review
            .impact
            .targets
            .iter()
            .map(|(tag, files)| format!("{tag} in {files}"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    println!(
        "      {} photo cannot be written; it is shown as unsupported",
        review.impact.unsupported
    );
    // A photo with something that the edit may make wrong is written, and the review announces it.
    for plan in &review.plans {
        for risk in &plan.footprint.risks {
            println!("      {} is written, with this announcement: {risk}", name(&plan.path));
        }
    }
    check(
        review.impact.will_change == 3 && review.impact.unsupported == 1 && review.impact.conflict == 0,
        "the batch impact names three photos to write, one that is unsupported, and no conflict",
    )?;
    check(
        review.impact.at_risk == 1
            && review
                .plans
                .iter()
                .any(|plan| plan.path.ends_with("motion.jpg") && !plan.footprint.risks.is_empty()),
        "motion.jpg is announced, as the one photo with something that the edit may make wrong",
    )?;

    println!("7. Write Changed Metadata");
    let report = engine
        .write(&AtomicBool::new(false), &mut |path, outcome| {
            println!("      {}: {}", name(path), outcome_text(outcome));
        })
        .map_err(failed)?;
    check(
        report.count(|outcome| matches!(outcome, FileOutcome::Committed { .. })) == 3,
        "three photos went through prepare, verify and commit",
    )?;
    check(
        report.count(|outcome| matches!(outcome, FileOutcome::Refused(_))) == 1,
        "the photo with two XMP segments was refused, with the reason",
    )?;
    let left = engine.pending().map_err(failed)?;
    check(
        left.len() == 1 && left[0].path.ends_with("twice.jpg"),
        "its edit stays in Pending Changes; the written ones are gone from it",
    )?;
    let deleted = engine.discard(&[left[0].id.clone()]).map_err(failed)?;
    check(
        deleted.discarded == 1 && engine.pending().map_err(failed)?.is_empty(),
        "the user deletes it, and nothing is pending",
    )?;

    println!("8. Read back");
    let written = engine.view(&tagged).map_err(failed)?;
    println!("      tagged.jpg, Keywords: {}", written.text("keywords"));
    check(
        written.text("keywords") == "river; glacier;",
        "the keyword was appended to the photo's own",
    )?;
    let tags = engine.all_metadata(&tagged).map_err(failed)?;
    let holds = |group: &str, tag: &str, value: &str| {
        tags.iter()
            .any(|row| row.group == group && row.tag == tag && row.value == value)
    };
    for row in tags.iter().filter(|row| row.tag == "Subject" || row.tag == "Keywords") {
        println!("      {} {} = {}", row.group, row.tag, row.value);
    }
    check(
        holds("XMP:XMP-dc", "Subject", "river; glacier") && holds("IPTC", "Keywords", "river; glacier"),
        "XMP and IPTC both hold the two keywords",
    )?;
    let plain_view = engine.view(&plain).map_err(failed)?;
    println!(
        "      plain.jpg, Title: {}; Keywords: {}",
        plain_view.text("title"),
        plain_view.text("keywords")
    );
    check(
        plain_view.text("title") == "A generated photo" && plain_view.text("keywords") == "glacier;",
        "both edits of plain.jpg were written in its one transaction",
    )?;
    let picture_after = thumbs::picture(&tagged, 320).map_err(failed)?;
    check(
        picture_after.rgb == picture_before.rgb,
        "the picture decodes to the same pixels",
    )?;
    let motion_view = engine.view(&motion).map_err(failed)?;
    println!("      motion.jpg, Keywords: {}", motion_view.text("keywords"));
    check(
        motion_view.text("keywords") == "glacier;",
        "motion.jpg was written, and reads with its keyword",
    )?;
    check(hash(&twice)? == originals[3], "the refused photo was never touched")?;

    println!("9. Restore last write for tagged.jpg");
    let restored = engine.restore_last_write(&tagged).map_err(failed)?;
    for (path, outcome) in &restored.files {
        let done = match outcome {
            FileOutcome::Committed { .. } => "restored".to_string(),
            other => outcome_text(other),
        };
        println!("      {}: {done}", name(path));
    }
    check(
        hash(&tagged)? == originals[1],
        "the photo is its original again, byte for byte",
    )?;
    check(
        engine.view(&tagged).map_err(failed)?.text("keywords") == "river;",
        "and reads as before the write",
    )?;
    Ok(())
}
