//! Hostile metadata and the native code (SPEC.md §17.5, §10.2 "Bounded" and "No panic and no
//! guess"): the readers get files from anywhere, and a release build ends on a panic. Nothing that
//! a file holds panics the app, hangs it, or leads to a new file that the reader could not account
//! for.
//!
//! Each test damages one kind of container, with a fixed seed, in generated variants, and prints its
//! numbers. The variants that `cargo test` tries are over in seconds. A long run tries a hundred
//! times as many, with the overflow checks that only such a build has:
//!
//! ```text
//! FASTTAGGER_HOSTILE_ROUNDS=100 cargo test -p fasttagger-core --test hostile
//! ```
//!
//! A variant that fails is kept in the folder that `FASTTAGGER_HOSTILE_KEEP` names.

mod common;

use common::{Lab, Random, heic, png, profiles, report, without};
use fasttagger_core::commit::{self, FileOutcome, MetadataBackend, PrepareRequest, Reading};
use fasttagger_core::inspect::{self, Structure};
use fasttagger_core::jpeg::{self, Container, SegmentClass};
use fasttagger_core::model::{
    EditAction, FieldValue, MetadataValue, NOT_DECODED, Refusal, RefusalCode, Snapshot, TagId, TagOccurrence,
};
use fasttagger_core::native::{self, NativeBackend};
use fasttagger_core::plan::{self, FieldDefinition, PlanState, TagKind};
use fasttagger_core::store::{StagedBy, StagedOperation};
use fasttagger_core::{synth, thumbs};
use md5::{Digest, Md5};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long everything that the app does with one photo may take here: a test is not optimised, and
/// other programs run beside it. (What the worst input costs is measured in the modules themselves,
/// next to their bounds.)
const LONGEST: Duration = Duration::from_secs(20);

/// How many variants a test tries.
fn rounds(few: usize) -> usize {
    let times = std::env::var("FASTTAGGER_HOSTILE_ROUNDS").ok();
    few * times.and_then(|times| times.parse::<usize>().ok()).unwrap_or(1).max(1)
}

// ---------------------------------------------------------------------------------------------
// What the app does with a photo

fn field(id: &str, tag: &str) -> FieldDefinition {
    FieldDefinition {
        id: id.to_string(),
        label: id.to_string(),
        tags: vec![tag.to_string()],
        multiline: false,
        legacy_size: None,
        legacy_db: None,
        flat_field: None,
        provenance: "test".to_string(),
    }
}

fn fields() -> Vec<FieldDefinition> {
    vec![
        field("keywords", "MWG:Keywords"),
        field("subject", "XMP:XMP-dc:Subject"),
        field("title", "XMP:XMP-dc:Title"),
        field("city", "XMP:XMP-photoshop:City"),
        field("iptc-keywords", "IPTC:Keywords"),
        field("iptc-city", "IPTC:City"),
    ]
}

/// What was done with the variants of one test.
#[derive(Default)]
struct Tally {
    variants: usize,
    bytes: usize,
    /// Read, with nothing that was not decoded.
    whole: usize,
    not_decoded: usize,
    unreadable: usize,
    plans: usize,
    prepared: usize,
    /// New files with a list of image resources that the edit cut into several segments.
    cut: usize,
    /// New files of a photo with several lists of image resources, of which the edit changed some.
    apart: usize,
    /// New files in which the edit renewed several digests, or took them out.
    digests: usize,
    /// Writes through the whole transaction, and those that it committed.
    writes: usize,
    committed: usize,
    longest: Duration,
}

/// A folder in which photos are edited.
struct Bench {
    lab: Lab,
    photo: PathBuf,
    staging: PathBuf,
    fields: Vec<FieldDefinition>,
    tally: Tally,
}

/// What a container that was not read is called, for the family of its tags.
fn not_decoded(snapshot: &Snapshot, family0: &str) -> Vec<MetadataValue> {
    let marks = snapshot.occurrences.iter();
    marks
        .filter(|o| o.tag.name == NOT_DECODED && o.family0 == family0)
        .map(|o| o.value.clone())
        .collect()
}

/// The bytes of a photo without these containers.
fn without_containers(bytes: &[u8], containers: &[Container]) -> Vec<u8> {
    let class = |container: &Container| match container {
        Container::Xmp => Some(SegmentClass::Xmp),
        Container::Iptc => Some(SegmentClass::PhotoshopIrb),
        Container::Exif => Some(SegmentClass::Exif),
        // A JPEG has none.
        Container::ItemProperties => None,
    };
    match Structure::of(bytes) {
        Structure::Jpeg(_) => without(bytes, &containers.iter().filter_map(class).collect::<Vec<_>>()),
        Structure::Png(_) => common::png::without(bytes, containers),
        Structure::Heic(_) if containers.contains(&Container::Xmp) => common::heic::without_packet(bytes),
        Structure::Heic(_) => bytes.to_vec(),
    }
}

impl Bench {
    fn new() -> Bench {
        Bench::for_a("hostile.jpg")
    }

    fn for_a(name: &str) -> Bench {
        let mut lab = Lab::with_backend(Box::new(NativeBackend));
        lab.engine.set_fields(fields());
        let photo = lab.photos().join(name);
        let staging = lab.photos().join("staging");
        std::fs::create_dir(&staging).expect("a staging folder");
        Bench {
            lab,
            photo,
            staging,
            fields: fields(),
            tally: Tally::default(),
        }
    }

    /// Everything that the app does with a photo: the reading of it, and an edit up to the new
    /// file, which must be exactly the planned one.
    fn use_photo(&mut self, random: &mut Random, bytes: &[u8]) {
        std::fs::write(&self.photo, bytes).expect("the photo is written");
        // The picture of a HEIC is found by reading its tables too, and where the system has a
        // decoder, the decoder gets what passes FastTagger's bounds.
        if fasttagger_core::heic::is_heic(bytes) {
            for edge in [160, thumbs::FULL] {
                let _ = thumbs::picture(&self.photo, edge);
            }
        }
        let read = native::read(bytes);
        let examined = commit::examine(&NativeBackend, &self.photo);
        let Ok(facts) = examined else {
            assert!(read.is_err(), "{examined:?}");
            self.tally.unreadable += 1;
            return;
        };
        assert_eq!(read.as_ref().ok(), Some(&facts.snapshot), "two readings differ");
        let is_mark = |o: &TagOccurrence| o.tag.name == NOT_DECODED;
        match facts.snapshot.occurrences.iter().any(is_mark) {
            true => self.tally.not_decoded += 1,
            false => self.tally.whole += 1,
        }
        for field in &self.fields {
            let value = plan::read_field(field, &facts.snapshot, &facts.profile);
            let _ = plan::display(&value);
        }
        for _ in 0..2 {
            self.edit(random, bytes, &facts);
        }
        assert_eq!(
            std::fs::read(&self.photo).expect("the photo"),
            bytes,
            "the photo changed"
        );
        if random.chance(8) {
            self.write(random, bytes);
        }
    }

    /// An entry for one field, as somebody types it.
    fn entry(random: &mut Random) -> &'static str {
        // (Øé is what two bytes of the generators are shown as in a block that is not UTF-8.)
        random.pick(&[
            "Oslo",
            "+++Oslo",
            "---river",
            "river; Oslo",
            "",
            "+++old; new",
            "+++ø",
            "Øé; Oslo",
            "---Øé",
        ])
    }

    /// Plans an edit, prepares the new file, and looks at it.
    fn edit(&mut self, random: &mut Random, bytes: &[u8], facts: &plan::FileFacts) {
        // Half of the edits of a HEIC are a turn of its picture.
        let is_heic = matches!(facts.structure, Structure::Heic(_));
        let (field, action) = if is_heic && random.chance(50) {
            let field = plan::orientation_field().clone();
            let now = plan::read_field(&field, &facts.snapshot, &facts.profile);
            let Ok(next) = plan::turned(&now, *random.pick(&[plan::Turn::Left, plan::Turn::Right])) else {
                return;
            };
            (field, EditAction::Set(next))
        } else {
            let field = random.pick(&self.fields).clone();
            let Ok(action) = plan::parse_entry(Bench::entry(random), field.kind()) else {
                return;
            };
            (field, action)
        };
        let operation = StagedOperation {
            id: "1".to_string(),
            action_id: "1".to_string(),
            path: facts.path.clone(),
            field_id: field.id.clone(),
            field_label: field.label.clone(),
            field_fingerprint: field.fingerprint(),
            library_fingerprint: None,
            action,
            before: FieldValue::Missing,
            expected: FieldValue::Missing,
            source: facts.revision.clone(),
            staged_by: StagedBy::Window,
            created_ms: 0,
            seq: 0,
        };
        let planned = commit::plan_photo(&NativeBackend, &self.photo, &self.fields, &[operation]);
        let (facts, planned) = planned.expect("a photo that was read is planned");
        if planned.state != PlanState::Change {
            return;
        }
        self.tally.plans += 1;
        let request = PrepareRequest {
            source: &self.photo,
            source_sha256: &facts.revision.sha256,
            source_bytes: None,
            staging: "staging",
            output_name: "new.jpg",
            footprint: &planned.footprint,
        };
        NativeBackend
            .prepare(&request)
            .expect("what the plan says can be written can be written");
        self.tally.prepared += 1;
        let prepared = Reading::of(&request.output()).expect("the new file is read");
        std::fs::remove_file(request.output()).expect("the new file is removed");

        let structures = [&facts.structure, &prepared.structure];
        let lists = structures.map(|structure| {
            let structure = structure.jpeg();
            let lists = structure
                .into_iter()
                .flat_map(|s| s.photoshop.iter().map(move |list| (s, list)));
            lists
                .map(|(s, list)| {
                    let parts = list.segments.iter().map(|k| s.segments[*k].sha256.as_str());
                    parts.collect::<Vec<_>>()
                })
                .collect::<Vec<_>>()
        });
        let is_cut = |list: &Vec<&str>| list.len() > 1 && !lists[0].contains(list);
        self.tally.cut += usize::from(lists[1].iter().any(is_cut));
        let changed = lists[0].iter().filter(|list| !lists[1].contains(list)).count();
        self.tally.apart += usize::from(lists[0].len() > 1 && changed > 0);
        let digests = facts.snapshot.occurrences.iter().filter(|o| o.tag.name == "IPTCDigest");
        self.tally.digests += usize::from(planned.footprint.renew_digest && digests.count() > 1);

        // The reader could account for the containers that were edited, and it reads the new file
        // as it read the photo. A turn of a HEIC changes its tables, which the checks below hold to it.
        let after = NativeBackend.read(&prepared).expect("the new file is read as a photo");
        let turns = planned.footprint.containers.contains(&Container::ItemProperties);
        for (container, family0, other) in [
            (Container::Xmp, "XMP", Container::Iptc),
            (Container::Iptc, "Photoshop", Container::Xmp),
        ] {
            if planned.footprint.containers.contains(&container) {
                let marks = not_decoded(&facts.snapshot, family0);
                assert!(marks.is_empty(), "{family0} was edited and not read: {marks:?}");
                let problems = match &facts.structure {
                    Structure::Jpeg(jpeg) => &jpeg.problems,
                    Structure::Png(png) => &png.problems,
                    Structure::Heic(heic) => &heic.problems,
                };
                assert!(problems.is_empty(), "{problems:?}");
            } else if !turns {
                // A container that the edit is not about is the same, byte for byte.
                assert!(
                    without_containers(bytes, &[other]) == without_containers(&prepared.bytes, &[other]),
                    "{family0}"
                );
            }
            assert_eq!(not_decoded(&after, family0), not_decoded(&facts.snapshot, family0));
        }
        let both = [Container::Xmp, Container::Iptc];
        assert!(
            turns || without_containers(bytes, &both) == without_containers(&prepared.bytes, &both),
            "bytes outside of the edited containers changed"
        );
        // The checks of the transaction find nothing.
        let mut violations = inspect::compare(&facts.structure, &prepared.structure, &planned.footprint.containers);
        violations.extend(inspect::compare_inside(
            (&facts.structure, bytes),
            (&prepared.structure, &prepared.bytes),
            &planned.footprint,
        ));
        violations.extend(plan::verify_snapshot(
            &facts.snapshot,
            &after,
            &planned.footprint,
            None,
            inspect::moves(&facts.structure, &prepared.structure),
        ));
        assert!(violations.is_empty(), "{violations:?}");
    }

    /// Writes an entry through the whole transaction: the photo is then the new file, or it is as it
    /// was.
    fn write(&mut self, random: &mut Random, bytes: &[u8]) {
        let field = random.pick(&self.fields).id.clone();
        let staged = self.lab.stage_field(&self.photo, &field, Bench::entry(random));
        if staged.staged.is_empty() {
            return;
        }
        self.tally.writes += 1;
        let outcomes = self.lab.write().files;
        let now = std::fs::read(&self.photo).expect("the photo is there");
        for (_, outcome) in &outcomes {
            match outcome {
                FileOutcome::Committed { .. } => {
                    self.tally.committed += 1;
                    assert!(native::read(&now).is_ok());
                }
                FileOutcome::NoOp | FileOutcome::Refused(_) | FileOutcome::Conflict(_) => {
                    assert!(now == bytes, "{outcome:?}, and the photo changed");
                    // What the plan lets through is exactly the planned file.
                    let is_late = |r: &Refusal| r.code == RefusalCode::VerificationFailed;
                    assert!(
                        !matches!(outcome, FileOutcome::Refused(refusal) if is_late(refusal)),
                        "{outcome:?}"
                    );
                }
                other => unreachable!("a write of a hostile photo ended as {other:?}"),
            }
        }
        let pending = self.lab.engine.pending().expect("the staged edits");
        let left: Vec<String> = pending.into_iter().map(|operation| operation.id).collect();
        self.lab.engine.discard(&left).expect("the edit is discarded");
    }

    /// Tries what `generate` gives. A panic is reported with the number of its variant.
    fn run(mut self, what: &str, seed: u64, few: usize, mut generate: impl FnMut(&mut Random) -> Vec<u8>) -> Tally {
        let mut random = Random(seed);
        for variant in 0..rounds(few) {
            let bytes = generate(&mut random);
            let started = Instant::now();
            let used = std::panic::catch_unwind(AssertUnwindSafe(|| self.use_photo(&mut random, &bytes)));
            let taken = started.elapsed();
            if let Err(why) = used {
                let said = why.downcast_ref::<String>().map(String::as_str);
                let said = said.or(why.downcast_ref::<&str>().copied()).unwrap_or("");
                let kept = keep(what, &bytes);
                unreachable!("{what}, variant {variant} ({} bytes, {kept}): {said}", bytes.len());
            }
            assert!(
                taken < LONGEST,
                "{what}, variant {variant} ({} bytes): {taken:?}",
                bytes.len()
            );
            self.tally.variants += 1;
            self.tally.bytes += bytes.len();
            self.tally.longest = self.tally.longest.max(taken);
        }
        let t = &self.tally;
        assert!(
            std::fs::read_dir(&self.staging)
                .expect("the staging folder")
                .next()
                .is_none()
        );
        report(&format!(
            "HOSTILE {what}: {} variants ({} KiB); {} read whole, {} with a container that is not decoded, {} not read; {} edits planned, {} new files ({} with a list that the edit cut, {} of photos with several lists, {} with several digests renewed), each exactly the planned one; {} writes, {} committed; no panic; the longest took {} ms",
            t.variants,
            t.bytes / 1024,
            t.whole,
            t.not_decoded,
            t.unreadable,
            t.plans,
            t.prepared,
            t.cut,
            t.apart,
            t.digests,
            t.writes,
            t.committed,
            t.longest.as_millis()
        ));
        self.tally
    }
}

