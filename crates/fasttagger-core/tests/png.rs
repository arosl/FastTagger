//! PNG through the whole of FastTagger (SPEC.md §6.4, §10.7, §17.9): what is read, written and
//! refused, held against the oracle, against damaged files and against the bytes of the source.

mod common;

use common::png::PNG_RULES;
use common::shadow::{self, RULES, Scope, Shadow};
use common::{Lab, report};
use fasttagger_core::commit::{self, FileOutcome, MetadataBackend, Reading};
use fasttagger_core::engine::StageRequest;
use fasttagger_core::inspect::{self, Structure};
use fasttagger_core::jpeg::Container;
use fasttagger_core::model::{Refusal, RefusalCode, Snapshot, TagOccurrence};
use fasttagger_core::native::NativeBackend;
use fasttagger_core::plan::{self, FileFacts, Footprint, PlanState, PlannedOperation};
use fasttagger_core::synth::{self, PngSpec};
use fasttagger_core::thumbs;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    synth::png_chunk(kind, data).unwrap()
}

fn xmp(keywords: &[&str]) -> Vec<u8> {
    synth::png_xmp_chunk(&synth::xmp_packet(keywords)).unwrap()
}

fn iptc(keywords: &[&str]) -> Vec<u8> {
    synth::png_iptc_chunk(keywords).unwrap()
}

fn png(chunks: Vec<Vec<u8>>) -> Vec<u8> {
    let spec = PngSpec {
        chunks,
        ..PngSpec::default()
    };
    synth::png(&spec).unwrap()
}

