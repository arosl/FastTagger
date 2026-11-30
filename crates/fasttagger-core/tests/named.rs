//! The named operations of the Command Builder (SPEC.md §3.4), through the
//! engine as the window calls them: real files, the product's backend, the whole transaction. The keywords
//! that an operation produces are staged and written by Write like those of an entry; the other
//! operations write no photo.

mod common;

use common::{Lab, iptc, xmp};
use fasttagger_core::commit::FileOutcome;
use fasttagger_core::engine::StageRequest;
use fasttagger_core::files::FileDone;
use fasttagger_core::model::{Reason, RefusalCode};
use fasttagger_core::named::{CellValue, ColumnUse, Copying, Delimiter, NewName, Verdict};
use fasttagger_core::synth;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

fn write(lab: &Lab) {
    let report = lab
        .engine
        .write(&AtomicBool::new(false), &mut |_, _| {})
        .expect("the write runs");
    let committed = |outcome: &FileOutcome| matches!(outcome, FileOutcome::Committed { .. });
    assert!(
        report.files.iter().all(|(_, outcome)| committed(outcome)),
        "{:?}",
        report.files
    );
}

/// What a photo holds on disk in a field, as the panel shows it.
fn held(lab: &Lab, photo: &Path, field: &str) -> String {
    lab.engine.view(photo).expect("the photo is read").text(field)
}

fn stage(lab: &Lab, photo: &Path, field: &str, text: &str) {
    let request = StageRequest {
        files: vec![photo.to_path_buf()],
        field_id: field.to_string(),
        text: text.to_string(),
    };
    let report = lab.engine.stage(&request).expect("it is staged");
    // A path is a second pending change, of the flat field.
    assert!(!report.staged.is_empty(), "{report:?}");
}

fn ids(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|id| (*id).to_string()).collect()
}

fn keywords(lab: &Lab, name: &str, words: &[&str]) -> PathBuf {
    match words {
        [] => lab.photo(name, Vec::new()),
        words => lab.photo(name, vec![xmp(words), iptc(words)]),
    }
}

/// A photo taken at this time (EXIF's DateTimeOriginal).
fn taken(lab: &Lab, name: &str, date: &str) -> PathBuf {
    let segment = synth::exif_texts_segment(&[(synth::DATE_TIME_ORIGINAL, date)]).unwrap();
    lab.photo(name, vec![segment])
}

fn csv_file(lab: &Lab, name: &str, text: &str) -> PathBuf {
    let file = lab.dir.beside().join(name);
    std::fs::write(&file, text).unwrap();
    file
}

// -------------------------------------------------------------------------------------------------
// Export and import

#[test]
fn an_export_holds_what_the_files_hold_and_reads_back_as_an_import() {
    let lab = Lab::new();
    let river = keywords(&lab, "IMG_1.jpg", &["river", "two, with comma", "three \"quoted\""]);
    let plain = keywords(&lab, "IMG_2.jpg", &[]);
    let broken = lab.photos().join("IMG_3.jpg");
    std::fs::write(&broken, b"not a photo").unwrap();
    // A pending change is not in the file: the export is of what the files hold.
    stage(&lab, &plain, "keywords", "pending only");
    let photos = vec![river.clone(), plain.clone(), broken.clone()];
    let fields = ids(&["keywords", "hierarchical-keywords", "title"]);
    let chosen = lab.dir.beside().join("export");
    let report = lab
        .engine
        .export_csv(&photos, &fields, Delimiter::Tab, &chosen, &|| false, &mut |_| {})
        .unwrap()
        .expect("it was not stopped");
    let file = lab.dir.beside().join("export.csv");
    assert_eq!(report.file, file.to_string_lossy());
    assert_eq!((report.rows, report.not_read.len(), report.not_shown), (2, 1, 0));
    assert_eq!(report.not_read[0].0, broken.to_string_lossy());
    let text = std::fs::read_to_string(&file).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines,
        [
            "SourceFile\tMWG:Keywords\tXMP:XMP-lr:HierarchicalSubject\tXMP:XMP-dc:Title".to_string(),
            format!(
                "{}\t\"river; two, with comma; three \"\"quoted\"\"\"\t\t",
                river.display()
            ),
            format!("{}\t\t\t", plain.display()),
        ]
    );

    // The file is read back as an import: every photo by its row, the title not.
    let import = lab.engine.csv_import(&file, &photos).unwrap();
    let uses: Vec<&ColumnUse> = import.columns.iter().map(|(_, used)| used).collect();
    assert_eq!(uses[0], &ColumnUse::SourceFile);
    assert!(matches!(uses[1], ColumnUse::Field { field_id, .. } if field_id == "keywords"));
    assert!(matches!(uses[2], ColumnUse::Field { field_id, .. } if field_id == "hierarchical-keywords"));
    assert!(matches!(uses[3], ColumnUse::NotUsed { why } if why == "only keywords are edited"));
    assert_eq!(import.photos.len(), 2);
    assert_eq!(
        import.photos[0].values[0].1,
        CellValue::List(ids(&["river", "two, with comma", "three \"quoted\""]))
    );
    assert_eq!(import.photos[1].values[0].1, CellValue::Keep);
    assert_eq!(import.unnamed, 1, "the photo that could not be read has no row");

    // Commas are another delimiter, of the same content.
    let commas = lab.dir.beside().join("commas.csv");
    lab.engine
        .export_csv(&photos[..1], &fields, Delimiter::Comma, &commas, &|| false, &mut |_| {})
        .unwrap();
    let text = std::fs::read_to_string(&commas).unwrap();
    assert!(text.starts_with("SourceFile,MWG:Keywords,"), "{text}");
}