/// Where the variant that failed is kept, for whoever looks into it: below the folder that
/// `FASTTAGGER_HOSTILE_KEEP` names, or nowhere.
fn keep(what: &str, bytes: &[u8]) -> String {
    let Some(folder) = std::env::var_os("FASTTAGGER_HOSTILE_KEEP").filter(|folder| !folder.is_empty()) else {
        return "not kept".to_string();
    };
    let name = format!("{}.bin", what.replace(' ', "-"));
    match std::fs::write(Path::new(&folder).join(&name), bytes) {
        Ok(()) => name,
        Err(e) => e.to_string(),
    }
}

// ---------------------------------------------------------------------------------------------
// Damage

/// A photo in pieces: its segments in front of the scan, as marker and contents, and the rest. What
/// has the marker 0 is bytes between two segments, or a marker without contents, as they are.
#[derive(Clone)]
struct Pieces {
    segments: Vec<(u8, Vec<u8>)>,
    rest: Vec<u8>,
}

impl Pieces {
    fn of(bytes: &[u8]) -> Option<Pieces> {
        let structure = jpeg::inspect(bytes);
        let scan = structure.segments.iter().position(|s| s.marker == 0xda)?;
        let (header, behind) = structure.segments.split_at(scan);
        Some(Pieces {
            segments: header
                .iter()
                .map(|s| {
                    // A marker without contents is two bytes as they are.
                    let as_it_is = s.class.is_between() || s.length < 4;
                    let (marker, head) = if as_it_is { (0, 0) } else { (s.marker, 4) };
                    let end = (s.offset + s.length) as usize;
                    (marker, bytes[s.offset as usize + head..end].to_vec())
                })
                .collect(),
            rest: bytes[behind.first()?.offset as usize..].to_vec(),
        })
    }

    fn bytes(&self) -> Vec<u8> {
        let mut out = vec![0xff, 0xd8];
        for segment in &self.segments {
            out.extend(Pieces::encoded(segment));
        }
        out.extend_from_slice(&self.rest);
        out
    }

    /// The bytes of one piece. A segment holds no more than a segment can.
    fn encoded((marker, contents): &(u8, Vec<u8>)) -> Vec<u8> {
        let held = &contents[..contents.len().min(65_533)];
        match marker {
            0 => contents.clone(),
            _ => synth::segment(*marker, held).expect("a segment"),
        }
    }

    /// Takes out the segments that start so, and puts a new one at the place of the first.
    fn with(mut self, marker: u8, identifier: &[u8], contents: &[Vec<u8>]) -> Pieces {
        let is_it = |segment: &(u8, Vec<u8>)| segment.0 == marker && segment.1.starts_with(identifier);
        let place = self.segments.iter().position(is_it);
        let place = place.unwrap_or_else(|| {
            let leading = |s: &&(u8, Vec<u8>)| s.0 == 0xe0 || s.1.starts_with(b"Exif\0\0");
            self.segments.iter().take_while(leading).count()
        });
        self.segments.retain(|segment| !is_it(segment));
        let new = contents
            .iter()
            .map(|content| (marker, [identifier, content.as_slice()].concat()));
        self.segments.splice(place..place, new);
        self
    }
}

const XMP: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const EXTENDED: &[u8] = b"http://ns.adobe.com/xmp/extension/\0";
const PHOTOSHOP: &[u8] = b"Photoshop 3.0\0";
const EXIF: &[u8] = b"Exif\0\0";
const MPF: &[u8] = b"MPF\0";

/// Every profile of the tests, and one photo with everything at once.
fn photos() -> Vec<Vec<u8>> {
    let mut photos: Vec<Vec<u8>> = profiles::all().into_iter().map(|profile| profile.bytes).collect();
    photos.extend(profiles::unsteady().into_iter().map(|profile| profile.bytes));
    photos.extend(profiles::understood_trailers().into_iter().map(|(_, bytes, _)| bytes));
    photos.extend(profiles::unverifiable().into_iter().map(|(_, bytes, _, _)| bytes));
    photos.extend(profiles::lifted().into_iter().map(|(_, bytes, _)| bytes));
    photos
}

/// A photo with every container in it, which can be edited.
fn full() -> Pieces {
    let spec = profiles::spec_with(
        vec![
            synth::exif_segment(1, Some(&profiles::preview(9))).expect("an EXIF segment"),
            common::xmp(&["river", "old"]),
            common::iptc(&["river", "old"]),
        ],
        vec![],
    );
    let photo = synth::jpeg(&spec).expect("a photo");
    Pieces::of(&photo).expect("a photo that can be taken apart")
}

/// The contents of every segment of the profiles that starts so.
fn contents(marker: u8, identifier: &[u8]) -> Vec<Vec<u8>> {
    let pieces = photos().into_iter().filter_map(|photo| Pieces::of(&photo));
    let mut found: Vec<Vec<u8>> = pieces
        .flat_map(|pieces| pieces.segments)
        .filter(|(m, _)| *m == marker)
        .filter_map(|(_, contents)| contents.strip_prefix(identifier).map(<[u8]>::to_vec))
        .collect();
    found.sort();
    found.dedup();
    assert!(!found.is_empty());
    found
}

/// Numbers that a length, a count or an offset is likely not to be ready for.
const NUMBERS: [u32; 16] = [
    0,
    1,
    2,
    3,
    7,
    8,
    0x7f,
    0x80,
    0xff,
    0x7fff,
    0x8000,
    0xfffe,
    0xffff,
    0x7fff_ffff,
    0x8000_0000,
    0xffff_ffff,
];