fn photo(lab: &Lab, name: &str, bytes: &[u8]) -> PathBuf {
    let path = lab.photos().join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

/// The types of the chunks of a PNG, with the keywords of its texts.
fn chunks(path: &Path) -> Vec<String> {
    let bytes = std::fs::read(path).unwrap();
    let mut at = 8;
    let mut found = Vec::new();
    while let Some(head) = bytes.get(at..at + 8) {
        let length = u32::from_be_bytes(head[..4].try_into().unwrap()) as usize;
        let kind = String::from_utf8(head[4..].to_vec()).unwrap();
        let data = &bytes[at + 8..at + 8 + length];
        let keyword = data.split(|b| *b == 0).next().unwrap_or(&[]);
        found.push(match kind.as_str() {
            "tEXt" | "zTXt" | "iTXt" => format!("{kind}:{}", String::from_utf8_lossy(keyword)),
            _ => kind.clone(),
        });
        at += length + 12;
        if kind == "IEND" {
            break;
        }
    }
    found
}

#[test]
fn keywords_are_written_where_fpt_writes_them_and_an_original_comes_back() {
    if !common::writes_here("PNG") {
        return;
    }
    let lab = Lab::new();
    for (name, source, after) in [
        (
            "plain.png",
            png(vec![]),
            vec![
                "IHDR",
                "zTXt:Raw profile type iptc",
                "iTXt:XML:com.adobe.xmp",
                "IDAT",
                "IEND",
            ],
        ),
        (
            "xmp.png",
            png(vec![xmp(&["old"])]),
            vec![
                "IHDR",
                "iTXt:XML:com.adobe.xmp",
                "zTXt:Raw profile type iptc",
                "IDAT",
                "IEND",
            ],
        ),
        (
            "both.png",
            png(vec![
                iptc(&["old"]),
                chunk(b"gAMA", &45_455u32.to_be_bytes()),
                xmp(&["old"]),
            ]),
            vec![
                "IHDR",
                "zTXt:Raw profile type iptc",
                "gAMA",
                "iTXt:XML:com.adobe.xmp",
                "IDAT",
                "IEND",
            ],
        ),
    ] {
        let path = photo(&lab, name, &source);
        assert!(
            matches!(lab.tag(&path, "one; two"), FileOutcome::Committed { .. }),
            "{name}"
        );
        assert_eq!(lab.keywords(&path), "one; two;", "{name}");
        assert_eq!(chunks(&path), after, "{name}");
        let batch = lab.engine.restorable_batch().unwrap().expect("a batch to restore");
        let report = lab
            .engine
            .restore_batch(
                &batch.batch_id,
                &std::sync::atomic::AtomicBool::new(false),
                &mut |_, _| {},
            )
            .unwrap();
        assert_eq!(report.restored(), 1, "{name}: {report:?}");
        assert!(
            std::fs::read(&path).unwrap() == source,
            "{name}: the original comes back byte for byte"
        );
    }
}

/// What is done with several photos is done with JPEGs and PNGs alike: they are listed and shown, tagged with
/// one edit, and put back as one batch. A file that is no picture is named and stays as it is.
#[test]
fn a_folder_of_jpegs_and_pngs_is_tagged_and_restored_as_one() {
    if !common::writes_here("PNG") {
        return;
    }
    let lab = Lab::new();
    let packet = synth::xmp_segment(&synth::xmp_packet(&["river"])).unwrap();
    let spec = synth::JpegSpec {
        segments: vec![packet],
        ..synth::JpegSpec::default()
    };
    photo(&lab, "IMG_1.jpg", &synth::jpeg(&spec).unwrap());
    photo(&lab, "IMG_2.png", &png(vec![xmp(&["river"])]));
    photo(&lab, "IMG_3.JPG", &synth::jpeg(&synth::JpegSpec::default()).unwrap());
    photo(&lab, "IMG_10.PNG", &png(vec![]));
    photo(&lab, "IMG_11.png", b"not a picture");

    let listing = thumbs::list_folder(&lab.photos()).unwrap();
    let names: Vec<&str> = listing.entries.iter().map(|entry| entry.name.as_str()).collect();
    assert_eq!(
        names,
        ["IMG_1.jpg", "IMG_2.png", "IMG_3.JPG", "IMG_10.PNG", "IMG_11.png"]
    );
    let paths: Vec<PathBuf> = listing.entries.iter().map(|entry| entry.path.clone()).collect();
    let (pictures, [other]) = paths.split_at(4) else {
        unreachable!()
    };
    for path in pictures {
        assert!(thumbs::picture(path, 160).is_ok(), "{}", path.display());
    }
    assert!(thumbs::picture(other, 160).is_err());
    let read = || -> Vec<Vec<u8>> { paths.iter().map(|path| std::fs::read(path).unwrap()).collect() };
    let originals = read();

    // One edit of all of them: what is no picture is named and gets none.
    let staged = lab
        .engine
        .stage(&StageRequest {
            files: paths.clone(),
            field_id: "keywords".to_string(),
            text: "+++glacier".to_string(),
        })
        .unwrap();
    assert_eq!((staged.staged.len(), staged.not_staged.len()), (4, 1), "{staged:?}");
    assert!(read() == originals, "staging writes nothing");
    let written = lab.write();
    assert_eq!(written.files.len(), 4);
    let committed = |outcome: &FileOutcome| matches!(outcome, FileOutcome::Committed { .. });
    assert!(
        written.files.iter().all(|(_, outcome)| committed(outcome)),
        "{written:?}"
    );
    let held: Vec<String> = pictures.iter().map(|path| lab.keywords(path)).collect();
    assert_eq!(held, ["river; glacier;", "river; glacier;", "glacier;", "glacier;"]);
    assert!(read()[4] == originals[4]);

    let batch = lab.engine.restorable_batch().unwrap().expect("a batch to restore");
    let never = std::sync::atomic::AtomicBool::new(false);
    let report = lab
        .engine
        .restore_batch(&batch.batch_id, &never, &mut |_, _| {})
        .unwrap();
    assert_eq!(report.restored(), 4, "{report:?}");
    assert!(read() == originals, "each original comes back byte for byte");
}

// ---------------------------------------------------------------------------------------------
// The shadow comparison (SPEC.md §17.2)

/// What is decoded of a PNG: every standard tag. (The digest is none that readers of a PNG go by.)
const DECODED: Scope<'static> = Scope::Only(&["EXIF", "IPTC", "XMP"]);

#[test]
fn the_native_code_reads_and_writes_what_the_oracle_does_on_every_png_profile() {
    let Some(oracle) = common::oracle_for("the shadow comparison of PNG") else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let cases = shadow::cases_named(common::png::all(), "png", dir.path());
    let rules = [RULES, PNG_RULES].concat();
    let shadow = Shadow {
        oracle: &oracle,
        subject: &NativeBackend,
        subject_numbers_copies: false,
        scope: DECODED,
        rules: &rules,
    };
    let edits = |label: &str| {
        let mut edits = shadow::common_edits();
        if ["png-plain", "png-xmp", "png-iptc", "png-both"].contains(&label) {
            edits.extend(shadow::single_tag_edits());
            edits.push(shadow::markup_edit());
        }
        edits
    };
    let reports = [shadow.reads(&cases), shadow.writes(&cases, &edits)];
    for (what, found) in ["READS", "WRITES"].iter().zip(&reports) {
        report(&format!("SHADOW {what} PNG {found}"));
    }
    for found in &reports {
        assert!(found.passes(), "the shadow comparison (PNG) found differences: {found}");
    }
    let [reads, writes] = &reports;
    assert_eq!(
        shadow::idle_rules(PNG_RULES, &[reads, writes]),
        Vec::<&str>::new(),
        "a rule that its fixture does not need explains nothing"
    );
}

/// The texts of a PNG with a documented name are read as the oracle reads them.
#[test]
fn texts_are_read_as_the_oracle_reads_them() {
    let Some(oracle) = common::oracle_for("the texts of PNG") else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let cases = shadow::cases_named(common::png::all(), "png", dir.path());
    let case = cases.iter().find(|case| case.label == "png-texts").unwrap();
    let reading = Reading::of(&case.path).unwrap();
    let texts = |snapshot: Snapshot| -> BTreeSet<(String, String, String)> {
        let of_texts = |o: &TagOccurrence| {
            ["PNG-TextualData", "PNG-CompressedText", "PNG-InternationalText"].contains(&o.path.as_str())
        };
        let texts = snapshot.occurrences.into_iter().filter(of_texts);
        texts.map(|o| (o.path, o.tag.name, format!("{:?}", o.value))).collect()
    };
    let (theirs, ours) = (
        texts(oracle.read(&reading).unwrap()),
        texts(NativeBackend.read(&reading).unwrap()),
    );
    assert_eq!(ours, theirs);
    assert_eq!(ours.len(), 6, "{ours:?}");
}

// ---------------------------------------------------------------------------------------------
// What is refused, and what is announced

fn refused(lab: &Lab, path: &Path, field: &str) -> Refusal {
    let staged = lab.stage_field(path, field, "one; two");
    assert_eq!(staged.staged.len(), 1, "{:?}", staged.not_staged);
    let mut report = lab.write();
    lab.engine.discard(&[staged.staged[0].id.clone()]).unwrap();
    match report.files.remove(0).1 {
        FileOutcome::Refused(refusal) => refusal,
        other => unreachable!("{}: {other:?}", path.display()),
    }
}

#[test]
fn what_cannot_be_verified_is_refused_with_its_reason_and_stays_as_it_is() {
    let lab = Lab::new();
    for (name, bytes, reason) in common::png::unverifiable() {
        let path = photo(&lab, &format!("{name}.png"), &bytes);
        let view = lab.engine.view(&path).unwrap();
        let refusal = view.read_only.expect(name);
        assert_eq!(refusal.code, RefusalCode::UnsupportedProfile, "{name}");
        assert!(refusal.message.contains(reason), "{name}: {}", refusal.message);
        let refusal = refused(&lab, &path, "keywords");
        assert!(refusal.message.contains(reason), "{name}: {}", refusal.message);
        assert!(std::fs::read(&path).unwrap() == bytes, "{name}");
    }
    // Where only the IPTC block is the problem, other tags can be edited.
    if !common::writes_here("PNG") {
        return;
    }
    for (name, bytes, reason) in common::png::unverifiable_iptc() {
        let path = photo(&lab, &format!("{name}.png"), &bytes);
        let refusal = refused(&lab, &path, "keywords");
        assert_eq!(refusal.code, RefusalCode::UnsupportedProfile, "{name}");
        assert!(refusal.message.contains(reason), "{name}: {}", refusal.message);
        assert!(std::fs::read(&path).unwrap() == bytes, "{name}");
        let staged = lab.stage_field(&path, "title", "a title");
        assert_eq!(staged.staged.len(), 1, "{name}: {:?}", staged.not_staged);
        assert!(
            matches!(lab.write().files[0].1, FileOutcome::Committed { .. }),
            "{name}"
        );
        assert_eq!(lab.field(&path, "title"), "a title", "{name}");
    }
}

/// ExifTool refuses to write a file whose name says another format (observed), so nobody knows what a
/// program makes of it.
#[test]
fn a_file_whose_name_says_another_format_is_shown_and_not_edited() {
    let lab = Lab::new();
    let jpeg = synth::jpeg(&synth::JpegSpec {
        segments: vec![common::xmp(&["old"])],
        ..Default::default()
    })
    .unwrap();
    for (name, bytes, said) in [
        (
            "a.png",
            jpeg,
            "its name says that it is a PNG file, and it is a JPEG file",
        ),
        (
            "b.JPG",
            png(vec![xmp(&["old"])]),
            "its name says that it is a JPEG file, and it is a PNG file",
        ),
    ] {
        let path = photo(&lab, name, &bytes);
        let view = lab.engine.view(&path).unwrap();
        assert_eq!(view.text("keywords"), "old;", "{name}");
        let refusal = view.read_only.expect(name);
        assert!(refusal.message.contains(said), "{}", refusal.message);
        assert!(thumbs::picture(&path, 64).is_ok(), "{name}");
    }
}

#[test]
fn what_an_edit_may_make_wrong_is_announced_before_the_write() {
    if !common::writes_here("PNG") {
        return;
    }
    const SIGNED: &str = "digital signature";
    let lab = Lab::new();
    let tail = |trailer: &[u8]| {
        synth::png(&PngSpec {
            trailer: trailer.to_vec(),
            ..common::png::spec_with(vec![])
        })
        .unwrap()
    };
    let note = || {
        chunk(
            b"eXIf",
            &synth::exif_maker_note_segment(b"a maker's note").unwrap()[10..],
        )
    };
    let index = common::png::image_data_index;
    let cases: Vec<(&str, Vec<u8>, &[&str])> = vec![
        ("plain", png(vec![]), &[]),
        ("usual", png(common::png::usual_chunks()), &[]),
        ("animation", common::png::animation(vec![]), &[]),
        (
            "credentials",
            png(vec![chunk(b"caBX", b"\0\0\0\x0cjumbdata")]),
            &["content credentials"],
        ),
        ("signed", png(vec![chunk(b"dSIG", b"a signature")]), &[SIGNED]),
        ("seal", png(vec![chunk(b"seAl", b"<seal/>")]), &[SIGNED]),
        ("trailer", tail(b"more"), &["4 bytes after the end of the picture data"]),
        // A new chunk goes behind the note, and in front of Apple's index of the image data.
        ("note", png(vec![note()]), &[]),
        (
            "note behind",
            png(vec![xmp(&["old"]), iptc(&["old"]), note()]),
            &["EXIF block, which has a maker note"],
        ),
        ("index", png(vec![index()]), &[]),
        ("index behind", png(vec![xmp(&["old"]), index()]), &[]),
        (
            "index in front",
            png(vec![index(), xmp(&["old"])]),
            &["index of its picture data (iDOT)"],
        ),
    ];
    let behind = common::png::photo_behind(vec![xmp(&["old"]), index()]);
    let more: (&str, Vec<u8>, &[&str]) = ("index behind the image", behind, &["index of its picture data (iDOT)"]);
    for (name, bytes, said) in cases.into_iter().chain([more]) {
        let path = photo(&lab, &format!("{name}.png"), &bytes);
        lab.stage(&path, "one; two");
        let review = lab.engine.review().unwrap();
        let risks = &review.plans[0].footprint.risks;
        assert_eq!(risks.len(), said.len(), "{name}: {risks:?}");
        for (risk, said) in risks.iter().zip(said) {
            assert!(risk.contains(said), "{name}: {risk}");
        }
        assert!(
            matches!(lab.write().files[0].1, FileOutcome::Committed { .. }),
            "{name}"
        );
        assert_eq!(lab.keywords(&path), "one; two;", "{name}");
        // All of them keep every byte outside of the two containers.
        let both = [Container::Xmp, Container::Iptc];
        let after = std::fs::read(&path).unwrap();
        assert!(
            common::png::without(&after, &both) == common::png::without(&bytes, &both),
            "{name}"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// The check of a prepared file (SPEC.md §9.3)

/// A photo, an edit of its keywords, and the file that the native backend prepares.
struct Prepared {
    facts: FileFacts,
    source: Vec<u8>,
    footprint: Footprint,
    good: Vec<u8>,
}

impl Prepared {
    fn of(source: Vec<u8>, field: &str, entry: &str) -> Prepared {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.png");
        std::fs::write(&path, &source).unwrap();
        let facts = commit::examine(&NativeBackend, &path).unwrap();
        let fields = shadow::fields();
        let field = fields.iter().find(|f| f.id == field).unwrap();
        let operation = PlannedOperation {
            id: "1".to_string(),
            field_id: field.id.clone(),
            field_fingerprint: field.fingerprint(),
            action: plan::parse_entry(entry, field.kind()).unwrap(),
        };
        let planned = plan::plan_for(&facts, &fields, &[operation]);
        assert_eq!(planned.state, PlanState::Change);
        let (good, left) = shadow::prepare(&NativeBackend, &path, &facts, &planned.footprint);
        assert!(!left);
        Prepared {
            facts,
            source,
            footprint: planned.footprint,
            good: good.unwrap(),
        }
    }

    /// What the transaction finds in a file in the place of the prepared one.
    fn found(&self, bytes: &[u8]) -> Vec<String> {
        let after = Structure::of(bytes);
        let mut found = inspect::compare(&self.facts.structure, &after, &self.footprint.containers);
        found.extend(inspect::compare_inside(
            (&self.facts.structure, &self.source),
            (&after, bytes),
            &self.footprint,
        ));
        match fasttagger_core::native::read(bytes) {
            Ok(snapshot) => found.extend(plan::verify_snapshot(
                &self.facts.snapshot,
                &snapshot,
                &self.footprint,
                None,
                inspect::moves(&self.facts.structure, &after),
            )),
            Err(refusal) => found.push(refusal.message),
        }
        found
    }
}

type Chunks = Vec<([u8; 4], Vec<u8>)>;

/// A photo with something of everything.
fn rich() -> Vec<u8> {
    let spec = PngSpec {
        width: 8,
        height: 8,
        data_chunks: 2,
        chunks: vec![
            chunk(b"gAMA", &45_455u32.to_be_bytes()),
            iptc(&["old", "river"]),
            xmp(&["old", "river"]),
            chunk(b"prVt", b"private"),
            common::png::text("Title", b"a title"),
        ],
        behind: vec![chunk(b"tIME", &[7, 230, 1, 2, 3, 4, 5])],
        trailer: b"behind".to_vec(),
        ..PngSpec::default()
    };
    synth::png(&spec).unwrap()
}

#[test]
fn every_byte_of_a_prepared_file_is_checked() {
    let prepared = Prepared::of(rich(), "keywords", "new; river");
    assert_eq!(prepared.found(&prepared.good), Vec::<String>::new(), "the control");
    // Any byte of the file.
    for at in 0..prepared.good.len() {
        let mut bytes = prepared.good.clone();
        bytes[at] ^= 1;
        assert!(!prepared.found(&bytes).is_empty(), "byte {at}");
    }
    // Any byte of the data of any chunk, and of its type, with the right checksum.
    let (chunks, rest) = common::png::taken_apart(&prepared.good);
    for (n, (kind, data)) in chunks.iter().enumerate() {
        let with = |kind: [u8; 4], data: Vec<u8>| {
            let mut chunks = chunks.clone();
            chunks[n] = (kind, data);
            prepared.found(&common::png::put_together(&chunks, &rest))
        };
        for at in 0..4 {
            let mut other = *kind;
            other[at] ^= 0x20;
            assert!(!with(other, data.clone()).is_empty(), "the type of chunk {n}, {at}");
        }
        // The data of the profile is compressed: what is in it is changed below.
        for at in (0..data.len()).filter(|_| kind != b"zTXt") {
            let mut other = data.clone();
            other[at] ^= 1;
            assert!(!with(*kind, other).is_empty(), "byte {at} of chunk {n}");
        }
        let longer = [&data[..], b"x"].concat();
        assert!(!with(*kind, longer).is_empty(), "a longer chunk {n}");
    }
    // Any character of the profile.
    let profile = chunks.iter().position(|(kind, _)| kind == b"zTXt").unwrap();
    let text = inflated(&chunks[profile].1);
    for at in 0..text.len() {
        let mut other = text.clone();
        // A digit stays one.
        other[at] = match other[at] {
            b'0'..=b'8' | b'a'..=b'e' => other[at] + 1,
            b'9' => b'a',
            b'f' => b'0',
            byte => byte ^ 1,
        };
        let mut chunks = chunks.clone();
        chunks[profile].1 = packed("Raw profile type iptc", &other);
        let found = prepared.found(&common::png::put_together(&chunks, &rest));
        assert!(!found.is_empty(), "character {at} of the profile");
    }
}

fn inflated(data: &[u8]) -> Vec<u8> {
    use std::io::Read;
    let at = data.iter().position(|b| *b == 0).unwrap() + 2;
    let mut text = Vec::new();
    flate2::read::ZlibDecoder::new(&data[at..])
        .read_to_end(&mut text)
        .unwrap();
    text
}

/// The data of a compressed text chunk.
fn packed(keyword: &str, text: &[u8]) -> Vec<u8> {
    let whole = common::png::compressed(keyword, text);
    whole[8..whole.len() - 4].to_vec()
}

#[test]
fn chunks_that_go_come_or_move_are_found() {
    for (field, entry) in [
        ("keywords", "new; river"),
        ("title", "a title"),
        ("IPTC:Keywords", "new"),
    ] {
        let prepared = Prepared::of(rich(), field, entry);
        assert_eq!(
            prepared.found(&prepared.good),
            Vec::<String>::new(),
            "{field}: the control"
        );
        let (chunks, rest) = common::png::taken_apart(&prepared.good);
        let found = |chunks: &Chunks| prepared.found(&common::png::put_together(chunks, &rest));
        for n in 0..chunks.len() {
            let mut gone = chunks.clone();
            gone.remove(n);
            assert!(!found(&gone).is_empty(), "{field}: without chunk {n}");
            let mut doubled = chunks.clone();
            doubled.insert(n, chunks[n].clone());
            assert!(!found(&doubled).is_empty(), "{field}: chunk {n} twice");
            for to in (0..chunks.len()).filter(|to| *to != n) {
                let mut moved = chunks.clone();
                let chunk = moved.remove(n);
                moved.insert(to, chunk);
                // Two chunks of one kind with the same bytes, or the end in front of itself, are no move.
                if moved != chunks {
                    assert!(!found(&moved).is_empty(), "{field}: chunk {n} at {to}");
                }
            }
        }
        for trailer in [&b""[..], b"behinD", b"behind it"] {
            let bytes = common::png::put_together(&chunks, trailer);
            assert!(!prepared.found(&bytes).is_empty(), "{field}: {trailer:?}");
        }
    }
}

/// What the edit writes is in the chunks that ExifTool and FPT write it in, and in no other form.
#[test]
fn another_form_of_an_edited_container_is_found() {
    let prepared = Prepared::of(rich(), "keywords", "new; river");
    let (chunks, rest) = common::png::taken_apart(&prepared.good);
    let place = |kind: &[u8; 4]| chunks.iter().position(|(k, _)| k == kind).unwrap();
    let with = |n: usize, whole: Vec<u8>| {
        let mut chunks = chunks.clone();
        chunks[n] = (whole[4..8].try_into().unwrap(), whole[8..whole.len() - 4].to_vec());
        prepared.found(&common::png::put_together(&chunks, &rest))
    };
    let data = &chunks[place(b"iTXt")].1;
    let packet = data[b"XML:com.adobe.xmp\0\0\0\0\0".len()..].to_vec();
    assert_eq!(
        with(place(b"iTXt"), common::png::packet_in_form(0, &packet)),
        Vec::<String>::new()
    );
    for form in 1..7 {
        let found = with(place(b"iTXt"), common::png::packet_in_form(form, &packet));
        assert!(!found.is_empty(), "form {form}");
    }
    let text = inflated(&chunks[place(b"zTXt")].1);
    let list = list_of(&text);
    let named = |name: &str, data: &[u8]| synth::png_raw_profile(name, data);
    let iptc = place(b"zTXt");
    assert_eq!(
        with(iptc, common::png::compressed("Raw profile type iptc", &text)),
        Vec::<String>::new()
    );
    for (what, whole) in [
        ("a plain text", common::png::text("Raw profile type iptc", &text)),
        (
            "another keyword",
            common::png::compressed("Raw profile type 8bim", &text),
        ),
        (
            "another name",
            common::png::compressed("Raw profile type iptc", &named("iptc", &list)),
        ),
        (
            "a bare block",
            common::png::compressed("Raw profile type iptc", &named("IPTC profile", &list[12..])),
        ),
        (
            "no profile",
            common::png::compressed("Raw profile type iptc", b"no profile"),
        ),
    ] {
        assert!(!with(iptc, whole).is_empty(), "{what}");
    }
}

/// The bytes of a raw profile.
fn list_of(text: &[u8]) -> Vec<u8> {
    let lines: Vec<&[u8]> = text.split(|b| *b == b'\n').skip(3).collect();
    let digits = String::from_utf8(lines.concat()).unwrap();
    let pairs = (0..digits.len() / 2).map(|n| u8::from_str_radix(&digits[2 * n..2 * n + 2], 16).unwrap());
    pairs.collect()
}

/// A new packet and a new profile go in front of the image data, and nowhere else.
#[test]
fn a_new_container_is_held_to_its_place() {
    let source = png(vec![
        chunk(b"gAMA", &45_455u32.to_be_bytes()),
        common::png::image_data_index(),
    ]);
    let prepared = Prepared::of(source, "keywords", "new");
    let (chunks, rest) = common::png::taken_apart(&prepared.good);
    let kinds: Vec<&[u8; 4]> = chunks.iter().map(|(kind, _)| kind).collect();
    assert_eq!(kinds, [b"IHDR", b"gAMA", b"zTXt", b"iTXt", b"iDOT", b"IDAT", b"IEND"]);
    assert_eq!(prepared.found(&prepared.good), Vec::<String>::new(), "the control");
    for n in [2, 3] {
        for to in [1, 4, 5] {
            let mut moved = chunks.clone();
            let chunk = moved.remove(n);
            moved.insert(to, chunk);
            let found = prepared.found(&common::png::put_together(&moved, &rest));
            assert!(!found.is_empty(), "chunk {n} at {to}");
        }
    }
}

/// An edit and its inverse give the first bytes back, where nothing new was made.
#[test]
fn an_edit_and_its_inverse_give_the_source_back() {
    for source in [
        png(vec![xmp(&["old", "river"])]),
        png(vec![common::png::packet_in_form(
            1,
            synth::xmp_packet(&["old", "river"]).as_bytes(),
        )]),
        rich(),
    ] {
        let there = Prepared::of(source.clone(), "XMP-dc:Subject", "+++new");
        let back = Prepared::of(there.good.clone(), "XMP-dc:Subject", "---new");
        assert!(there.good != source && back.good == source);
    }
    // A packet that is made goes again with what it was made for.
    let there = Prepared::of(png(vec![]), "XMP-dc:Subject", "new");
    let back = Prepared::of(there.good.clone(), "XMP-dc:Subject", "");
    assert!(back.good == png(vec![]));
    let there = Prepared::of(png(vec![]), "keywords", "new");
    let back = Prepared::of(there.good.clone(), "keywords", "");
    assert!(back.good == png(vec![]));
}

/// ImageMagick's two copies of one block are edited alike, and both go when the block is emptied.
#[test]
fn a_block_in_two_profiles_is_edited_in_both() {
    let source = common::png::all()
        .into_iter()
        .find(|p| p.name == "png-imagemagick")
        .unwrap()
        .bytes;
    let prepared = Prepared::of(source, "keywords", "new; river");
    assert_eq!(prepared.found(&prepared.good), Vec::<String>::new());
    let (chunks, rest) = common::png::taken_apart(&prepared.good);
    let kinds: Vec<&[u8; 4]> = chunks.iter().map(|(kind, _)| kind).collect();
    assert_eq!(kinds, [b"IHDR", b"zTXt", b"tEXt", b"iTXt", b"IDAT", b"IEND"]);
    let digits = |text: &[u8]| list_of(text);
    let bare = digits(&chunks[2].1[b"Raw profile type iptc\0".len()..]);
    let list = digits(&inflated(&chunks[1].1));
    assert!(
        list.windows(bare.len()).any(|window| window == bare),
        "the same block in both"
    );
    assert!(bare.windows(3).any(|window| window == b"new"));
    // One of the two that stays as it was.
    let (old, _) = common::png::taken_apart(&prepared.source);
    for n in [1, 2] {
        let mut half = chunks.clone();
        half[n] = old[n].clone();
        assert!(
            !prepared.found(&common::png::put_together(&half, &rest)).is_empty(),
            "{n}"
        );
        let mut gone = chunks.clone();
        gone.remove(n);
        assert!(
            !prepared.found(&common::png::put_together(&gone, &rest)).is_empty(),
            "{n}"
        );
    }
}

/// A chunk with the keyword of a packet that holds none: it is there and not decoded, no second packet is made
/// beside it, and other tags can be edited. (Found by the hostile files: the two readings have to agree.)
#[test]
fn a_packet_that_cannot_be_read_is_never_taken_for_none() {
    let lab = Lab::new();
    for (name, unreadable) in [
        ("keyword alone", chunk(b"iTXt", b"XML:com.adobe.xmp")),
        ("no fields", chunk(b"iTXt", b"XML:com.adobe.xmp\0")),
        (
            "another compression",
            chunk(b"iTXt", b"XML:com.adobe.xmp\0\x01\x07\0\0packed"),
        ),
        ("no flag", chunk(b"iTXt", b"XML:com.adobe.xmp\0\x02\0\0\0packet")),
        ("no data", chunk(b"iTXt", b"XML:com.adobe.xmp\0\0\0\0\0")),
        ("damaged data", chunk(b"iTXt", b"XML:com.adobe.xmp\0\x01\0\0\0no zlib")),
        ("profile", chunk(b"zTXt", b"Raw profile type xmp")),
    ] {
        let bytes = png(vec![unreadable]);
        let path = photo(&lab, &format!("{name}.png"), &bytes);
        let shown = lab.engine.all_metadata(&path).unwrap();
        assert!(
            shown.iter().any(|row| row.tag == "NotDecoded" && row.group == "XMP"),
            "{name}: {shown:?}"
        );
        refused(&lab, &path, "keywords");
        assert!(std::fs::read(&path).unwrap() == bytes, "{name}");
        let staged = lab.stage_field(&path, "title", "a title");
        assert_eq!(staged.staged.len(), 1, "{name}: {:?}", staged.not_staged);
        assert!(matches!(lab.write().files[0].1, FileOutcome::Refused(_)), "{name}");
        let ids: Vec<String> = lab.engine.pending().unwrap().into_iter().map(|op| op.id).collect();
        lab.engine.discard(&ids).unwrap();
        assert!(std::fs::read(&path).unwrap() == bytes, "{name}");
    }
}