#[test]
fn an_export_that_is_stopped_or_named_as_a_photo_writes_no_file() {
    let lab = Lab::new();
    let photo = keywords(&lab, "IMG_1.jpg", &["river"]);
    let before = std::fs::read(&photo).unwrap();
    let fields = ids(&["keywords"]);
    let stopped = lab.dir.beside().join("stopped.csv");
    let answer = lab
        .engine
        .export_csv(
            std::slice::from_ref(&photo),
            &fields,
            Delimiter::Tab,
            &stopped,
            &|| true,
            &mut |_| {},
        )
        .unwrap();
    assert!(answer.is_none());
    assert!(!stopped.exists());
    let refused = lab
        .engine
        .export_csv(
            std::slice::from_ref(&photo),
            &fields,
            Delimiter::Tab,
            &photo,
            &|| false,
            &mut |_| {},
        )
        .unwrap_err();
    assert!(refused.message.contains(".csv"), "{}", refused.message);
    assert_eq!(std::fs::read(&photo).unwrap(), before, "the photo is as it was");
    let unknown = lab
        .engine
        .export_csv(
            &[photo],
            &ids(&["nothing"]),
            Delimiter::Tab,
            &stopped,
            &|| false,
            &mut |_| {},
        )
        .unwrap_err();
    assert!(unknown.message.contains("no such field"));
}

#[test]
fn keywords_of_a_csv_file_are_staged_and_written_as_the_file_says_and_other_columns_are_not() {
    if !common::writes_here("NAMED") {
        return;
    }
    let lab = Lab::new();
    let a = keywords(&lab, "IMG_a.jpg", &["old1", "old2"]);
    let b = keywords(&lab, "IMG_b.jpg", &["keep"]);
    let c = keywords(&lab, "IMG_c.jpg", &["gone"]);
    let d = keywords(&lab, "IMG_d.jpg", &["twice"]);
    let e = keywords(&lab, "IMG_e.jpg", &["not named"]);
    let photos = vec![a.clone(), b.clone(), c.clone(), d.clone(), e.clone()];
    let title_before = held(&lab, &a, "title");
    let text = format!(
        "SourceFile,Keywords,Title\n\
         {},\"new1; new2;new1\",A title\n\
         {},,\n\
         {},'',\n\
         /elsewhere/IMG_x.jpg,x,\n\
         {},one,\n\
         {},two,\n",
        a.display(),
        b.display(),
        c.display(),
        d.display(),
        d.display().to_string().to_uppercase(),
    );
    let file = csv_file(&lab, "in.csv", &text);
    let import = lab.engine.csv_import(&file, &photos).unwrap();
    assert_eq!(
        import.photos.iter().map(|p| p.photo.clone()).collect::<Vec<_>>(),
        [a.clone(), b.clone(), c.clone()]
    );
    assert_eq!(import.elsewhere, [(5, "/elsewhere/IMG_x.jpg".to_string())]);
    assert_eq!(import.twice, [d.to_string_lossy().into_owned()]);
    assert_eq!(import.unnamed, 1);
    // Nothing is staged or changed by reading it.
    assert_eq!(lab.engine.pending_count().unwrap(), 0);

    let staged = lab.engine.stage_csv(&import).unwrap();
    assert_eq!((staged.staged(), staged.photos()), (2, 2), "{staged:?}");
    assert!(staged.not_staged().is_empty());
    assert_eq!(held(&lab, &a, "keywords"), "old1; old2;", "staging changes no photo");
    write(&lab);
    assert_eq!(held(&lab, &a, "keywords"), "new1; new2;");
    assert_eq!(held(&lab, &b, "keywords"), "keep;", "an empty cell changes nothing");
    assert_eq!(held(&lab, &c, "keywords"), "", "'' removes the keywords");
    assert_eq!(held(&lab, &d, "keywords"), "twice;", "named twice: left as it is");
    assert_eq!(held(&lab, &e, "keywords"), "not named;");
    assert_eq!(held(&lab, &a, "title"), title_before, "only keywords are edited");
    // Both tags of the field have them (MWG:Keywords).
    let all = lab.engine.all_metadata(&a).unwrap();
    let values = |group: &str, tag: &str| -> Vec<String> {
        let rows = all.iter().filter(|row| row.group == group && row.tag == tag);
        rows.map(|row| row.value.clone()).collect()
    };
    assert_eq!(values("IPTC", "Keywords"), ["new1; new2"]);
    assert_eq!(values("XMP:XMP-dc", "Subject"), ["new1; new2"]);
}