/// Changes some bytes, anywhere: single ones, numbers, pieces taken out, doubled, or put in.
fn damage(random: &mut Random, bytes: &mut Vec<u8>, tokens: &[&[u8]]) {
    for _ in 0..1 + random.below(4) {
        let at = random.below(bytes.len() + 1);
        let end = (at + 1 + random.below(64)).min(bytes.len());
        match random.below(9) {
            0 => {
                if let Some(byte) = bytes.get_mut(at) {
                    *byte = random.next() as u8;
                }
            }
            1 => {
                if let Some(byte) = bytes.get_mut(at) {
                    *byte ^= 1 << random.below(8);
                }
            }
            2 | 3 => {
                let number = *random.pick(&NUMBERS);
                let number = match random.below(4) {
                    0 => (number as u16).to_be_bytes().to_vec(),
                    1 => (number as u16).to_le_bytes().to_vec(),
                    2 => number.to_be_bytes().to_vec(),
                    _ => number.to_le_bytes().to_vec(),
                };
                for (place, byte) in bytes.iter_mut().skip(at).zip(number) {
                    *place = byte;
                }
            }
            4 => bytes.truncate(at.max(2)),
            5 => {
                bytes.drain(at..end);
            }
            6 => {
                let piece = bytes[at..end].to_vec();
                for _ in 0..1 + random.below(3) {
                    bytes.splice(at..at, piece.iter().copied());
                }
            }
            _ => {
                let token = random.pick(tokens).to_vec();
                bytes.splice(at..at, token);
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Whole files and their segments

#[test]
fn damaged_segments() {
    const TOKENS: [&[u8]; 14] = [
        b"\xff\xd8\xff",
        b"\xff\xd9",
        b"\xff\xda",
        b"\xff\xff\xff",
        b"\xff\x00",
        b"\xff\x01",
        b"\xff\x02\xff\xff",
        b"\xff\xd0",
        b"\xff\xe1\x00\x00",
        b"\xff\xe1\x00\x02",
        b"\xff\xed\xff\xff",
        b"\xff\xe1\x00\x1fhttp://ns.adobe.com/xap/1.0/\0",
        b"\xff\xed\x00\x10Photoshop 3.0\0",
        b"\xff\xe1\x00\x08Exif\0\0",
    ];
    let photos = photos();
    let tally = Bench::new().run("segments", 0x5eed_1001, 900, |random| {
        let photo = random.pick(&photos).clone();
        let pieces = Pieces::of(&photo).filter(|_| random.chance(60));
        let Some(mut pieces) = pieces else {
            let mut bytes = photo;
            damage(random, &mut bytes, &TOKENS);
            return bytes;
        };
        let one = random.below(pieces.segments.len());
        let segment = pieces.segments[one].clone();
        match random.below(8) {
            // Another order, a segment more, several times, or not at all.
            0 => pieces.segments = random.shuffled(&pieces.segments),
            1 => {
                let many = random.below(40);
                pieces.segments.splice(one..one, std::iter::repeat_n(segment, many));
            }
            2 => {
                pieces.segments.remove(one);
            }
            // Behind the start of the image data, and behind its end.
            3 => {
                let place = random.below(pieces.rest.len());
                pieces.rest.splice(place..place, Pieces::encoded(&segment));
            }
            4 => {
                let end = pieces.rest.len() - 2;
                pieces.rest.splice(end..end, Pieces::encoded(&segment));
            }
            // Another kind of segment with the same contents, and one without contents.
            5 => pieces.segments[one].0 = random.next() as u8,
            6 => {
                let length = random.below(segment.1.len() + 1).min(40);
                pieces.segments[one].1.truncate(length);
            }
            // The segment of another photo.
            _ => {
                let other = Pieces::of(random.pick(&photos)).map(|other| other.segments);
                for segment in other.unwrap_or_default() {
                    let place = random.below(pieces.segments.len() + 1);
                    pieces.segments.insert(place, segment);
                }
            }
        }
        let mut bytes = pieces.bytes();
        if random.chance(20) {
            damage(random, &mut bytes, &TOKENS);
        }
        bytes
    });
    assert!(tally.prepared > 100 && tally.not_decoded > 100, "the run says nothing");
}

/// Bytes between the segments (SPEC.md §10.4): fill bytes, stray bytes and markers
/// without contents anywhere, most of which are kept, and what looks like a marker in them.
#[test]
fn bytes_between_the_segments() {
    if !common::writes_here("HOSTILE") {
        return;
    }
    const RUNS: [&[u8]; 24] = [
        // Kept, as far as nothing else is wrong.
        b"\xff",
        b"\xff\xff",
        b"\xff\xff\xff\xff\xff\xff\xff\xff",
        b"\0",
        b"\0\0\0\0\0\0\0\0\0\0",
        b"stray",
        b"stray\xff",
        b"stray\xff\xff",
        b"\xe1\x00\x1fhttp://ns.adobe.com/xap/1.0/\0",
        b"\xed\x00\x10Photoshop 3.0\0\xff\xff",
        b"8BIM\x04\x04\0\0\0\0\0\x0a\x1c\x02\x19\x00\x05Delta",
        b"\x1a\0\0\0\x14\0\0\0\0\0\0\x16",
        // Markers without contents, kept too.
        b"\xff\x00",
        b"\xff\x01",
        b"\xff\xd3",
        b"\xff\x01stray",
        b"stray\xff\xff\x00\xff",
        b"stray\xff\x00stray",
        // Others: a second start, reserved, of a segment that is cut off, of the end.
        b"\xff\xd8",
        b"\xff\xd9",
        b"\xff\x73stray",
        b"stray\xffstray",
        b"\xff\xff\xe1",
        b"\xff\xfe\x00\x02",
    ];
    let photos = photos();
    let mut pieces: Vec<Pieces> = photos.iter().filter_map(|photo| Pieces::of(photo)).collect();
    // As often as all the others: one with every container, so that most of the edits have one.
    let many = pieces.len();
    pieces.extend(std::iter::repeat_n(full(), many));
    let tally = Bench::new().run("between", 0x5eed_100b, 900, |random| {
        let mut pieces = random.pick(&pieces).clone();
        let most = if random.chance(80) { 18 } else { RUNS.len() };
        let (everywhere, run) = (random.chance(15), random.below(most));
        let mut segments = Vec::new();
        for segment in &pieces.segments {
            if everywhere || random.chance(30) {
                let run = if everywhere { run } else { random.below(most) };
                // Directly behind the start of the file only fill bytes and markers may be.
                let first = segments.is_empty() && random.chance(90);
                let first = first.then(|| *random.pick(&[0, 1, 2, 12, 13, 14, 15]));
                segments.push((0, RUNS[first.unwrap_or(run)].to_vec()));
            }
            segments.push(segment.clone());
        }
        // In front of the scan, between the scans, and in front of the end.
        if random.chance(30) {
            segments.push((0, RUNS[random.below(most)].to_vec()));
        }
        if random.chance(20) {
            let place = random.below(pieces.rest.len());
            let run = RUNS[random.below(most)];
            pieces.rest.splice(place..place, run.iter().copied());
        }
        // Larger than a segment.
        if random.chance(2) {
            segments.push((0, vec![*random.pick(&[0, 0x73, 0xff]); 100_000]));
        }
        pieces.segments = segments;
        let mut bytes = pieces.bytes();
        if random.chance(10) {
            damage(random, &mut bytes, &RUNS);
        }
        bytes
    });
    assert!(tally.prepared > 300 && tally.committed > 15, "the run says nothing");
}

// ---------------------------------------------------------------------------------------------
// Image resources and IPTC datasets

/// The values of datasets and resources: what looks like something else among them.
const BINARY: [&[u8]; 14] = [
    b"",
    b"\0",
    b"river",
    b"old",
    b"\xd8\xe9",
    b"\xff\xd8\xff\xe1",
    b"\xff\xd9",
    b"\x1c\x02\x19\x00\x05Delta",
    b"8BIM\x04\x04\0\0\0\0\0\x0a\x1c\x02\x19\x00\x05Delta",
    b"Photoshop 3.0\0",
    b"\x1b%G",
    b"\x1b%/I",
    "ø☃𝄞".as_bytes(),
    b"\xf0\x9f\x92",
];

/// Declared character sets: UTF-8, ISO 8859-1, another one beside ASCII, and one that changes ASCII.
const DECLARATIONS: [&[u8]; 5] = [b"\x1b%G", b"\x1b-A", b"\x1b.A", b"\x1b-B", b"\x1b(J"];

/// An IPTC block: mostly sound datasets, some with a header that is not.
fn block(random: &mut Random) -> Vec<u8> {
    let mut out = Vec::new();
    let wrong = random.below(3) == 0;
    for _ in 0..random.below(14) {
        let record = *random.pick(&[1, 2, 2, 2, 2, 3, 0, 8, 255]);
        let number = match random.below(3) {
            0 => random.next() as u8,
            _ => *random.pick(&[0, 5, 25, 25, 25, 80, 90, 120, 200]),
        };
        let value: Vec<u8> = match random.below(12) {
            0 => random.pick(&BINARY).repeat(1 + random.below(300)),
            1..=2 if record == 1 => random.pick(&DECLARATIONS).to_vec(),
            _ => random.pick(&BINARY).to_vec(),
        };
        let length = match wrong && random.chance(20) {
            true => *random.pick(&NUMBERS) as u16,
            false => value.len() as u16 & 0x7fff,
        };
        let start = match wrong && random.chance(10) {
            true => random.next() as u8,
            false => 0x1c,
        };
        let number = match record == 1 && DECLARATIONS.contains(&value.as_slice()) {
            true => 90,
            false => number,
        };
        out.extend_from_slice(&[start, record, number]);
        out.extend_from_slice(&length.to_be_bytes());
        out.extend_from_slice(&value);
    }
    if random.chance(20) {
        out.extend(vec![0; random.below(9)]);
    }
    out
}

/// An image resource.
fn resource(random: &mut Random, id: u16, data: &[u8], wrong: bool) -> Vec<u8> {
    let mut out = match wrong && random.chance(15) {
        true => random.pick(&[b"8BIL", b"8bim", b"\0\0\0\0", b"MeSa"]).to_vec(),
        false => b"8BIM".to_vec(),
    };
    out.extend_from_slice(&id.to_be_bytes());
    let name = b"a name".get(..random.below(7)).unwrap_or(b"");
    out.push(match wrong && random.chance(15) {
        true => random.next() as u8,
        false => name.len() as u8,
    });
    out.extend_from_slice(name);
    if (1 + name.len()) % 2 == 1 {
        out.push(0);
    }
    let size = match wrong && random.chance(20) {
        true => *random.pick(&NUMBERS),
        false => data.len() as u32,
    };
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(data);
    if data.len() % 2 == 1 && !(wrong && random.chance(30)) {
        out.push(*random.pick(&[0, 0, 0, b'8']));
    }
    out
}

fn resources(random: &mut Random, wrong: bool) -> Vec<u8> {
    let mut out = Vec::new();
    for _ in 0..1 + random.below(5) {
        let id = *random.pick(&[0x0404, 0x0404, 0x0425, 0x03ed, 0x040c, 0x0422, 0x0424, 0xffff]);
        let data = match id {
            0x0404 => block(random),
            0x0425 if random.chance(70) => vec![random.next() as u8; 16],
            _ => random.pick(&BINARY).to_vec(),
        };
        out.extend(resource(random, id, &data, wrong));
    }
    out
}

/// A block and several digests, some of which are its own, and mostly the last one.
fn digests(random: &mut Random) -> Vec<u8> {
    let datasets = block(random);
    let own = Md5::digest(&datasets).to_vec();
    let mut list = vec![resource(random, 0x0404, &datasets, false)];
    for _ in 0..1 + random.below(3) {
        let digest = match random.below(3) {
            0 => own.clone(),
            1 => vec![7; 16],
            _ => random.pick(&BINARY).to_vec(),
        };
        let at = random.below(list.len() + 1);
        list.insert(at, resource(random, 0x0425, &digest, false));
    }
    if random.chance(80) {
        list.push(resource(random, 0x0425, &own, false));
    }
    list.concat()
}

#[test]
fn damaged_image_resources() {
    let sound = contents(0xed, PHOTOSHOP);
    let photo = full();
    let (mut split, mut long, mut apart) = (0, 0, 0);
    let tally = Bench::new().run("image resources", 0x5eed_1002, 1800, |random| {
        let content = match random.below(4) {
            0 => {
                let mut content = random.pick(&sound).clone();
                damage(
                    random,
                    &mut content,
                    &[b"8BIM", b"8BIM\x04\x04\0\0\0\0\0\0", b"\x1c\x02"],
                );
                content
            }
            1 => resources(random, true),
            2 => digests(random),
            _ => resources(random, false),
        };
        // Some lists do not fit one segment, or have no room for more than some bytes.
        let is_long = random.chance(12);
        let content = match is_long {
            false => content,
            true => {
                let end = *random.pick(&[65_519, 65_519, 2 * 65_519, 100_000]);
                let filler = (end - random.below(120)).saturating_sub(content.len() + 12);
                let filler = resource(random, 0x0bb7, &vec![7; filler], false);
                match random.chance(50) {
                    true => [content, filler].concat(),
                    false => [filler, content].concat(),
                }
            }
        };
        long += usize::from(is_long);
        // Some lists in several segments, as they are split, in another order, or with a part missing.
        let full = content.len().div_ceil(65_519);
        let mut parts: Vec<Vec<u8>> = content.chunks(65_519).map(<[u8]>::to_vec).collect();
        if full > 1 && random.chance(50) {
            parts = content
                .chunks(content.len().div_ceil(full + 1))
                .map(<[u8]>::to_vec)
                .collect();
        }
        if parts.is_empty() {
            parts.push(content);
        }
        while parts.len() < 70 && random.chance(35) {
            let last = parts.pop().unwrap_or_default();
            let (first, rest) = last.split_at(random.below(last.len() + 1));
            parts.extend([first.to_vec(), rest.to_vec()]);
        }
        match random.below(10) {
            0 => parts = random.shuffled(&parts),
            1 if parts.len() > 1 => {
                parts.pop();
            }
            _ => {}
        }
        let is_split = parts.len() > 1;
        // Some photos have several lists, with the digest in any of them.
        let mut starts = Vec::new();
        while starts.len() < 3 && random.chance(25) {
            starts.push(parts.len());
            let (datasets, binary, wrong) = (block(random), *random.pick(&BINARY), random.chance(20));
            let list = match random.below(4) {
                0 => resources(random, false),
                1 => resource(random, 0x0425, &[7; 16], false),
                2 => resource(random, 0x0404, &datasets, false),
                _ => resource(random, 0x0bb7, binary, wrong),
            };
            parts.push(list);
        }
        if random.chance(30) {
            // The list with the block is not the first.
            parts.rotate_right(starts.len());
            starts = (1..=starts.len()).collect();
        }
        apart += usize::from(!starts.is_empty());
        let mut pieces = photo.clone().with(0xed, PHOTOSHOP, &parts);
        for start in starts.into_iter().rev() {
            let is_part = |(marker, contents): &(u8, Vec<u8>)| *marker == 0xed && contents.starts_with(PHOTOSHOP);
            let places = pieces.segments.iter().enumerate().filter(|(_, s)| is_part(s));
            let place = places.map(|(place, _)| place).nth(start);
            let packet = pieces
                .segments
                .iter()
                .position(|(_, contents)| contents.starts_with(XMP));
            let (Some(place), Some(packet)) = (place, packet) else {
                continue;
            };
            // The packet lies between two lists, or something else does.
            if random.chance(30) && packet > place {
                let packet = pieces.segments.remove(packet);
                pieces.segments.insert(place, packet);
                continue;
            }
            const APART: [(u8, &[u8]); 3] = [(0, b"\xff\x01"), (0xfe, b"a comment"), (0xed, b"Adobe_CM\0")];
            let (marker, contents) = *random.pick(&APART);
            pieces.segments.insert(place, (marker, contents.to_vec()));
        }
        // Bytes or another segment between the parts, in front of them or behind them.
        while is_split && random.chance(30) {
            let is_part = |(_, (marker, _)): &(usize, &(u8, Vec<u8>))| *marker == 0xed;
            let places = pieces.segments.iter().enumerate().filter(is_part);
            let places: Vec<usize> = places.map(|(place, _)| place + 1).collect();
            const BETWEEN: [(u8, &[u8]); 6] = [
                (0, b"\xff"),
                (0, b"\xff\x01"),
                (0, b"stray"),
                (0, b"stray\xff\xff"),
                (0xfe, b"a comment"),
                (0xed, b"Adobe_CM\0"),
            ];
            let (marker, contents) = *random.pick(&BETWEEN);
            let place = *random.pick(&places);
            pieces.segments.insert(place, (marker, contents.to_vec()));
        }
        split += usize::from(is_split);
        pieces.bytes()
    });
    assert!(tally.prepared > 100 && tally.not_decoded > 100, "the run says nothing");
    assert!(split > 200 && long > 50 && apart > 150, "{split} {long} {apart}");
    assert!(tally.cut > 10 && tally.apart > 20, "{} {}", tally.cut, tally.apart);
    assert!(tally.digests > 20, "{}", tally.digests);
}

#[test]
fn damaged_datasets() {
    let photo = full();
    let tally = Bench::new().run("datasets", 0x5eed_1003, 900, |random| {
        let mut datasets = block(random);
        if random.chance(30) {
            damage(
                random,
                &mut datasets,
                &[b"\x1c\x02\x19\x80\x04\0\0\0\x05", b"\x1c", b"\0"],
            );
        }
        let mut content = resource(random, 0x0404, &datasets, false);
        if random.chance(50) {
            let digest = vec![7; random.below(20)];
            content.extend(resource(random, 0x0425, &digest, false));
        }
        photo.clone().with(0xed, PHOTOSHOP, &[content]).bytes()
    });
    assert!(tally.prepared > 100 && tally.not_decoded > 100, "the run says nothing");
}

// ---------------------------------------------------------------------------------------------
// XMP packets

/// Pieces of markup that a packet may or must not hold.
const MARKUP: [&str; 44] = [
    "<!DOCTYPE x [<!ENTITY e 'river'>]>",
    "<!DOCTYPE x [<!ENTITY a 'aaaa'><!ENTITY b '&a;&a;&a;&a;'><!ENTITY c '&b;&b;&b;&b;'>]>",
    "<!ENTITY % p SYSTEM 'file:///etc/passwd'>",
    "&e;",
    "&c;&c;&c;",
    "&#0;",
    "&#x110000;",
    "&#99999999999999999999;",
    "&#xD;",
    "&lt;",
    "&",
    "<",
    ">",
    "</",
    "/>",
    "<a",
    "<a>",
    "</a>",
    "]]>",
    "<![CDATA[",
    "<![CDATA[a]]>",
    "<!--",
    "<!-- a -- b -->",
    "<!---->",
    "<?a?>",
    "<?xml version='1.0' encoding='UTF-16'?>",
    "<?xpacket end='w'?>",
    "<?xpacket begin='' encoding='latin1'?>",
    " xmlns:dc='urn:other'",
    " xmlns='http://www.w3.org/1999/02/22-rdf-syntax-ns#'",
    " xmlns:rdf=''",
    " xmlns:xml='urn:x'",
    " xmlns:xmlns='urn:x'",
    " rdf:parseType='Literal'",
    " rdf:parseType='Resource'",
    " rdf:resource='urn:x'",
    " rdf:value='x'",
    " xml:lang='x-default'",
    " xml:lang='x-default' xml:lang='x-default'",
    "<rdf:li xml:lang='x-default'>a</rdf:li>",
    "<dc:subject><rdf:Bag><rdf:li>river</rdf:li></rdf:Bag></dc:subject>",
    "<dc:Subject>river</dc:Subject>",
    "<rdf:Description rdf:about=''/>",
    "\u{feff}",
];

/// Damage that keeps the text a text: markup put in, taken out, doubled and moved.
fn damage_markup(random: &mut Random, text: &str) -> String {
    let mut out = text.to_string();
    for _ in 0..1 + random.below(3) {
        let places: Vec<usize> = out
            .char_indices()
            .filter(|(_, c)| matches!(c, '<' | '>' | ' ' | '=' | '\'' | '"' | '/' | ':'))
            .flat_map(|(at, c)| [at, at + c.len_utf8()])
            .collect();
        if places.is_empty() {
            return out;
        }
        let (a, b) = (*random.pick(&places), *random.pick(&places));
        let (from, to) = (a.min(b), a.max(b));
        let piece = out[from..to].to_string();
        match random.below(6) {
            0 | 1 => out.insert_str(from, random.pick(&MARKUP)),
            2 => {
                let end = out.ceil_char_boundary(to.min(from + 40));
                out.replace_range(from..end, "");
                if piece.is_empty() {
                    out.insert_str(from, random.pick(&MARKUP));
                }
            }
            3 => out.insert_str(to, &piece),
            4 => out.insert_str(a, &piece),
            _ => {
                let many = 1 + random.below(120);
                out.insert_str(from, &random.pick(&MARKUP).repeat(many));
            }
        }
        // What does not fit a segment would be cut off.
        let end = out.floor_char_boundary(65_000);
        out.truncate(end);
    }
    out
}

/// A packet that is sound or nearly so and has much of something: levels, attributes, namespaces,
/// items, names.
fn much(random: &mut Random) -> String {
    let count = *random.pick(&[1, 3, 40, 96, 97, 98, 200, 499, 500, 501, 1200, 5000]);
    let name = "n".repeat(*random.pick(&[1, 20, 400, 499, 500, 501, 3000]));
    let inner = match random.below(9) {
        0 => format!(
            "{}{}",
            "<own:s rdf:parseType='Resource'>".repeat(count),
            "</own:s>".repeat(count)
        ),
        1 => format!(
            "<own:s{}/>",
            (0..count).map(|n| format!(" own:a{n}='{n}'")).collect::<String>()
        ),
        2 => format!(
            "<own:s{}/>",
            (0..count).map(|n| format!(" xmlns:p{n}='urn:{n}'")).collect::<String>()
        ),
        3 => format!(
            "<dc:subject><rdf:Bag>{}</rdf:Bag></dc:subject>",
            "<rdf:li>river</rdf:li>".repeat(count)
        ),
        4 => format!("<own:{name}>{count}</own:{name}>"),
        5 => "<rdf:Bag><rdf:li>".repeat(count) + &"</rdf:li></rdf:Bag>".repeat(count),
        6 => format!(
            "<dc:title><rdf:Alt>{}</rdf:Alt></dc:title>",
            "<rdf:li xml:lang='x-default'>a</rdf:li>".repeat(count)
        ),
        7 => "<?a?>x<!---->".repeat(count),
        _ => format!(
            "<dc:subject><rdf:Bag>{}</rdf:Bag></dc:subject>",
            "<rdf:li rdf:parseType='Resource'><rdf:value>river</rdf:value><own:q>1</own:q></rdf:li>".repeat(count)
        ),
    };
    let city = random.pick(&["", "<photoshop:City>Oslo</photoshop:City>"]);
    let packet = format!(
        "<?xpacket begin='\u{feff}' id='W5M0MpCehiHzreSzNTczkc9d'?><x:xmpmeta xmlns:x='adobe:ns:meta/'>\
         <rdf:RDF xmlns:rdf='http://www.w3.org/1999/02/22-rdf-syntax-ns#'><rdf:Description rdf:about='' \
         xmlns:dc='http://purl.org/dc/elements/1.1/' xmlns:photoshop='http://ns.adobe.com/photoshop/1.0/' \
         xmlns:own='http://example.com/own/'>{city}{inner}</rdf:Description></rdf:RDF></x:xmpmeta><?xpacket end='w'?>"
    );
    let end = packet.floor_char_boundary(65_400);
    packet[..end].to_string()
}

/// The packet in another encoding, or with a mark of one.
fn encoded(random: &mut Random, text: &str) -> Vec<u8> {
    let wide = |mark: u16, bytes: fn(u16) -> [u8; 2]| -> Vec<u8> {
        let units = std::iter::once(mark).chain(text.encode_utf16().take(30_000));
        units.flat_map(bytes).collect()
    };
    match random.below(7) {
        0 => wide(0xfeff, u16::to_be_bytes),
        1 => wide(0xfeff, u16::to_le_bytes),
        2 => text.encode_utf16().take(30_000).flat_map(u16::to_be_bytes).collect(),
        3 => text.chars().map(|c| c as u32 as u8).collect(),
        4 => [b"\xef\xbb\xbf", text.as_bytes()].concat(),
        5 => [text.as_bytes(), &vec![0; random.below(50)]].concat(),
        _ => text.as_bytes().iter().map(|b| b ^ 0x80).collect(),
    }
}

#[test]
fn damaged_packets() {
    let sound = contents(0xe1, XMP);
    let texts: Vec<String> = sound
        .iter()
        .filter_map(|packet| String::from_utf8(packet.clone()).ok())
        .collect();
    let photo = full();
    let tally = Bench::new().run("XMP packets", 0x5eed_1004, 1500, |random| {
        let content = match random.below(10) {
            0 => {
                let mut content = random.pick(&sound).clone();
                damage(random, &mut content, &[b"\0", b"\xff", b"\xc3\x28", b"<", b"&"]);
                content
            }
            1 => {
                let text = random.pick(&texts).clone();
                encoded(random, &text)
            }
            2 | 3 => much(random).into_bytes(),
            4 => {
                let text = much(random);
                damage_markup(random, &text).into_bytes()
            }
            _ => {
                let text = random.pick(&texts).clone();
                damage_markup(random, &text).into_bytes()
            }
        };
        photo.clone().with(0xe1, XMP, &[content]).bytes()
    });
    assert!(tally.prepared > 100 && tally.not_decoded > 100, "the run says nothing");
}

// ---------------------------------------------------------------------------------------------
// Extended XMP

#[test]
fn damaged_extended_parts() {
    let photo = full();
    let texts: Vec<String> = contents(0xe1, XMP)
        .into_iter()
        .filter_map(|packet| String::from_utf8(packet).ok())
        .collect();
    let tally = Bench::new().run("extended XMP", 0x5eed_1005, 700, |random| {
        // The part: anything from a sound one of other properties to a damaged one.
        let part = match random.below(4) {
            0 => {
                let text = random.pick(&texts).clone();
                damage_markup(random, &text)
            }
            1 => much(random),
            _ => format!(
                "<x:xmpmeta xmlns:x='adobe:ns:meta/'><rdf:RDF xmlns:rdf='http://www.w3.org/1999/02/22-rdf-syntax-ns#'>\
                 <rdf:Description rdf:about='' xmlns:own='http://example.com/own/'><own:long>{}</own:long>\
                 </rdf:Description></rdf:RDF></x:xmpmeta>",
                "x".repeat(random.below(3000))
            ),
        };
        let size = 1 + random.below(part.len().min(4000));
        let size = size.max(part.len() / 400);
        let (name, mut segments) = synth::extended_xmp(&part, size).expect("extended XMP");
        for segment in &mut segments {
            // What is behind the marker, the length and the identifier.
            segment.drain(..4 + EXTENDED.len());
        }
        let one = random.below(segments.len());
        match random.below(10) {
            0 => segments = random.shuffled(&segments),
            1 => {
                let again = segments[one].clone();
                segments.insert(one, again);
            }
            2 => {
                segments.remove(one);
            }
            // The name, the length, the place, or the part.
            3 => {
                let at = random.below(segments[one].len());
                segments[one][at] ^= 1 << random.below(8);
            }
            4 => {
                let number = random.pick(&NUMBERS).to_be_bytes();
                let at = *random.pick(&[32, 36]);
                segments[one].splice(at..at + 4, number);
            }
            5 => damage(random, &mut segments[one], &[b"\0", b"\xff"]),
            6 => {
                let number = random.pick(&NUMBERS).to_be_bytes();
                for segment in &mut segments {
                    segment.splice(32..36, number);
                }
            }
            _ => {}
        }
        let named = match random.below(8) {
            0 => String::new(),
            1 => name.to_ascii_lowercase(),
            2 => "0".repeat(32),
            _ => name,
        };
        let packet = profiles::continued(&named);
        let packet = packet.get(4 + XMP.len()..).unwrap_or(&[]).to_vec();
        let pieces = photo.clone().with(0xe1, EXTENDED, &segments);
        pieces.with(0xe1, XMP, &[packet]).bytes()
    });
    assert!(tally.prepared > 50 && tally.not_decoded > 100, "the run says nothing");
}

// ---------------------------------------------------------------------------------------------
// TIFF directories

/// A block of directories that lead to each other, to themselves, and outside.
fn directories(random: &mut Random) -> Vec<u8> {
    let little = random.chance(50);
    let two = |n: u16| if little { n.to_le_bytes() } else { n.to_be_bytes() };
    let four = |n: u32| if little { n.to_le_bytes() } else { n.to_be_bytes() };
    let count = 1 + random.below(10);
    let size = 8 + random.below(60) * random.below(60);
    let mut out = vec![0; size];
    for byte in &mut out {
        if random.chance(30) {
            *byte = random.next() as u8;
        }
    }
    let places: Vec<usize> = (0..count).map(|_| 8 + random.below(size)).collect();
    let offset = |random: &mut Random| -> u32 {
        match random.below(8) {
            0 => *random.pick(&NUMBERS),
            1 => random.below(size + 20) as u32,
            2 => 0,
            _ => *random.pick(&places) as u32,
        }
    };
    let put = |out: &mut Vec<u8>, at: usize, bytes: &[u8]| {
        for (place, byte) in out.iter_mut().skip(at).zip(bytes) {
            *place = *byte;
        }
    };
    put(&mut out, 0, if little { b"II*\0" } else { b"MM\0*" });
    let first = places[0] as u32;
    put(&mut out, 4, &four(first));
    for place in &places {
        let entries = match random.below(10) {
            0 => *random.pick(&NUMBERS) as u16,
            _ => random.below(12) as u16,
        };
        put(&mut out, *place, &two(entries));
        for entry in 0..usize::from(entries).min(size / 12) {
            let at = place + 2 + 12 * entry;
            let tag = match random.below(3) {
                0 => *random.pick(&[0x8769, 0x8825, 0xa005]),
                1 => *random.pick(&[
                    0x0100, 0x010e, 0x0112, 0x013b, 0x0201, 0x0202, 0x8298, 0x927c, 0x9286, 0x9c9b, 0xa302, 2, 4, 7, 27,
                ]),
                _ => random.next() as u16,
            };
            let kind = random.below(15) as u16;
            let items = match random.below(3) {
                0 => *random.pick(&NUMBERS),
                _ => random.below(40) as u32,
            };
            let value = offset(random);
            put(&mut out, at, &[two(tag), two(kind)].concat());
            put(&mut out, at + 4, &[four(items), four(value)].concat());
        }
        let next = offset(random);
        put(&mut out, place + 2 + 12 * usize::from(entries), &four(next));
    }
    out
}

#[test]
fn damaged_directories() {
    let sound = contents(0xe1, EXIF);
    let photo = full();
    let tally = Bench::new().run("TIFF directories", 0x5eed_1006, 1500, |random| {
        let mut blocks = Vec::new();
        for _ in 0..*random.pick(&[1, 1, 1, 1, 2, 10]) {
            blocks.push(match random.below(3) {
                0 => {
                    let mut block = random.pick(&sound).clone();
                    damage(random, &mut block, &[b"\0", b"\xff", b"II*\0", b"MM\0*"]);
                    block
                }
                _ => directories(random),
            });
        }
        photo.clone().with(0xe1, EXIF, &blocks).bytes()
    });
    assert!(tally.prepared > 100 && tally.not_decoded > 100, "the run says nothing");
}

// ---------------------------------------------------------------------------------------------
// The index of further images, and what is behind the image

#[test]
fn damaged_indexes() {
    let spec = profiles::spec_with(vec![common::xmp(&["river"]), common::iptc(&["river"])], vec![]);
    let further = [profiles::preview(2), profiles::preview(3), profiles::preview(4)];
    let sound: Vec<Vec<u8>> = [true, false]
        .into_iter()
        .map(|little| synth::multi_picture(&spec, 2, &further, little).expect("a photo with more"))
        .collect();
    let tally = Bench::new().run("MPF and trailers", 0x5eed_1007, 900, |random| {
        let photo = random.pick(&sound).clone();
        let mut pieces = Pieces::of(&photo).expect("a photo that can be taken apart");
        for (marker, contents) in &mut pieces.segments {
            if *marker == 0xe2 && contents.starts_with(MPF) && random.chance(60) {
                let mut index = contents[MPF.len()..].to_vec();
                damage(
                    random,
                    &mut index,
                    &[b"II*\0", b"MM\0*", b"\0\0", b"\x01\xb0", b"\xb0\x02"],
                );
                *contents = [MPF, index.as_slice()].concat();
            }
        }
        match random.below(5) {
            0 => {
                let many = random.below(30);
                for _ in 0..many {
                    let image = profiles::preview(2);
                    pieces.rest.extend(image);
                }
            }
            1 => {
                let samsung = profiles::samsung_trailer();
                pieces.rest.extend(samsung);
                if random.chance(60) {
                    let end = pieces.rest.len();
                    let at = end - 1 - random.below(90);
                    pieces.rest[at] = random.next() as u8;
                }
            }
            2 => {
                let end = pieces.rest.len();
                let mut tail = pieces.rest.split_off(end - random.below(end / 2));
                damage(random, &mut tail, &[b"\xff\xd9", b"\xff\xd8\xff", b"SEFT", b"SEFH"]);
                pieces.rest.extend(tail);
            }
            _ => {}
        }
        pieces.bytes()
    });
    assert!(tally.prepared > 50, "the run says nothing");
}

// ---------------------------------------------------------------------------------------------
// As much as is accepted

/// Photos near the bounds, which can be edited: everything that the app does with one is short.
///
/// What is judged is the work of the threads of a use, not the wall-clock time: a bound of wall-clock time failed on a
/// host under heavy load (as in `heics_that_ask_for_much_are_used_in_a_short_time`). A use works on this thread, and a
/// write of its photo on a thread of its own (`photo 0`), whose work is taken at each step of its transaction, where
/// the engine's failure injection calls in. (Where the system does not give the work of a thread, `work` is the
/// wall-clock time, and the wait of this thread for the write holds the write's time.)
#[test]
fn the_largest_accepted_photos_are_used_in_a_short_time() {
    let items = |count: usize| -> String { (0..count).map(|n| format!("<rdf:li>k{n}</rdf:li>")).collect() };
    let packet = |properties: &str| {
        format!(
            "<x:xmpmeta xmlns:x='adobe:ns:meta/'><rdf:RDF xmlns:rdf='http://www.w3.org/1999/02/22-rdf-syntax-ns#'>\
             <rdf:Description rdf:about='' xmlns:dc='http://purl.org/dc/elements/1.1/' xmlns:own='http://example.com/own/'>\
             {properties}</rdf:Description></rdf:RDF></x:xmpmeta>"
        )
    };
    let subjects = |count: usize| packet(&format!("<dc:subject><rdf:Bag>{}</rdf:Bag></dc:subject>", items(count)));
    let keywords: Vec<u8> = (0..6000u32)
        .flat_map(|n| [&[0x1c, 2, 25, 0, 5][..], format!("{n:05}").as_bytes()].concat())
        .collect();
    let datasets = [0x1c, 2, 231, 0, 0].repeat(13_000);
    let iptc = |datasets: &[u8]| vec![synth::photoshop_resource(0x0404, datasets).unwrap()];
    // As large as it may be, where the code is optimised as in the app; otherwise a tenth of it, for
    // the time that this test takes.
    let tenth = if cfg!(debug_assertions) { 10 } else { 1 };
    let part = packet(&format!(
        "{}<own:long>{}</own:long>",
        "<own:a/>".repeat(90_000 / tenth),
        "x".repeat((15 << 20) / tenth)
    ));
    let (name, parts) = synth::extended_xmp(&part, 65_000).unwrap();
    let parts: Vec<Vec<u8>> = parts
        .iter()
        .map(|segment| segment[4 + EXTENDED.len()..].to_vec())
        .collect();
    let continued = profiles::continued(&name)[4 + XMP.len()..].to_vec();
    let mut crowded = full();
    for _ in 0..19_000 {
        crowded.segments.push((0xfe, Vec::new()));
    }
    let nested = packet(&format!(
        "{}{}",
        "<own:s rdf:parseType='Resource'>".repeat(96),
        "</own:s>".repeat(96)
    ));
    let cases = [
        ("a long list", full().with(0xe1, XMP, &[subjects(2700).into_bytes()])),
        ("many keywords", full().with(0xed, PHOTOSHOP, &iptc(&keywords))),
        ("many datasets", full().with(0xed, PHOTOSHOP, &iptc(&datasets))),
        ("many segments", crowded),
        ("a nested structure", full().with(0xe1, XMP, &[nested.into_bytes()])),
        (
            "a large extended part",
            full().with(0xe1, EXTENDED, &parts).with(0xe1, XMP, &[continued]),
        ),
    ];
    for (what, pieces) in cases {
        let mut bench = Bench::new();
        // The work of the thread of a write at its latest step.
        let written = std::sync::Arc::new(std::sync::Mutex::new(Duration::ZERO));
        let at_step = std::sync::Arc::clone(&written);
        bench.lab.engine.set_fault(Some(Box::new(move |_| {
            let name = std::thread::current().name().map(str::to_string);
            if cfg!(unix) && name.is_some_and(|name| name.starts_with("photo ")) {
                let mut latest = at_step.lock().expect("the work of a write");
                *latest = (*latest).max(work());
            }
            Ok(())
        })));
        let mut random = Random(0x5eed_1008);
        let bytes = pieces.bytes();
        let started = Instant::now();
        for _ in 0..4 {
            let start = work();
            bench.use_photo(&mut random, &bytes);
            let of_write = std::mem::take(&mut *written.lock().expect("the work of a write"));
            bench.tally.longest = bench.tally.longest.max(work() - start + of_write);
        }
        let t = &bench.tally;
        assert!(t.whole == 4 && t.prepared > 0, "{what}: {} {}", t.whole, t.prepared);
        assert!(t.longest < LONGEST, "{what}: {:?} of work", t.longest);
        report(&format!(
            "HOSTILE largest, {what}: {} KiB; {} edits planned, {} new files, {} writes; a photo and its edits took {} ms of work at most, all {} ms",
            bytes.len() / 1024,
            t.plans,
            t.prepared,
            t.writes,
            t.longest.as_millis(),
            started.elapsed().as_millis()
        ));
    }
}

// ---------------------------------------------------------------------------------------------
// Values

/// Values that look like something else: markup, the end of a packet, the header of a dataset, of
/// a resource or of a segment, and text that a program may take for a command.
const VALUES: [&str; 26] = [
    "</rdf:li><rdf:li>x",
    "<?xpacket end='w'?>",
    "]]>",
    "<![CDATA[a]]>",
    "<!--",
    "--> <!--",
    "&amp;",
    "&#0;&#x41;",
    "&undefined;",
    "'\" xmlns:dc=\"urn:a",
    "<!DOCTYPE a [<!ENTITY e 'x'>]>",
    "http://ns.adobe.com/xap/1.0/",
    "http://ns.adobe.com/xmp/extension/",
    "Photoshop 3.0",
    "8BIM",
    "8BIM\u{4}\u{4}",
    "\u{1c}\u{2}\u{19}\u{5}Delta",
    "\u{1b}%G",
    "Exif",
    "II*",
    "ÿØÿá",
    "ÿÙ",
    "\u{feff}river",
    "-execute",
    "{ready1}",
    "%d%f_c.%e",
];

#[test]
fn values_that_look_like_structure_come_back_as_values_and_change_no_structure() {
    if !common::writes_here("HOSTILE") {
        return;
    }
    let mut lab = Lab::with_backend(Box::new(NativeBackend));
    let tag = |tag: &plan::PhysicalTag| match tag.container {
        jpeg::Container::Xmp => format!("XMP:{}", tag.id()),
        _ => tag.id().to_string(),
    };
    let texts = plan::PHYSICAL_TAGS.iter().filter(|tag| tag.name != "Rating");
    let fields: Vec<(FieldDefinition, &plan::PhysicalTag)> = texts
        .map(|physical| (field(&tag(physical), &tag(physical)), physical))
        .collect();
    lab.engine
        .set_fields(fields.iter().map(|(field, _)| field.clone()).collect());
    let sources = [
        ("plain", full().with(0xe1, XMP, &[]).with(0xed, PHOTOSHOP, &[])),
        ("both", full()),
        (
            "attributes",
            full().with(
                0xe1,
                XMP,
                &[synth::xmp_packet(&["river"])
                    .replace(
                        "rdf:about=''",
                        "rdf:about='' xmlns:photoshop='http://ns.adobe.com/photoshop/1.0/' photoshop:City='a' photoshop:Headline=\"b\"",
                    )
                    .into_bytes()],
            ),
        ),
    ];
    let (mut written, mut refused) = (0, 0);
    for (name, source) in &sources {
        for (n, value) in VALUES.iter().enumerate() {
            let bytes = source.bytes();
            let path = lab.photos().join(format!("{name}-{n}.jpg"));
            std::fs::write(&path, &bytes).unwrap();
            let before = native::read(&bytes).unwrap();
            // All fields at once: values next to each other, and one new file.
            let mut held = Vec::new();
            for (field, physical) in &fields {
                if physical.max_bytes.is_some_and(|most| value.len() > most) {
                    continue;
                }
                let staged = lab.stage_field(&path, &field.id, value);
                match staged.staged.len() {
                    1 => held.push(field.clone()),
                    _ => {
                        // What a container cannot hold is refused with words, when it is entered.
                        assert!(!staged.not_staged.is_empty());
                        refused += 1;
                    }
                }
            }
            for (path, outcome) in lab.write().files {
                assert!(
                    matches!(outcome, FileOutcome::Committed { .. }),
                    "{path:?} {value:?}: {outcome:?}"
                );
            }
            let now = std::fs::read(&path).unwrap();
            let view = lab.engine.view(&path).unwrap();
            for field in &held {
                // A semicolon is what stands between the items of a list when it is typed.
                let items = value.split(';').map(str::trim).filter(|item| !item.is_empty());
                let expected = match field.kind() {
                    TagKind::List => FieldValue::List(items.map(str::to_string).collect()),
                    TagKind::Text => FieldValue::Text(value.to_string()),
                };
                assert_eq!(view.field(&field.id).unwrap().value, expected, "{name} {}", field.id);
                written += 1;
            }
            // The structure is the one that the photo would have with any other value.
            let after = native::read(&now).unwrap();
            let structure = jpeg::inspect(&now);
            assert_eq!(structure.refusal(), None, "{name} {value:?}");
            for class in [SegmentClass::Xmp, SegmentClass::PhotoshopIrb] {
                let count = structure.segments.iter().filter(|s| s.class == class).count();
                assert!(count <= 1, "{name} {value:?}");
            }
            let is_mark = |o: &TagOccurrence| o.tag.name == NOT_DECODED;
            assert!(!after.occurrences.iter().any(is_mark), "{name} {value:?}");
            // Nothing is there but what was there, the fields, and what goes with a new block or packet.
            let is_new = |o: &&TagOccurrence| {
                let known = before.all(&o.tag).next().is_some();
                let is_field = held.iter().any(|f| f.id.ends_with(&o.tag.to_string()));
                let goes_with = ["XMPToolkit", "CodedCharacterSet", "CurrentIPTCDigest", "IPTCDigest"];
                let versions = ["EnvelopeRecordVersion", "ApplicationRecordVersion"];
                !(known
                    || is_field
                    || goes_with.contains(&o.tag.name.as_str())
                    || versions.contains(&o.tag.name.as_str()))
            };
            let new: Vec<String> = after
                .occurrences
                .iter()
                .filter(is_new)
                .map(|o| o.tag.to_string())
                .collect();
            assert!(new.is_empty(), "{name} {value:?}: {new:?}");
            assert_eq!(
                without(&bytes, &[SegmentClass::Xmp, SegmentClass::PhotoshopIrb]),
                without(&now, &[SegmentClass::Xmp, SegmentClass::PhotoshopIrb])
            );
        }
    }
    report(&format!(
        "HOSTILE values: {written} values that look like structure came back as values, {refused} were refused when they were entered"
    ));
    assert!(written > 900, "{written}");
}

/// The same the other way round: what a photo holds already is read as the value that it is.
#[test]
fn stored_values_that_look_like_structure_are_read_as_values() {
    for value in VALUES {
        let mut datasets = b"\x1c\x02\x00\x00\x02\x00\x04".to_vec();
        for number in [25u8, 25, 90] {
            datasets.extend_from_slice(&[0x1c, 2, number]);
            datasets.extend_from_slice(&(value.len() as u16).to_be_bytes());
            datasets.extend_from_slice(value.as_bytes());
        }
        let resource = synth::photoshop_resource(0x0404, &datasets).unwrap();
        let mut pieces = full().with(0xed, PHOTOSHOP, &[resource]);
        // A comment and a segment of another kind that start as a container does.
        for (marker, start) in [(0xfe, XMP), (0xfe, PHOTOSHOP), (0xee, EXIF)] {
            let contents = [start, value.as_bytes(), b"\xff\xe1\x00\x10\xff\xd9"].concat();
            pieces.segments.insert(1, (marker, contents));
        }
        let allowed = value.chars().all(|c| c >= ' ' || matches!(c, '\t' | '\n' | '\r'));
        if allowed {
            let packet = synth::xmp_packet(&[value, value]).into_bytes();
            pieces = pieces.with(0xe1, XMP, &[packet]);
        }
        let read = native::read(&pieces.bytes()).unwrap();
        let of = |group: &str, name: &str| -> Vec<MetadataValue> {
            let tag = TagId::new(group, name);
            read.all(&tag).map(|o| o.value.clone()).collect()
        };
        let twice = MetadataValue::OrderedList(vec![value.to_string(); 2]);
        assert_eq!(of("IPTC", "Keywords"), std::slice::from_ref(&twice), "{value:?}");
        assert_eq!(
            of("IPTC", "City"),
            [MetadataValue::Scalar(value.to_string())],
            "{value:?}"
        );
        if allowed {
            assert_eq!(of("XMP-dc", "Subject"), [twice], "{value:?}");
        }
        assert!(!read.occurrences.iter().any(|o| o.tag.name == NOT_DECODED), "{value:?}");
    }
}

// ---------------------------------------------------------------------------------------------
// PNG

/// Every PNG profile, those that cannot be edited among them.
fn pngs() -> Vec<Vec<u8>> {
    let mut photos: Vec<Vec<u8>> = png::all().into_iter().map(|profile| profile.bytes).collect();
    photos.extend(png::unverifiable().into_iter().map(|(_, bytes, _)| bytes));
    photos.extend(png::unverifiable_iptc().into_iter().map(|(_, bytes, _)| bytes));
    photos
}

#[test]
fn damaged_pngs() {
    let photos = pngs();
    let tally = Bench::for_a("hostile.png").run("PNG files", 0x5eed_2001, 900, |random| {
        let photo = random.pick(&photos).clone();
        let (mut chunks, mut rest) = png::taken_apart(&photo);
        match random.below(10) {
            // The bytes of the file, whatever they are.
            0 | 1 => {
                let mut bytes = photo;
                damage(
                    random,
                    &mut bytes,
                    &[b"IDAT", b"IEND", b"iTXt", b"\0\0\0\0", b"\x89PNG"],
                );
                return bytes;
            }
            // Chunks with the right checksum: the data of one, a type, the order, one more or less.
            2..=5 => {
                let at = random.below(chunks.len());
                damage(
                    random,
                    &mut chunks[at].1,
                    &[b"\0", b"XML:com.adobe.xmp\0", b"\xff", b"\n"],
                );
            }
            6 => {
                let at = random.below(chunks.len());
                chunks[at].0 = *random.pick(&[
                    *b"IDAT", *b"iTXt", *b"zTXt", *b"tEXt", *b"eXIf", *b"IEND", *b"iDOT", *b"a\0b!",
                ]);
            }
            7 => chunks = random.shuffled(&chunks),
            8 => {
                let (from, to) = (random.below(chunks.len()), random.below(chunks.len()));
                let copy = chunks[from].clone();
                match random.chance(50) {
                    true => chunks.insert(to, copy),
                    false => {
                        chunks.remove(to);
                    }
                }
            }
            _ => rest.extend_from_slice(&png::put_together(&chunks, b"more")),
        }
        png::put_together(&chunks, &rest)
    });
    assert!(tally.prepared > 100 && tally.not_decoded > 20, "the run says nothing");
}

#[test]
fn damaged_packets_in_pngs() {
    let sound = contents(0xe1, XMP);
    let texts: Vec<String> = sound
        .iter()
        .filter_map(|packet| String::from_utf8(packet.clone()).ok())
        .collect();
    let tally = Bench::for_a("hostile.png").run("XMP packets in PNGs", 0x5eed_2002, 900, |random| {
        let content = match random.below(6) {
            0 => {
                let mut content = random.pick(&sound).clone();
                damage(random, &mut content, &[b"\0", b"\xff", b"\xc3\x28", b"<", b"&"]);
                content
            }
            1 => much(random).into_bytes(),
            2 => {
                let text = random.pick(&texts).clone();
                encoded(random, &text)
            }
            _ => {
                let text = random.pick(&texts).clone();
                damage_markup(random, &text).into_bytes()
            }
        };
        let packet = png::packet_in_form(random.below(7), &content);
        let mut chunks = vec![png::iptc(&["river", "old"]), packet];
        if random.chance(30) {
            chunks.reverse();
        }
        match random.chance(20) {
            true => png::photo_behind(chunks),
            false => png::photo(chunks),
        }
    });
    assert!(tally.prepared > 100 && tally.not_decoded > 100, "the run says nothing");
}

#[test]
fn damaged_profiles_in_pngs() {
    let tally = Bench::for_a("hostile.png").run("IPTC profiles in PNGs", 0x5eed_2003, 900, |random| {
        let mut datasets = block(random);
        if random.chance(25) {
            damage(
                random,
                &mut datasets,
                &[b"\x1c\x02\x19\x80\x04\0\0\0\x05", b"\x1c", b"\0"],
            );
        }
        let mut list = resource(random, 0x0404, &datasets, false);
        if random.chance(40) {
            list.extend(resource(random, 0x0425, &[7; 16], false));
        }
        if random.chance(15) {
            damage(random, &mut list, &[b"8BIM", b"\x04\x04", b"\0"]);
        }
        let is_bare = random.chance(40);
        let content = if is_bare { &datasets } else { &list };
        let mut profile = synth::png_raw_profile(random.pick(&["iptc", "IPTC profile", "", "8bim"]), content);
        if random.chance(20) {
            damage(random, &mut profile, &[b"\n", b" ", b"0", b"f", b"G", b"\0"]);
        }
        let keyword = *random.pick(&["Raw profile type iptc", "Raw profile type 8bim"]);
        let mut chunks = vec![match random.chance(50) {
            true => png::text(keyword, &profile),
            false => png::compressed(keyword, &profile),
        }];
        // The same block, or another one, in the other profile.
        if random.chance(25) {
            let other = if random.chance(60) { datasets } else { block(random) };
            chunks.push(png::profile_chunk(random.pick(&["iptc", "8bim"]), &other));
        }
        if random.chance(60) {
            chunks.push(png::xmp(&["river", "old"]));
        }
        png::photo(chunks)
    });
    assert!(tally.prepared > 100 && tally.not_decoded > 50, "the run says nothing");
}

/// What a new list costs the editor grows with the product of the old and the new values, and a packet here
/// is not as small as a segment of a JPEG: an edit of more than 5,000 values is refused, and up to them it
/// takes a short time, also where every value is another one.
#[test]
fn a_list_of_too_many_values_in_a_png_is_refused() {
    if !common::writes_here("HOSTILE") {
        return;
    }
    let lab = Lab::with_backend(Box::new(NativeBackend)).with_xmp_keywords();
    let words = |prefix: char, count: usize| -> Vec<String> { (0..count).map(|n| format!("{prefix}{n:05}")).collect() };
    let photo = |count: usize| {
        let old = words('a', count);
        let old: Vec<&str> = old.iter().map(String::as_str).collect();
        let path = lab.photos().join(format!("{count}.png"));
        std::fs::write(&path, png::photo(vec![png::xmp(&old)])).expect("the photo is written");
        path
    };
    let write = |path: &Path, entry: &str| {
        assert_eq!(lab.stage(path, entry).staged.len(), 1);
        let started = Instant::now();
        let outcome = lab.write().files.remove(0).1;
        assert!(started.elapsed() < LONGEST, "{:?}", started.elapsed());
        outcome
    };
    let (most, over) = (photo(5000), photo(5001));
    let others = words('b', 5000).join("; ");
    assert!(matches!(write(&most, &others), FileOutcome::Committed { .. }));
    assert_eq!(lab.keywords(&most), format!("{others};"));
    let refused = |outcome: FileOutcome| match outcome {
        FileOutcome::Refused(refusal) => refusal.message,
        other => unreachable!("{other:?}"),
    };
    let said = "holds more than 5000 values, or would hold them";
    assert!(refused(write(&over, "one")).contains(said));
    let pending = lab.engine.pending().expect("the staged edits");
    let ids: Vec<String> = pending.into_iter().map(|operation| operation.id).collect();
    lab.engine.discard(&ids).expect("the edit is discarded");
    assert!(refused(write(&most, "+++one more")).contains(said));
}

/// Little data that inflates to much, and much of everything, is used in a short time and within the bounds.
#[test]
fn pngs_that_ask_for_much_are_used_in_a_short_time() {
    let zeros = vec![0u8; 64 * 1024 * 1024];
    let much = |keyword: &str| png::compressed(keyword, &zeros);
    let digits = synth::png_raw_profile("iptc", &vec![0x1c; 5 * 1024 * 1024]);
    let texts = vec![png::text("Comment", b"x"); 50_000];
    let mixed = vec![png::profile_chunk("exif", b"neither"); 5_000];
    let packets = vec![png::xmp(&["a"]); 3_000];
    let international = synth::png_international_text_chunk("XML:com.adobe.xmp", ("", ""), &zeros, true).unwrap();
    let mut random = Random(7);
    for (what, chunks) in [
        ("a packet", vec![international]),
        ("a packet in a profile", vec![much("Raw profile type xmp")]),
        ("a profile", vec![much("Raw profile type iptc")]),
        (
            "a profile of digits",
            vec![png::compressed("Raw profile type iptc", &digits)],
        ),
        ("an EXIF profile", vec![much("Raw profile type exif")]),
        ("a text", vec![much("Comment"); 20]),
        ("texts", texts),
        ("profiles of either kind", mixed),
        ("packets", packets),
    ] {
        let mut bench = Bench::for_a("hostile.png");
        let bytes = png::photo(chunks);
        let started = Instant::now();
        for _ in 0..3 {
            bench.use_photo(&mut random, &bytes);
        }
        let taken = started.elapsed();
        assert!(taken < LONGEST * 3, "{what}: {taken:?}");
        report(&format!(
            "HOSTILE PNG that asks for much, {what}: {} ms",
            taken.as_millis() / 3
        ));
    }
}

// ---------------------------------------------------------------------------------------------
// HEIC

/// Every HEIC profile, those that cannot be edited among them.
fn heics() -> Vec<Vec<u8>> {
    let mut photos: Vec<Vec<u8>> = heic::all().into_iter().map(|profile| profile.bytes).collect();
    photos.extend(heic::unverifiable().into_iter().map(|(_, bytes, _)| bytes));
    photos.extend(heic::unverifiable_xmp().into_iter().map(|(_, bytes, _)| bytes));
    photos
}

/// Puts a number into a file without changing its length.
fn overwrite(random: &mut Random, bytes: &mut [u8], from: usize, to: usize) {
    let at = from + random.below(to.saturating_sub(from));
    let number = match random.below(4) {
        // A place in the file, or near its end.
        0 => random.below(bytes.len() + 2) as u32,
        1 => random.below(20) as u32,
        2 => bytes.len() as u32 - random.below(20) as u32,
        _ => *random.pick(&NUMBERS),
    };
    let width = *random.pick(&[1, 2, 4, 4]);
    let number = &number.to_be_bytes()[4 - width..];
    for (place, byte) in bytes[..to].iter_mut().skip(at).zip(number) {
        *place = *byte;
    }
}

#[test]
fn damaged_heics() {
    let photos = heics();
    let tally = Bench::for_a("hostile.heic").run("HEIC files", 0x5eed_3001, 900, |random| {
        let photo = match random.chance(40) {
            true => heic::random(random).bytes(),
            false => random.pick(&photos).clone(),
        };
        let mut bytes = photo;
        let top = heic::boxes_of(&bytes, 0, bytes.len());
        match random.below(8) {
            // The bytes of the file, whatever they are.
            0 => {
                let tokens: [&[u8]; 6] = [b"mdat", b"meta", b"iloc", b"\0\0\0\0", b"\0\0\0\x08free", b"moov"];
                damage(random, &mut bytes, &tokens);
            }
            // Whole boxes: another order, one more or less.
            1 => {
                let mut parts: Vec<Vec<u8>> = top.iter().map(|part| bytes[part.1..part.3].to_vec()).collect();
                match random.below(3) {
                    0 => parts = random.shuffled(&parts),
                    1 => {
                        let copy = random.pick(&parts).clone();
                        parts.insert(random.below(parts.len() + 1), copy);
                    }
                    _ => {
                        parts.remove(random.below(parts.len()));
                    }
                }
                bytes = parts.concat();
            }
            // Numbers in the tables and in a film, with every box as long as it was.
            _ => {
                let tables = top.iter().filter(|part| matches!(&part.0, b"meta" | b"moov"));
                let tables: Vec<heic::Box4> = tables.copied().collect();
                for _ in 0..1 + random.below(3) {
                    let Some(table) = tables.get(random.below(tables.len())).copied() else {
                        break;
                    };
                    // One of the tables inside, or any place.
                    let inside = heic::boxes_of(&bytes, table.2 + 4, table.3);
                    let (from, to) = match inside.get(random.below(inside.len() + 1)) {
                        Some(part) => (part.2, part.3),
                        None => (table.2, table.3),
                    };
                    overwrite(random, &mut bytes, from, to);
                }
            }
        }
        bytes
    });
    assert!(tally.prepared > 100 && tally.not_decoded > 20, "the run says nothing");
}

/// Layouts with data that shares bytes, with the same number for two things, and with places that are nearly right.
#[test]
fn heics_whose_tables_are_wrong() {
    let tally = Bench::for_a("hostile.heic").run("HEIC tables", 0x5eed_3002, 900, |random| {
        let mut layout = heic::random(random);
        match random.below(6) {
            0 => {
                // An item with the number of another, or of nothing.
                let at = random.below(layout.items.len());
                layout.items[at].id = *random.pick(&[0, 1, 2, 10, 65_535, 70_000]);
            }
            1 => {
                let at = random.below(layout.items.len());
                layout.items[at].method = *random.pick(&[0, 1, 2, 3, 0x10]);
            }
            2 => layout.primary = random.below(12) as u32,
            3 => {
                let kinds: [&'static [u8; 4]; 5] = [b"cdsc", b"dimg", b"thmb", b"auxl", b"iloc"];
                let ids: Vec<u32> = layout.items.iter().map(|item| item.id).collect();
                for _ in 0..1 + random.below(4) {
                    let from = *random.pick(&ids);
                    let to = random.shuffled(&ids);
                    layout.references.push((*random.pick(&kinds), from, to));
                }
            }
            4 => {
                let at = random.below(layout.items.len());
                let item = &mut layout.items[at];
                item.kind = *random.pick(&[*b"mime", *b"Exif", *b"tmap", *b"hvc1", *b"grid", *b"abcd"]);
                item.mime = random.pick(&["application/rdf+xml", "", "application/json"]);
                item.coding = *random.pick(&[None, Some(""), Some("deflate"), Some("gzip")]);
                item.protection = random.below(2) as u16;
            }
            _ => {
                let at = random.below(layout.items.len());
                layout.items[at].data = random.pick(&[None, Some(vec![]), Some(vec![0; 9])]).clone();
            }
        }
        let mut bytes = layout.bytes();
        // The places of two items, nearly the same.
        if random.chance(60)
            && let Some(iloc) = bytes.windows(4).position(|window| window == b"iloc")
        {
            let length = u32::from_be_bytes(bytes[iloc - 4..iloc].try_into().unwrap()) as usize;
            for _ in 0..1 + random.below(2) {
                // Behind the sizes and the count; a table without an entry has none.
                let Some(room) = length.checked_sub(20) else { break };
                let at = iloc + 12 + random.below(room);
                let from = iloc + 12 + random.below(room);
                let copy: [u8; 4] = bytes[from..from + 4].try_into().unwrap();
                bytes[at..at + 4].copy_from_slice(&copy);
            }
        }
        bytes
    });
    assert!(tally.prepared > 100 && tally.not_decoded > 20, "the run says nothing");
}

#[test]
fn damaged_packets_in_heics() {
    let sound = contents(0xe1, XMP);
    let texts: Vec<String> = sound
        .iter()
        .filter_map(|packet| String::from_utf8(packet.clone()).ok())
        .collect();
    let tally = Bench::for_a("hostile.heic").run("XMP packets in HEICs", 0x5eed_3003, 900, |random| {
        let content = match random.below(6) {
            0 => {
                let mut content = random.pick(&sound).clone();
                damage(random, &mut content, &[b"\0", b"\xff", b"\xc3\x28", b"<", b"&"]);
                content
            }
            1 => much(random).into_bytes(),
            2 => {
                let text = random.pick(&texts).clone();
                encoded(random, &text)
            }
            _ => {
                let text = random.pick(&texts).clone();
                damage_markup(random, &text).into_bytes()
            }
        };
        let mut packet = heic::packet(3, &content);
        if random.chance(30) {
            let mut stored = heic::compressed(&content);
            if random.chance(20) {
                damage(random, &mut stored, &[b"\0", b"\x78\x9c"]);
            }
            packet = heic::Item {
                coding: Some("deflate"),
                ..heic::packet(3, &stored)
            };
        }
        let mut references: Vec<(&'static [u8; 4], u32, Vec<u32>)> = vec![(b"cdsc", 2, vec![1]), (b"cdsc", 3, vec![1])];
        if random.chance(5) {
            references.pop();
        }
        let mut layout = heic::Layout::simple(vec![heic::exif(2), packet], references);
        layout.order = random.shuffled(&[1, 2, 3]);
        layout.bytes()
    });
    assert!(tally.prepared > 100 && tally.not_decoded > 100, "the run says nothing");
}

/// As in a PNG: the time of a new list grows with the product of the old and the new values.
#[test]
fn a_list_of_too_many_values_in_a_heic_is_refused() {
    if !common::writes_here("HOSTILE") {
        return;
    }
    let lab = Lab::with_backend(Box::new(NativeBackend));
    let words = |prefix: char, count: usize| -> Vec<String> { (0..count).map(|n| format!("{prefix}{n:05}")).collect() };
    let photo = |count: usize| {
        let old = words('a', count);
        let old: Vec<&str> = old.iter().map(String::as_str).collect();
        let path = lab.photos().join(format!("{count}.heic"));
        std::fs::write(&path, heic::photo(Some(heic::xmp(2, &old)))).expect("the photo is written");
        path
    };
    let write = |path: &Path, entry: &str| {
        assert_eq!(lab.stage(path, entry).staged.len(), 1);
        let started = Instant::now();
        let outcome = lab.write().files.remove(0).1;
        assert!(started.elapsed() < LONGEST, "{:?}", started.elapsed());
        outcome
    };
    let (most, over) = (photo(5000), photo(5001));
    let others = words('b', 5000).join("; ");
    assert!(matches!(write(&most, &others), FileOutcome::Committed { .. }));
    assert_eq!(lab.keywords(&most), format!("{others};"));
    match write(&over, "one") {
        FileOutcome::Refused(refusal) => {
            let said = "holds more than 5000 values, or would hold them";
            assert!(refusal.message.contains(said), "{}", refusal.message);
        }
        other => unreachable!("{other:?}"),
    }
}

/// An item with so many properties, each the same.
fn with_properties(id: u32, count: usize) -> heic::Item {
    heic::Item {
        properties: vec![heic::extent(1, 1); count],
        ..heic::Item::new(id, b"abcd", b"x")
    }
}

/// The work of this thread so far: its CPU time, which load on the host does not stretch, where the system gives it
/// without `unsafe` (`unsafe_code` is denied outside fsops.rs), and else the wall-clock time since the first call. (As
/// in iptc.rs.)
fn work() -> Duration {
    #[cfg(unix)]
    {
        let now = rustix::time::clock_gettime(rustix::time::ClockId::ThreadCPUTime);
        Duration::new(u64::try_from(now.tv_sec).unwrap(), u32::try_from(now.tv_nsec).unwrap())
    }
    #[cfg(not(unix))]
    {
        static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        START.get_or_init(Instant::now).elapsed()
    }
}

/// Little data that inflates to much, tables with as much as they may hold, and more than that, are used in a short
/// time and within the bounds.
///
/// What is judged is the work of this thread, and how it grows with the photo: a bound of wall-clock time failed on
/// a host under heavy load. Each photo that is within the bounds is used at an eighth of its size, and right after
/// that at its size. Work that grows linearly takes up to eight times as much at the size (less where a bound stops
/// it), quadratic work up to sixty-four times; less than 24 times passes. (A quadratic part that is four times the linear
/// part at the size grows about 27 times.) A photo that is over a bound takes less than three times the work of the one
/// at the bound. And none takes as much as `LONGEST` for a use. Each use makes the same choices (`Random(7)`), so that
/// both sizes do the same edits.
///
/// The work of a thread is not free of load either: a core that it shares with another thread is slower, more so the
/// more the host has to do. As in iptc.rs, load adds work and never takes any away, so the least of
/// several runs is the closest to the work itself. The eighth, which the size is held against, is run three times, and
/// each is run again while its least is over its bound, eight times at most. The two sizes of a photo are run one right
/// after the other, so that a time of more load stretches both or neither.
#[test]
fn heics_that_ask_for_much_are_used_in_a_short_time() {
    let zeros = vec![0u8; 64 * 1024 * 1024];
    let deflated = |length: usize| heic::Item {
        coding: Some("deflate"),
        ..heic::packet(2, &heic::compressed(&zeros[..length]))
    };
    let many = |count: u32, item: &dyn Fn(u32) -> heic::Item| -> Vec<heic::Item> { (2..count).map(item).collect() };
    let described = |count: u32| -> Vec<(&'static [u8; 4], u32, Vec<u32>)> {
        (2..count).map(|id| (b"cdsc", id, vec![1])).collect()
    };
    let layout = |items: Vec<heic::Item>, references: Vec<(&'static [u8; 4], u32, Vec<u32>)>| {
        heic::Layout::simple(items, references).bytes()
    };
    let nested = |depth: u32| (0..depth).fold(Vec::new(), |inside, _| heic::boxed(b"trak", &inside));
    let film = |content: &[u8]| {
        let mut layout = heic::Layout::simple(vec![], vec![]);
        layout.top.push(heic::Top::Bytes(heic::boxed(b"moov", content)));
        layout.bytes()
    };
    let chunks = |count: u32| {
        let positions: Vec<u8> = (0..count).flat_map(|_| 600u32.to_be_bytes()).collect();
        let content = [&count.to_be_bytes()[..], &positions].concat();
        heic::boxed(b"trak", &heic::versioned(b"stco", 0, 0, &content))
    };
    // The data of every item is the same stretch: together more than is searched at the size, less at an eighth.
    let shared = |count: u32| {
        let mut bytes = layout(
            [
                vec![heic::Item::new(2, b"abcd", &vec![9; 20_000])],
                many(count, &|id| heic::Item::new(id + 10, b"abcd", b"x")),
            ]
            .concat(),
            vec![],
        );
        let iloc = bytes.windows(4).position(|window| window == b"iloc").unwrap();
        let entry = |n: usize| iloc + 4 + 4 + 2 + 2 + 16 * n;
        let first: [u8; 8] = bytes[entry(1) + 8..entry(1) + 16].try_into().unwrap();
        for n in 2..count as usize - 100 {
            bytes[entry(n) + 8..entry(n) + 16].copy_from_slice(&first);
        }
        bytes
    };
    let pieces = |id| heic::Item::new(id, b"abcd", &[7; 60_000]).in_pieces(60_000);
    // Those within the bounds, made at a part of their size: `made(8)` is an eighth.
    type Made<'a> = Box<dyn Fn(u32) -> Vec<u8> + 'a>;
    let within: Vec<(&str, Made)> = vec![
        (
            "a packet",
            Box::new(|part| heic::photo(Some(deflated(zeros.len() / part as usize)))),
        ),
        (
            "packets",
            Box::new(|part| {
                let count = 3000 / part;
                layout(many(count, &|id| heic::xmp(id, &["a"])), described(count))
            }),
        ),
        (
            "EXIF blocks",
            Box::new(|part| layout(many(3000 / part, &heic::exif), described(3000 / part))),
        ),
        (
            "items",
            Box::new(|part| layout(many(16_000 / part, &|id| heic::Item::new(id, b"abcd", b"x")), vec![])),
        ),
        (
            "items of one picture",
            Box::new(|part| layout(vec![], vec![(b"dimg", 1, (1..60_000 / part).collect())])),
        ),
        // The properties of items, which the display of the picture reads: as many as are read, and more.
        (
            "properties",
            Box::new(|part| layout(many(16_000 / part, &|id| with_properties(id, 16)), vec![])),
        ),
        (
            "references",
            Box::new(|part| layout(vec![], (2..4000 / part).map(|id| (b"dimg", id, vec![1; 60])).collect())),
        ),
        // Thumbnails that a turn turns with the picture, as many as are read: a use turns them too.
        (
            "thumbnails that turn",
            Box::new(|part| {
                let count = 16_000 / part;
                let thumbnail = |id: u32| {
                    let quarters = u8::try_from(id % 4).unwrap();
                    heic::with_turns(heic::Item::new(id, b"hvc1", b"x"), &[(b"irot", quarters)])
                };
                layout(
                    many(count, &thumbnail),
                    (2..count).map(|id| (b"thmb", id, vec![1])).collect(),
                )
            }),
        ),
        (
            "pieces",
            Box::new(|part| {
                let length = 60_000 / part as usize;
                layout(
                    vec![heic::Item::new(2, b"abcd", &vec![7; length]).in_pieces(length)],
                    vec![],
                )
            }),
        ),
        ("items that share their bytes", Box::new(|part| shared(4000 / part))),
        ("a film of many chunks", Box::new(|part| film(&chunks(60_000 / part)))),
        ("a film in itself", Box::new(|part| film(&nested(5000 / part)))),
        (
            "boxes",
            Box::new(|part| {
                let mut layout = heic::Layout::simple(vec![], vec![]);
                let boxes = (0..4000 / part).map(|_| heic::Top::Bytes(heic::boxed(b"abcd", b"x")));
                layout.top.extend(boxes);
                layout.bytes()
            }),
        ),
        (
            "an unknown box",
            Box::new(|part| {
                let mut layout = heic::Layout::simple(vec![], vec![]);
                let content = vec![0x11; 8 * 1024 * 1024 / part as usize];
                layout.top.push(heic::Top::Bytes(heic::boxed(b"abcd", &content)));
                layout.bytes()
            }),
        ),
    ];
    // Those over a bound, with the one at the bound.
    let over = [
        (
            "too many items",
            "items",
            layout(many(20_000, &|id| heic::Item::new(id, b"abcd", b"x")), vec![]),
        ),
        (
            "too many properties",
            "properties",
            layout(many(16_000, &|id| with_properties(id, 17)), vec![]),
        ),
        ("too many pieces", "pieces", layout(vec![pieces(2), pieces(3)], vec![])),
        (
            "a film of too many chunks",
            "a film of many chunks",
            film(&chunks(200_000)),
        ),
    ];
    // The work of three uses of a photo.
    let once = |bytes: &[u8]| {
        let mut bench = Bench::for_a("hostile.heic");
        let mut random = Random(7);
        let start = work();
        for _ in 0..3 {
            bench.use_photo(&mut random, bytes);
        }
        work() - start
    };
    let least = |bytes: &[u8], least_runs: usize, bound: Duration| {
        let (mut now, mut runs) = (once(bytes), 1);
        while runs < 8 && (runs < least_runs || now >= bound) {
            now = now.min(once(bytes));
            runs += 1;
        }
        (now, runs)
    };
    let longest = LONGEST * 3;
    let mut at_size = std::collections::HashMap::new();
    for (what, made) in &within {
        let (eighth, _) = least(&made(8), 3, longest);
        let (now, runs) = least(&made(1), 1, longest.min(eighth * 24));
        assert!(
            now < eighth * 24,
            "{what}: {eighth:?} at an eighth of its size, then {now:?} (the least of {runs} runs)"
        );
        assert!(now < longest, "{what}: {now:?} (the least of {runs} runs)");
        report(&format!(
            "HOSTILE HEIC that asks for much, {what}: {} ms of work for a use, {} ms at an eighth of its size",
            now.as_millis() / 3,
            eighth.as_millis() / 3
        ));
        at_size.insert(*what, now);
    }
    for (what, at_bound, bytes) in &over {
        let then = at_size[at_bound];
        let (now, runs) = least(bytes, 1, longest.min(then * 3));
        assert!(
            now < then * 3,
            "{what}: {now:?}, {at_bound}: {then:?} (the least of {runs} runs)"
        );
        assert!(now < longest, "{what}: {now:?} (the least of {runs} runs)");
        report(&format!(
            "HOSTILE HEIC that asks for much, {what}: {} ms of work for a use",
            now.as_millis() / 3
        ));
    }
}