#[test]
fn a_hierarchical_column_comes_before_the_flat_one_so_the_photo_holds_both_as_the_file_says() {
    if !common::writes_here("NAMED") {
        return;
    }
    let lab = Lab::new();
    let both = keywords(&lab, "IMG_1.jpg", &["old"]);
    let paths_only = keywords(&lab, "IMG_2.jpg", &["old"]);
    let photos = vec![both.clone(), paths_only.clone()];
    let text = format!(
        "SourceFile\tKeywords\tHierarchicalSubject\n{}\tsea; Spain\tplaces|Spain\n{}\t\tplaces|France\n",
        both.display(),
        paths_only.display()
    );
    let file = csv_file(&lab, "in.csv", &text);
    let import = lab.engine.csv_import(&file, &photos).unwrap();
    lab.engine.stage_csv(&import).unwrap();
    write(&lab);
    assert_eq!(held(&lab, &both, "hierarchical-keywords"), "places|Spain;");
    assert_eq!(
        held(&lab, &both, "keywords"),
        "sea; Spain;",
        "exactly what the file says"
    );
    assert_eq!(held(&lab, &paths_only, "hierarchical-keywords"), "places|France;");
    // Without a flat cell, the flat field follows the new path, as a typed path does.
    let flat = held(&lab, &paths_only, "keywords");
    assert!(flat.contains("old;") && flat.contains("France;"), "{flat}");
}

#[test]
fn a_csv_file_that_cannot_be_used_says_why() {
    let lab = Lab::new();
    let photo = keywords(&lab, "IMG_1.jpg", &[]);
    let no_source = csv_file(&lab, "a.csv", "Keywords\nx\n");
    let e = lab
        .engine
        .csv_import(&no_source, std::slice::from_ref(&photo))
        .unwrap_err();
    assert!(e.message.contains("SourceFile"), "{}", e.message);
    let latin1 = lab.dir.beside().join("b.csv");
    std::fs::write(&latin1, b"SourceFile,Keywords\n/p/a.jpg,caf\xe9\n").unwrap();
    let e = lab
        .engine
        .csv_import(&latin1, std::slice::from_ref(&photo))
        .unwrap_err();
    assert!(e.message.contains("UTF-8"), "{}", e.message);
    let open = csv_file(&lab, "c.csv", "SourceFile,Keywords\n/p/a.jpg,\"x\n");
    let e = lab.engine.csv_import(&open, &[photo]).unwrap_err();
    assert!(e.message.contains("line 2"), "{}", e.message);
}

#[test]
fn a_cell_with_a_value_that_no_entry_can_hold_is_refused_for_its_photo_only() {
    let lab = Lab::new();
    let a = keywords(&lab, "IMG_a.jpg", &[]);
    let b = keywords(&lab, "IMG_b.jpg", &[]);
    let text = format!(
        "SourceFile,Keywords\n{},***multiple_values***\n{},fine\n",
        a.display(),
        b.display()
    );
    let file = csv_file(&lab, "in.csv", &text);
    let import = lab.engine.csv_import(&file, &[a.clone(), b.clone()]).unwrap();
    let staged = lab.engine.stage_csv(&import).unwrap();
    assert_eq!(staged.staged(), 1);
    let not = staged.not_staged();
    assert_eq!(not.len(), 1);
    assert_eq!(not[0].0, a.to_string_lossy());
    assert!(matches!(not[0].2, Reason::Refused(refusal) if refusal.code == RefusalCode::InvalidValue));
}

// -------------------------------------------------------------------------------------------------
// A reference photo

#[test]
fn the_keywords_of_a_reference_photo_replace_or_join_those_of_the_photos() {
    if !common::writes_here("NAMED") {
        return;
    }
    let lab = Lab::new();
    let reference = keywords(&lab, "reference.jpg", &["x", "y"]);
    stage(&lab, &reference, "hierarchical-keywords", "a|b");
    write(&lab);
    let one = keywords(&lab, "IMG_1.jpg", &["old"]);
    let two = keywords(&lab, "IMG_2.jpg", &[]);
    let read = lab.engine.reference(&reference).unwrap();
    let field = |id: &str| read.fields.iter().find(|field| field.field_id == id).unwrap().clone();
    assert_eq!(field("keywords").keywords, ["x", "y", "a", "b"]);
    assert_eq!(field("hierarchical-keywords").keywords, ["a|b"]);
    assert!(read.fields.iter().all(|field| field.why_not.is_none()));

    let all = ids(&["keywords", "hierarchical-keywords"]);
    let photos = vec![one.clone(), two.clone()];
    let staged = lab
        .engine
        .copy_keywords(&read, &all, Copying::Replace, &photos)
        .unwrap();
    assert_eq!(staged.photos(), 2);
    write(&lab);
    for photo in [&one, &two] {
        assert_eq!(held(&lab, photo, "keywords"), "x; y; a; b;");
        assert_eq!(held(&lab, photo, "hierarchical-keywords"), "a|b;");
    }

    // Added to each photo's own.
    let three = keywords(&lab, "IMG_3.jpg", &["own"]);
    let staged = lab
        .engine
        .copy_keywords(&read, &ids(&["keywords"]), Copying::Add, &[three.clone(), one.clone()])
        .unwrap();
    assert_eq!(staged.fields[0].1.unchanged, [one.to_string_lossy().into_owned()]);
    write(&lab);
    assert_eq!(held(&lab, &three, "keywords"), "own; x; y; a; b;");
    assert_eq!(held(&lab, &three, "hierarchical-keywords"), "");
}

#[test]
fn a_field_that_the_reference_holds_no_keywords_in_is_left_as_it_is() {
    let lab = Lab::new();
    let empty = keywords(&lab, "reference.jpg", &[]);
    let photo = keywords(&lab, "IMG_1.jpg", &["mine"]);
    let read = lab.engine.reference(&empty).unwrap();
    assert!(read.fields.iter().all(|field| field.why_not.is_some()), "{read:?}");
    let staged = lab
        .engine
        .copy_keywords(
            &read,
            &ids(&["keywords", "hierarchical-keywords"]),
            Copying::Replace,
            std::slice::from_ref(&photo),
        )
        .unwrap();
    assert_eq!(staged.staged(), 0);
    assert_eq!(lab.engine.pending_count().unwrap(), 0);
    let gone = lab.engine.reference(&lab.photos().join("not there.jpg")).unwrap_err();
    assert!(!gone.message.is_empty());
}

// -------------------------------------------------------------------------------------------------
// Names from the date taken

#[test]
fn photos_get_their_date_taken_as_name_and_take_their_pending_changes_along() {
    let lab = Lab::new();
    let there = lab.photo("20190623_152738.jpg", Vec::new());
    let p1 = taken(&lab, "p1.jpg", "2019:06:23 15:27:38");
    let p2 = taken(&lab, "p2.JPG", "2019:06:23 15:27:38");
    let p3 = lab.photo("p3.jpg", Vec::new());
    let p4 = taken(&lab, "p4.jpg", "2020:01:02 03:04:05");
    std::fs::write(lab.photos().join("p4.xmp"), b"<x:xmpmeta xmlns:x='adobe:ns:meta/'/>").unwrap();
    stage(&lab, &p1, "keywords", "goes along");
    let photos = vec![p1.clone(), p2.clone(), p3.clone(), p4.clone()];
    let lines = lab
        .engine
        .rename_plan(&photos, &|| false, &mut |_| {})
        .unwrap()
        .expect("not stopped");
    let to = |name: &str| NewName::To { name: name.to_string() };
    let names: Vec<&NewName> = lines.iter().map(|line| &line.name).collect();
    assert_eq!(names[0], &to("20190623_152738-1.jpg"));
    assert_eq!(names[1], &to("20190623_152738-2.JPG"), "the extension stays as it is");
    assert!(matches!(names[2], NewName::Kept { why } if why.contains("no date taken")));
    assert_eq!(names[3], &to("20200102_030405.jpg"));
    assert_eq!(lines[0].taken.as_deref(), Some("2019-06-23 15:27:38"));
    assert!(p1.exists(), "nothing is renamed by the plan");
    // The renames publish a name with the rename that overwrites nothing, which some volumes do not have.
    if !common::moves_here("NAMED") {
        return;
    }

    let report = lab
        .engine
        .rename_by_date(&lines, &AtomicBool::new(false), &mut |_| {})
        .unwrap();
    assert_eq!(report.files.len(), 3, "only the photos that get a name: {report:?}");
    let renamed = lab.photos().join("20190623_152738-1.jpg");
    assert!(matches!(&report.files[0].1, FileDone::At { path, .. } if Path::new(path) == renamed));
    assert!(renamed.exists() && !p1.exists());
    assert!(lab.photos().join("20190623_152738-2.JPG").exists());
    assert!(
        matches!(&report.files[2].1, FileDone::NotDone { why: Reason::Refused(r) } if r.code == RefusalCode::AssociatedSidecar)
    );
    assert!(p4.exists(), "a photo with a sidecar keeps its name");
    assert!(there.exists());
    let pending = lab.engine.pending().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(Path::new(&pending[0].path), renamed, "the pending change went along");

    // Named so now.
    let again = lab
        .engine
        .rename_plan(&[renamed], &|| false, &mut |_| {})
        .unwrap()
        .unwrap();
    assert_eq!(again[0].name, NewName::Same);
}

#[test]
fn a_rename_that_is_stopped_starts_no_further_photo() {
    let lab = Lab::new();
    let a = taken(&lab, "a.jpg", "2001:01:01 01:01:01");
    let b = taken(&lab, "b.jpg", "2002:02:02 02:02:02");
    let lines = lab
        .engine
        .rename_plan(&[a.clone(), b.clone()], &|| false, &mut |_| {})
        .unwrap()
        .unwrap();
    let report = lab
        .engine
        .rename_by_date(&lines, &AtomicBool::new(true), &mut |_| {})
        .unwrap();
    assert!(report.files.is_empty());
    assert_eq!(report.not_started.len(), 2);
    assert!(a.exists() && b.exists());
    let stopped = lab.engine.rename_plan(&[a], &|| true, &mut |_| {}).unwrap();
    assert!(stopped.is_none());
}

// -------------------------------------------------------------------------------------------------
// The check

#[test]
fn the_check_says_what_is_good_what_is_read_only_what_is_at_risk_and_what_cannot_be_read() {
    let lab = Lab::new();
    let good = keywords(&lab, "good.jpg", &["fine"]);
    let sidecar = keywords(&lab, "side.jpg", &[]);
    std::fs::write(lab.photos().join("side.xmp"), b"<x:xmpmeta xmlns:x='adobe:ns:meta/'/>").unwrap();
    let trailer = lab.photos().join("trailer.jpg");
    let mut bytes = std::fs::read(&good).unwrap();
    bytes.extend_from_slice(b"unknown data after the end of the image");
    std::fs::write(&trailer, bytes).unwrap();
    let broken = lab.photos().join("broken.jpg");
    std::fs::write(&broken, b"not a photo at all").unwrap();
    let png = lab.photos().join("p.png");
    std::fs::write(&png, synth::png(&synth::PngSpec::default()).unwrap()).unwrap();
    let heic = lab.photos().join("h.heic");
    std::fs::write(&heic, synth::heic(None)).unwrap();
    let photos = vec![good.clone(), sidecar, trailer, broken, png, heic];
    let before: Vec<Vec<u8>> = photos.iter().map(|photo| std::fs::read(photo).unwrap()).collect();
    let mut done = Vec::new();
    let found = lab
        .engine
        .validate(&photos, &|| false, &mut |n| done.push(n))
        .unwrap()
        .expect("not stopped");
    assert_eq!(done, [1, 2, 3, 4, 5, 6]);
    let verdicts: Vec<Verdict> = found.iter().map(|one| one.verdict).collect();
    assert_eq!(
        verdicts,
        [
            Verdict::Good,
            Verdict::ReadOnly,
            Verdict::Notes,
            Verdict::Unreadable,
            Verdict::Good,
            Verdict::Good
        ],
        "{found:#?}"
    );
    assert!(found[1].lines[0].contains("sidecar"), "{:?}", found[1].lines);
    assert!(
        found[2]
            .lines
            .iter()
            .any(|line| line.starts_with("A keyword edit: ") && line.contains("after the end of the picture data")),
        "{:?}",
        found[2].lines
    );
    assert!(!found[3].lines.is_empty());
    let after: Vec<Vec<u8>> = photos.iter().map(|photo| std::fs::read(photo).unwrap()).collect();
    assert_eq!(before, after, "the check writes nothing");
    let stopped = lab.engine.validate(&[good], &|| true, &mut |_| {}).unwrap();
    assert!(stopped.is_none());
}
