//! What FastTagger writes, held against what FPT 4.3 wrote (SPEC.md §3.6, §17.2, §19 E).
//!
//! The reference runs of the private corpus record, for each photo and step, the photo before, what
//! the user did in FPT, and the photo that FPT left. [`cases`] does the same in FastTagger on a
//! disposable copy of the photo before (with the fields of FPT's own settings export, through
//! FastTagger's parser, chooser, planner and transaction), and [`compare`] holds the two written
//! photos against each other:
//!
//! - **the tags**, by the oracle's physical reading of both: every tag of every family with its
//!   place, its occurrences in their order and its exact value;
//! - **everything else**, by the JpegInspector: all that is not XMP or IPTC must be the same.
//!
//! **Allowed differences** are the named [`RULES`]. Each cites the rows of the classification
//! record (SPEC.md §3.1) that decide it, says exactly which values it allows, and lists the
//! fixtures that need it. A difference without a rule fails. A rule that another fixture needs, or
//! that one of its own does not need, fails too. What both programs make of the keyword fields (the
//! choosers, and a typed entry with its flat pair) is worked out from the rows, for each program on
//! its own, and held against both photos. [`unnoticed`] is the control that the rules hide nothing:
//! each stored value of the written photo is taken away or changed, and each time that must be
//! noticed.
//!
//! **Not comparable** are the writes that FastTagger refuses: [`NOT_COMPARED`] lists them with the
//! reason, and each must be refused for that reason. Every recorded write is one or the other.
//!
//! Reports hold fixture IDs, names of rules and of tags, and counts. They hold no value, no file
//! name and no text of an error.

use super::corpus::Corpus;
use super::oracle::ExifToolBackend;
use super::shadow::{self, Mismatch, Scope};
use super::{Lab, report};
use fasttagger_core::commit::{FileOutcome, MetadataBackend, Reading};
use fasttagger_core::engine::{KeywordFileSetting, StageReport, StageRequest};
use fasttagger_core::import::{self, ImportChoice};
use fasttagger_core::jpeg;
use fasttagger_core::keywords::{Chooser, Kind as Entry, Library, Options};
use fasttagger_core::model::{
    EditAction, FieldValue, MetadataValue, Reason, RefusalCode, Snapshot, TagId, TagOccurrence,
};
use fasttagger_core::plan::FieldDefinition;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

// ---------------------------------------------------------------------------------------------
// The allowed differences

/// A difference from FPT that is allowed, by a name, on evidence.
pub struct Rule {
    pub name: &'static str,
    /// The rows of the classification record that decide it.
    pub rows: &'static [&'static str],
    pub why: &'static str,
    /// The fixtures that need it when the oracle writes: the starts of their IDs.
    pub oracle: &'static [&'static str],
    /// The same when the native backend writes.
    pub native: &'static [&'static str],
    allows: fn(&Case, &Mismatch<'_>) -> bool,
}

impl Rule {
    pub fn fixtures(&self, native: bool) -> &'static [&'static str] {
        if native { self.native } else { self.oracle }
    }
}

/// The two writers, as the reports name them: the oracle's, and FastTagger's.
pub const ORACLE: &str = "oracle";
pub const NATIVE: &str = "native";

/// The steps with an XMP edit: titles, hierarchical keywords with their flat pair, and the field
/// with two tags.
const XMP_STEPS: &[&str] = &[
    "fpt43-A2-",
    "fpt43-B1-",
    "fpt43-B2-",
    "fpt43-C1-",
    "fpt43-C2-",
    "fpt43-C3-",
    "fpt43-C4-",
    "fpt43-C5-",
    "fpt43-D1-d1-0",
    "fpt43-D1-d1-10",
    "fpt43-D1-d1-11",
    "fpt43-D1-d1-12",
    "fpt43-D1-d1-13",
    "fpt43-D1-d1-14",
    "fpt43-D2-d2-03",
    // The keyword alone is a new path for this photo, which holds the full one: both write it.
    "fpt43-D2-d2-04",
    "fpt43-D2-d2-05",
    "fpt43-D2-d2-06",
    "fpt43-D2-d2-07",
    "fpt43-D2-d2-08",
    "fpt43-D2-d2-09",
    "fpt43-D2-d2-11",
    "fpt43-D2-d2-12",
    "fpt43-D2-d2-13",
    "fpt43-D2-d2-15",
    "fpt43-D2-d2-16",
    "fpt43-D3-d3-09",
    "fpt43-D4-d4-01",
    "fpt43-D4-d4-02",
    "fpt43-D4-d4-03",
    "fpt43-D4-d4-07",
    "fpt43-D4-d4-09",
    "fpt43-D4-d4-1",
    "fpt43-D6-d6-14",
    "fpt43-D6-d6-15",
    "fpt43-D7-d7-01",
    "fpt43-D7-d7-05",
    "fpt43-D7-d7-06",
    "fpt43-D7-d7-08",
    "fpt43-D7-d7-11",
    "fpt43-D9-",
    "fpt43-E1-e1-01",
    "fpt43-E1-e1-02",
    "fpt43-E1-e1-04",
    "fpt43-E1-e1-05",
    "fpt43-E1-e1-08",
    "fpt43-E1-e1-09",
    "fpt43-G3-",
    "fpt43-G4-",
];

/// The steps that make an IPTC block, in both programs. (Of the flat pair or the flat field: B1, D1,
/// D2 and d7-01 and d7-08.)
const NEW_BLOCKS: &[&str] = &[
    "fpt43-A1-photo-04-no-iptc",
    "fpt43-A1-photo-08-no-iptc",
    "fpt43-A3-s3-",
    "fpt43-A5-s5-",
    "fpt43-A5b-s6-",
    "fpt43-B1-b-photo-04-no-iptc",
    "fpt43-B1-b-photo-08-no-iptc",
    "fpt43-C4-",
    "fpt43-D1-d1-0",
    "fpt43-D1-d1-10",
    "fpt43-D1-d1-11",
    "fpt43-D2-d2-06",
    "fpt43-D7-d7-01",
    "fpt43-D7-d7-08",
    "fpt43-D6-d6-01",
    "fpt43-D6-d6-02",
    "fpt43-D6-d6-03",
    "fpt43-D6-d6-04",
    "fpt43-D6-d6-05",
    "fpt43-D6-d6-07",
    "fpt43-D6-d6-08",
    "fpt43-D6-d6-09",
    "fpt43-D6-d6-10",
    "fpt43-D6-d6-11",
    "fpt43-D6-d6-12",
    "fpt43-D6-d6-16",
    "fpt43-D7-d7-13",
];

/// The same, but for those in which the chooser leaves other keywords, with one that leaves the
/// envelope record of a block that exists as it is, and with those of run G whose block declared
/// nothing, which the oracle leaves so.
const NEW_BLOCKS_AND_AN_OLD_ONE: &[&str] = &[
    "fpt43-A1-photo-04-no-iptc",
    "fpt43-A1-photo-08-no-iptc",
    "fpt43-A3-s3-",
    "fpt43-A5-s5-",
    "fpt43-A5b-s6-",
    "fpt43-B1-b-photo-04-no-iptc",
    "fpt43-B1-b-photo-08-no-iptc",
    "fpt43-C1-c-photo-09",
    "fpt43-C4-",
    "fpt43-D1-d1-02",
    "fpt43-D1-d1-03",
    "fpt43-D1-d1-11",
    "fpt43-D2-d2-06",
    "fpt43-D7-d7-01",
    "fpt43-D7-d7-08",
    "fpt43-D6-d6-01",
    "fpt43-D6-d6-02",
    "fpt43-D6-d6-03",
    "fpt43-D6-d6-04",
    "fpt43-D6-d6-05",
    "fpt43-D6-d6-07",
    "fpt43-D6-d6-08",
    "fpt43-D6-d6-09",
    "fpt43-D6-d6-10",
    "fpt43-D6-d6-11",
    "fpt43-D6-d6-12",
    "fpt43-D6-d6-16",
    "fpt43-D7-d7-13",
    "fpt43-G1-",
    "fpt43-G6-",
    "fpt43-G9-",
];

/// The steps of XMP tags alone on a JPEG without IPTC.
const XMP_WITHOUT_IPTC: &[&str] = &["fpt43-A2-s2-", "fpt43-D4-d4-07", "fpt43-D6-d6-14", "fpt43-D6-d6-15"];

/// The steps that write to the flat pair in FPT and not in FastTagger.
const FLAT_PAIR_STAYS: &[&str] = &[
    "fpt43-D1-d1-13",
    "fpt43-D1-d1-15",
    "fpt43-D1-d1-16",
    "fpt43-D2-d2-01",
    "fpt43-D2-d2-02",
    "fpt43-D2-d2-04",
    "fpt43-D2-d2-10",
    "fpt43-D2-d2-16",
    "fpt43-E1-e1-03",
    "fpt43-E1-e1-06",
    "fpt43-E1-e1-08",
];

/// The steps of `+++` and `---` in the field with two tags, where FPT loses values of the second.
const SECOND_TAG: &[&str] = &["fpt43-C2-c-photo-04-", "fpt43-C2-c-photo-09", "fpt43-C3-"];

/// The steps of a typed replace, `---` or an emptied entry in the hierarchical field.
const TYPED_PATHS: &[&str] = &[
    "fpt43-D2-d2-11",
    "fpt43-D2-d2-12",
    "fpt43-D2-d2-13",
    "fpt43-D2-d2-14",
    "fpt43-D2-d2-15",
    "fpt43-D2-d2-16",
    "fpt43-E1-e1-01",
    "fpt43-E1-e1-08",
];

/// The steps in the chooser with synonyms of ticked keywords.
const TICKED_SYNONYMS: &[&str] = &["fpt43-D1-d1-04", "fpt43-D1-d1-08"];

/// The steps in the chooser in which nothing, or little, was touched.
const LITTLE_TOUCHED: &[&str] = &[
    "fpt43-D1-d1-12",
    "fpt43-D1-d1-13",
    "fpt43-D1-d1-15",
    "fpt43-D1-d1-16",
    "fpt43-D2-d2-01",
    "fpt43-D2-d2-02",
    "fpt43-E1-e1-04",
    "fpt43-E1-e1-05",
    "fpt43-E1-e1-06",
];

/// The steps in which the chooser of the hierarchical field leaves another flat list.
const CHOSEN_FLAT: &[&str] = &[
    "fpt43-B2-",
    "fpt43-D1-d1-12",
    "fpt43-D1-d1-13",
    "fpt43-D1-d1-14",
    "fpt43-D1-d1-15",
    // Nothing touched, and the flat list lacks keywords of paths that the photo holds: FPT
    // completes it, FastTagger leaves it: only what the user touches changes (SPEC.md §7.3).
    "fpt43-D1-d1-16",
    "fpt43-D2-d2-01",
    "fpt43-D2-d2-02",
    "fpt43-E1-e1-04",
    "fpt43-E1-e1-05",
    "fpt43-E1-e1-06",
];

/// The same, and the steps of a keyword ticked below parents that are not ticked: there the keywords
/// are FPT's, and the oracle's block differs from FPT's in the versions of its records (D13, D14).
const OTHER_KEYWORDS_OR_RECORDS: &[&str] = &[
    "fpt43-B2-",
    "fpt43-D1-d1-01",
    "fpt43-D1-d1-04",
    "fpt43-D1-d1-05",
    "fpt43-D1-d1-06",
    "fpt43-D1-d1-07",
    "fpt43-D1-d1-08",
    "fpt43-D1-d1-09",
    "fpt43-D1-d1-10",
    "fpt43-D1-d1-12",
    "fpt43-D1-d1-13",
    "fpt43-D1-d1-14",
    "fpt43-D1-d1-15",
    "fpt43-D1-d1-16",
    "fpt43-D2-d2-01",
    "fpt43-D2-d2-02",
    "fpt43-D2-d2-07",
    "fpt43-D2-d2-08",
    "fpt43-D2-d2-11",
    "fpt43-D2-d2-12",
    "fpt43-D2-d2-13",
    "fpt43-D2-d2-14",
    "fpt43-D2-d2-15",
    "fpt43-D2-d2-16",
    "fpt43-E1-e1-01",
    "fpt43-E1-e1-04",
    "fpt43-E1-e1-05",
    "fpt43-E1-e1-06",
    "fpt43-E1-e1-08",
];

/// The steps that leave other keywords in an IPTC block than FPT, by another rule.
const OTHER_KEYWORDS: &[&str] = &[
    "fpt43-B2-",
    "fpt43-D1-d1-04",
    "fpt43-D1-d1-08",
    "fpt43-D1-d1-12",
    "fpt43-D1-d1-13",
    "fpt43-D1-d1-14",
    "fpt43-D1-d1-15",
    "fpt43-D1-d1-16",
    "fpt43-D2-d2-01",
    "fpt43-D2-d2-02",
    "fpt43-D2-d2-07",
    "fpt43-D2-d2-08",
    "fpt43-D2-d2-11",
    "fpt43-D2-d2-12",
    "fpt43-D2-d2-13",
    "fpt43-D2-d2-14",
    "fpt43-D2-d2-15",
    "fpt43-D2-d2-16",
    "fpt43-E1-e1-01",
    "fpt43-E1-e1-04",
    "fpt43-E1-e1-05",
    "fpt43-E1-e1-06",
    "fpt43-E1-e1-08",
];

/// In a mismatch, `oracle` is what FPT left and `subject` is what FastTagger left.
pub const RULES: &[Rule] = &[
    Rule {
        name: "toolkit-note",
        rows: &["D18"],
        why: "FPT's ExifTool and the oracle sign each packet that they write, the native writer one that it creates",
        oracle: XMP_STEPS,
        native: &[
            "fpt43-A2-photo-04-untagged",
            "fpt43-A2-photo-08-",
            "fpt43-A2-s2-photo-08-no-iptc",
            "fpt43-B1-b-photo-04-untagged",
            "fpt43-B1-b-photo-08-",
            "fpt43-B1-b-photo-09",
            "fpt43-C1-",
            "fpt43-C4-c-photo-08-no-iptc",
            "fpt43-D1-d1-0",
            "fpt43-D1-d1-10",
            "fpt43-D1-d1-11",
            "fpt43-D2-d2-06",
            "fpt43-D2-d2-07",
            "fpt43-D2-d2-08",
            "fpt43-D2-d2-09",
            "fpt43-D4-d4-07",
            "fpt43-D6-d6-14",
            "fpt43-D6-d6-15",
            "fpt43-D7-d7-01",
            "fpt43-D7-d7-08",
            "fpt43-D7-d7-11",
            "fpt43-D9-",
            "fpt43-G3-g03-none",
        ],
        allows: toolkit_note,
    },
    Rule {
        name: "no-block-for-an-xmp-edit",
        rows: &["D12"],
        why: "FPT's write of an XMP tag makes an IPTC block that says nothing; FastTagger makes none",
        oracle: XMP_WITHOUT_IPTC,
        native: XMP_WITHOUT_IPTC,
        allows: |case, m| case.written && case.has_no_block() && !case.names_keywords() && is_empty_block(m),
    },
    Rule {
        name: "no-write-for-nothing",
        rows: &["D16"],
        why: "FPT writes a photo that the edit does not change, with the block of D12; FastTagger does not write it",
        oracle: &["fpt43-A4-s4-", "fpt43-D2-d2-10"],
        native: &["fpt43-A4-s4-", "fpt43-D2-d2-10"],
        allows: |case, m| {
            // Not what derives from the file system: a reading itself may move the access time. (That
            // the bytes are those of before is asserted where the case is made.)
            let stored = |snapshot: &Snapshot| -> Vec<TagOccurrence> {
                let stored = snapshot.occurrences.iter().filter(|o| !o.is_derived());
                stored.cloned().collect()
            };
            let untouched = !case.written && stored(&case.ours) == stored(&case.before);
            let made = match (m.group, m.name) {
                // The flat field's second place, with the list that the first one holds.
                ("XMP-dc", "Subject") => {
                    let held = list_of(&case.before, "IPTC", "Keywords");
                    held.is_some() && one_list(&m.oracle) == held
                }
                ("XMP-x", "XMPToolkit") => one_text(&m.oracle) == Some(NOTE_OF_FPT),
                _ => false,
            };
            let makes_xmp = made && m.subject.is_empty() && !case.before.has_family("XMP");
            untouched && (makes_xmp || (case.has_no_block() && is_empty_block(m)))
        },
    },
    Rule {
        name: "no-digest-for-a-flat-field-that-stays",
        rows: &["B18", "D15", "D16"],
        why: "FPT writes the flat field, which creates the digest; where FastTagger's flat field stays, its block and digest do",
        oracle: FLAT_PAIR_STAYS,
        native: FLAT_PAIR_STAYS,
        allows: |case, m| {
            let of_fpt = one_text(&m.oracle);
            let created = of_fpt.is_some() && of_fpt == digest_of_block(&case.fpt) && m.subject.is_empty();
            let stays = case.before.has_family("IPTC") && case.datasets_of_ours == case.datasets_of_before;
            let none_before = stored_digest(&case.before).is_none();
            (m.group, m.name) == ("Photoshop", "IPTCDigest") && created && stays && none_before
        },
    },
    Rule {
        name: "no-block-without-a-tag",
        rows: &["D20"],
        why: "FPT leaves a block that says nothing when its last tag goes; FastTagger's native writer takes the block out",
        oracle: &[],
        native: &["fpt43-D3-d3-08", "fpt43-D3-d3-14"],
        allows: |case, m| {
            let gone = case.before.has_family("IPTC") && !case.ours.has_family("IPTC");
            let says_nothing = case.datasets_of_fpt.iter().all(|dataset| dataset.number.0 == 1);
            let of_fpt = one_text(&m.oracle);
            let digest = (m.group, m.name) == ("Photoshop", "IPTCDigest")
                && m.subject.is_empty()
                && of_fpt.is_some()
                && of_fpt == digest_of_block(&case.fpt);
            gone && says_nothing && case.edits_iptc() && (digest || is_empty_block(m))
        },
    },
    Rule {
        name: "new-block-undeclared",
        rows: &["D19"],
        why: "the oracle makes a block without the UTF-8 declaration; the native one declares it as FPT does",
        oracle: NEW_BLOCKS,
        native: &[],
        allows: |case, m| {
            let made = !case.before.has_family("IPTC") && case.ours.has_family("IPTC");
            made && case.edits_iptc() && !case.is_native() && is_envelope(m)
        },
    },
    Rule {
        name: "undeclared-block-stays-undeclared",
        rows: &["D14", "D19"],
        why: "FPT declares UTF-8 with each write, also in a block that declared nothing; the oracle edits such a block without a declaration (the native one declares it as FPT does)",
        oracle: &["fpt43-G1-", "fpt43-G6-", "fpt43-G9-"],
        native: &[],
        allows: |case, m| {
            let undeclared = |s: &Snapshot| s.has_family("IPTC") && text_of(s, "IPTC", "CodedCharacterSet").is_none();
            let edited = undeclared(&case.before) && undeclared(&case.ours);
            edited && case.edits_iptc() && !case.is_native() && is_envelope(m)
        },
    },
    Rule {
        name: "record-not-completed",
        rows: &["D14"],
        why: "FPT adds the version that an envelope record lacks; a record that exists is not completed",
        oracle: &["fpt43-C1-c-photo-09"],
        native: &[
            "fpt43-C1-c-photo-09",
            "fpt43-B1-b-photo-09",
            "fpt43-D7-d7-09",
            "fpt43-D7-d7-10",
        ],
        allows: |case, m| {
            let exists = case.before.has_family("IPTC") && m.name == "EnvelopeRecordVersion";
            let untouched = !case.edits_iptc() || case.is_native();
            exists && untouched && is_envelope(m)
        },
    },
    Rule {
        name: "digest-kept-true",
        rows: &["D14"],
        why: "FPT leaves a digest that matched out of date; FastTagger renews it with its block",
        oracle: &["fpt43-B1-b-photo-09"],
        native: &["fpt43-B1-b-photo-09"],
        allows: |case, m| {
            let matches = |s: &Snapshot| stored_digest(s).is_some() && stored_digest(s) == digest_of_block(s);
            let kept = stored_digest(&case.fpt) == stored_digest(&case.before) && !matches(&case.fpt);
            m.name == "IPTCDigest" && case.edits_iptc() && matches(&case.before) && matches(&case.ours) && kept
        },
    },
    Rule {
        name: "other-block-other-digest",
        rows: &["B6", "B7", "B12", "B13", "B16", "B18", "D13", "D14"],
        why: "the MD5 of a block in which these rows make a difference; what the difference is, its own rule says",
        oracle: OTHER_KEYWORDS_OR_RECORDS,
        native: OTHER_KEYWORDS,
        allows: other_digest,
    },
    Rule {
        name: "other-envelope-other-digest",
        rows: &["D14", "D19"],
        why: "the MD5 of a block whose envelope record differs; what the difference is, its own rule says",
        oracle: NEW_BLOCKS_AND_AN_OLD_ONE,
        native: &[
            "fpt43-B1-b-photo-09",
            "fpt43-C1-c-photo-09",
            "fpt43-D7-d7-09",
            "fpt43-D7-d7-10",
        ],
        allows: other_digest,
    },
    Rule {
        name: "same-datasets-in-another-order",
        rows: &["D19"],
        why: "the native writer puts a new dataset behind those of lower numbers, FPT's ExifTool into an order of its own",
        oracle: &[],
        native: &[
            "fpt43-A1-photo-04-no-iptc",
            "fpt43-A1-photo-08-no-iptc",
            "fpt43-A3-photo-04-no-iptc",
            "fpt43-A3-photo-08-no-iptc",
            "fpt43-A3-s3-",
            "fpt43-A5-s5-",
            "fpt43-A5b-s6-",
            "fpt43-B1-b-photo-04-no-iptc",
            "fpt43-B1-b-photo-08-no-iptc",
            "fpt43-C4-",
            "fpt43-D1-d1-01",
            "fpt43-D1-d1-02",
            "fpt43-D1-d1-03",
            "fpt43-D1-d1-05",
            "fpt43-D1-d1-06",
            "fpt43-D1-d1-07",
            "fpt43-D1-d1-09",
            "fpt43-D1-d1-10",
            "fpt43-D1-d1-11",
            "fpt43-D2-d2-03",
            "fpt43-D2-d2-05",
            "fpt43-D2-d2-06",
            "fpt43-D2-d2-09",
            "fpt43-D3-d3-06",
            "fpt43-D3-d3-15",
            "fpt43-D3-d3-16",
            "fpt43-D6-d6-01",
            "fpt43-D6-d6-02",
            "fpt43-D6-d6-03",
            "fpt43-D6-d6-04",
            "fpt43-D6-d6-05",
            "fpt43-D6-d6-07",
            "fpt43-D6-d6-08",
            "fpt43-D6-d6-09",
            "fpt43-D6-d6-10",
            "fpt43-D6-d6-11",
            "fpt43-D6-d6-12",
            "fpt43-D6-d6-13",
            "fpt43-D6-d6-16",
            "fpt43-D7-d7-01",
            "fpt43-D7-d7-02",
            "fpt43-D7-d7-05",
            "fpt43-D7-d7-08",
            "fpt43-D7-d7-11",
            "fpt43-D7-d7-12",
            "fpt43-D7-d7-13",
            "fpt43-D9-",
            "fpt43-E1-e1-02",
            "fpt43-E1-e1-09",
            "fpt43-G1-",
            "fpt43-G6-",
            "fpt43-G9-",
        ],
        allows: |case, m| {
            let of_both = one_text(&m.oracle).is_some() && one_text(&m.subject).is_some();
            let (of_fpt, of_ours) = (&case.datasets_of_fpt, &case.datasets_of_ours);
            // Byte for byte.
            let same = of_fpt != of_ours && by_number(of_fpt) == by_number(of_ours);
            of_both && same && (is_digest_of_block(m) || is_digest_of_its_own(case, m))
        },
    },
    Rule {
        name: "chooser-writes-what-was-ticked",
        rows: &["B12", "B14", "B16"],
        why: "FPT's chooser adds the parents of every path and puts the values into its order; FastTagger adds the ticked path",
        oracle: &["fpt43-B2-", "fpt43-D1-d1-14"],
        native: &["fpt43-B2-", "fpt43-D1-d1-14"],
        allows: |case, m| is_paths(m) && as_written(case, m, chosen(case)),
    },
    Rule {
        name: "chooser-writes-synonyms-behind-each-path",
        rows: &["B6", "B13"],
        why: "FPT's chooser writes the paths with a synonym behind the whole branch; FastTagger writes them behind each path",
        oracle: TICKED_SYNONYMS,
        native: TICKED_SYNONYMS,
        allows: |case, m| (is_paths(m) || is_flat(m)) && as_written(case, m, chosen(case)),
    },
    Rule {
        name: "chooser-changes-what-was-touched",
        rows: &["B14", "B15"],
        why: "FPT's chooser writes the whole field again from its ticks; in FastTagger only the paths that were touched change",
        oracle: LITTLE_TOUCHED,
        native: LITTLE_TOUCHED,
        allows: |case, m| is_paths(m) && as_written(case, m, chosen(case)),
    },
    Rule {
        name: "chooser-keeps-the-flat-keywords-of-no-path",
        rows: &["B16", "B18"],
        why: "FPT's chooser replaces the flat keywords, and those of no path are lost; FastTagger changes those of the touched paths",
        oracle: CHOSEN_FLAT,
        native: CHOSEN_FLAT,
        allows: |case, m| is_flat(m) && case.is_hierarchical() && as_written(case, m, chosen(case)),
    },
    Rule {
        name: "flat-chooser-keeps-the-order",
        rows: &["B16"],
        why: "FPT's chooser puts a flat field into the order of the list; FastTagger puts what was ticked behind what was there",
        oracle: &["fpt43-D2-d2-07", "fpt43-D2-d2-08"],
        native: &["fpt43-D2-d2-07", "fpt43-D2-d2-08"],
        allows: |case, m| is_flat(m) && !case.is_hierarchical() && as_written(case, m, chosen(case)),
    },
    Rule {
        name: "typed-paths-keep-the-flat-keywords-of-other-paths",
        rows: &["B18"],
        why: "in FPT, a typed replace, `---` and an emptied entry also take out flat keywords of no path or of one that stays",
        oracle: TYPED_PATHS,
        native: TYPED_PATHS,
        allows: |case, m| is_flat(m) && as_written(case, m, typed_paths(case)),
    },
    Rule {
        name: "record-stays-with-its-keywords",
        rows: &["B18"],
        why: "with the last keyword, FPT takes the version of its record out; in FastTagger the keywords stay, and so does it",
        oracle: &["fpt43-D2-d2-14"],
        native: &["fpt43-D2-d2-14"],
        allows: |case, m| {
            let stays = m.subject.len() == 1 && m.subject == values_of(&case.before, m.group, m.name);
            let version = (m.group, m.name) == ("IPTC", "ApplicationRecordVersion");
            version && stays && m.oracle.is_empty() && case.empties_paths()
        },
    },
    Rule {
        name: "packet-stays-with-its-keywords",
        rows: &["B18", "D18"],
        why: "with its last tag, FPT takes the packet out; in FastTagger the keywords stay, and so does it",
        oracle: &["fpt43-D2-d2-14"],
        native: &["fpt43-D2-d2-14"],
        allows: |case, m| {
            let gone = m.oracle.is_empty() && !case.fpt.has_family("XMP");
            (m.group, m.name) == ("XMP-x", "XMPToolkit") && gone && case.empties_paths() && is_note_of_ours(case, m)
        },
    },
    Rule {
        name: "image-starts-elsewhere",
        rows: &["D8"],
        why: "the second image starts elsewhere in a file of another length; it is the same image to its last byte",
        oracle: &[],
        native: &["fpt43-D9-d9-03", "fpt43-D9-d9-04"],
        allows: |case, m| {
            let image = |photo: &'_ [u8], values: &[&MetadataValue]| -> Option<Vec<u8>> {
                let start: usize = one_text(values)?.parse().ok()?;
                photo.get(start..).map(<[u8]>::to_vec)
            };
            let of_fpt = image(&case.bytes_of_fpt, &m.oracle);
            (m.family, m.name) == ("MPF", "MPImageStart")
                && of_fpt
                    .as_ref()
                    .is_some_and(|image| image.starts_with(&[0xff, 0xd8, 0xff]))
                && of_fpt == image(&case.bytes_of_ours, &m.subject)
        },
    },
    Rule {
        name: "second-tag-keeps-its-list",
        rows: &["F12"],
        why: "FPT's `+++` and `---` lose the values of a field's second tag; in FastTagger each tag keeps its own list",
        oracle: SECOND_TAG,
        native: SECOND_TAG,
        allows: second_tag,
    },
];

/// A recorded write that FastTagger refuses (its field cannot be edited, or the value is refused when
/// it is staged), so that there is no photo to compare.
pub struct NotCompared {
    pub id: &'static str,
    /// The rows of the classification record that decide it.
    pub rows: &'static [&'static str],
    pub why: &'static str,
    /// How FastTagger refuses it: `UnverifiedMapping` for a field that cannot be edited, another
    /// code for a value that the staging refuses for each photo.
    pub refusal: RefusalCode,
}

const READ_ONLY_FIELD: &str = "the field's tag has no verified footprint, so FastTagger keeps the field read-only";
const LONGER_THAN_IIM: &str =
    "the value is longer than IIM allows for the tag: FPT writes it whole, FastTagger refuses its write";

/// The recorded writes that are not comparable, each with the reason. That each is refused, and
/// for that reason, is tested.
pub const NOT_COMPARED: &[NotCompared] = &[
    NotCompared {
        id: "fpt43-D3-d3-10",
        rows: &["F9"],
        why: READ_ONLY_FIELD,
        refusal: RefusalCode::UnverifiedMapping,
    },
    NotCompared {
        id: "fpt43-D3-d3-11",
        rows: &["F9"],
        why: READ_ONLY_FIELD,
        refusal: RefusalCode::UnverifiedMapping,
    },
    NotCompared {
        id: "fpt43-D3-d3-12",
        rows: &["F9"],
        why: READ_ONLY_FIELD,
        refusal: RefusalCode::UnverifiedMapping,
    },
    // A keyword of 70 bytes (IIM: 64) and a caption of 2099 bytes (IIM: 2000), FPT's reference run G.
    NotCompared {
        id: "fpt43-G7-g05-long",
        rows: &["D7"],
        why: LONGER_THAN_IIM,
        refusal: RefusalCode::InvalidValue,
    },
    NotCompared {
        id: "fpt43-G8-g06-longcap",
        rows: &["D7"],
        why: LONGER_THAN_IIM,
        refusal: RefusalCode::InvalidValue,
    },
];

/// What FPT's ExifTool signs a packet with.
const NOTE_OF_FPT: &str = "Image::ExifTool 13.50";

fn toolkit_note(case: &Case, m: &Mismatch<'_>) -> bool {
    let of_fpt = one_text(&m.oracle) == Some(NOTE_OF_FPT);
    (m.group, m.name) == ("XMP-x", "XMPToolkit") && of_fpt && is_note_of_ours(case, m)
}

/// Whether FastTagger left the note that its writer leaves.
fn is_note_of_ours(case: &Case, m: &Mismatch<'_>) -> bool {
    let before = text_of(&case.before, "XMP-x", "XMPToolkit");
    let ours = match &case.whole_packets {
        Some(note) => Some(note.as_str()),
        // The native backend signs only a packet that it creates.
        None if case.before.has_family("XMP") => before,
        None => Some(fasttagger_core::xmp::TOOLKIT),
    };
    match ours {
        Some(note) => one_text(&m.subject) == Some(note),
        None => m.subject.is_empty(),
    }
}

/// What FPT's setting of the IPTC character set adds to the envelope record, and FastTagger
/// does not have (an INTENTIONAL_DIFFERENCE: an XMP-only edit makes no IPTC block).
fn is_envelope(m: &Mismatch<'_>) -> bool {
    let added = match (m.group, m.name) {
        ("IPTC", "CodedCharacterSet") => Some("\u{1b}%G"),
        ("IPTC", "EnvelopeRecordVersion") => Some("4"),
        _ => None,
    };
    m.subject.is_empty() && added.is_some() && one_text(&m.oracle) == added
}

/// The same for a photo in which FastTagger leaves no block: the envelope, and the MD5 that the
/// oracle computes of every block.
fn is_empty_block(m: &Mismatch<'_>) -> bool {
    let md5 = (m.group, m.name) == ("File", "CurrentIPTCDigest") && m.subject.is_empty() && m.oracle.len() == 1;
    md5 || is_envelope(m)
}

fn other_digest(case: &Case, m: &Mismatch<'_>) -> bool {
    let (of_fpt, of_ours) = (one_text(&m.oracle), one_text(&m.subject));
    if of_fpt.is_none() || of_ours.is_none() {
        return false;
    }
    // The MD5 says that the bytes differ. They differ in the datasets of which another rule speaks,
    // and in nothing else: the versions of the records, the declaration of UTF-8, the keywords.
    let of_rules = |dataset: &Dataset| matches!(dataset.number, (1, 0) | (1, 90) | (2, 0) | (2, 25));
    let others = |datasets: &[Dataset]| -> Vec<Dataset> {
        datasets.iter().filter(|dataset| !of_rules(dataset)).cloned().collect()
    };
    let (block_of_fpt, block_of_ours) = (&case.datasets_of_fpt, &case.datasets_of_ours);
    let not_the_order_alone = by_number(block_of_fpt) != by_number(block_of_ours);
    let differ = not_the_order_alone && by_number(&others(block_of_fpt)) == by_number(&others(block_of_ours));
    differ && (is_digest_of_block(m) || is_digest_of_its_own(case, m))
}

/// The MD5 that the oracle computes of a block.
fn is_digest_of_block(m: &Mismatch<'_>) -> bool {
    (m.group, m.name) == ("File", "CurrentIPTCDigest")
}

/// A digest that both renewed or created: each is the one of its own block.
fn is_digest_of_its_own(case: &Case, m: &Mismatch<'_>) -> bool {
    let (of_fpt, of_ours) = (one_text(&m.oracle), one_text(&m.subject));
    (m.group, m.name) == ("Photoshop", "IPTCDigest")
        && of_fpt.is_some()
        && of_ours.is_some()
        && of_fpt == digest_of_block(&case.fpt)
        && of_ours == digest_of_block(&case.ours)
}

/// The datasets in the order of their numbers. Those of one number keep theirs: it is the order of
/// a list.
fn by_number(datasets: &[Dataset]) -> Vec<Dataset> {
    let mut sorted = datasets.to_vec();
    sorted.sort_by_key(|dataset| dataset.number);
    sorted
}

/// The digest of its IPTC block that a photo holds.
fn stored_digest(snapshot: &Snapshot) -> Option<&str> {
    text_of(snapshot, "Photoshop", "IPTCDigest")
}

/// The one that the oracle computes of the block.
fn digest_of_block(snapshot: &Snapshot) -> Option<&str> {
    text_of(snapshot, "File", "CurrentIPTCDigest")
}

fn second_tag(case: &Case, m: &Mismatch<'_>) -> bool {
    let two = case.tags == ["IPTC:Keywords", "XMP-dc:Subject"] && (m.group, m.name) == ("XMP-dc", "Subject");
    let Some(Action::Typed(text)) = case.action() else {
        return false;
    };
    let first = list_of(&case.ours, "IPTC", "Keywords");
    let same_first = first == list_of(&case.fpt, "IPTC", "Keywords");
    // F12: the second tag's own list, with the typed items or without them.
    let mut own = Vec::new();
    let before = list_of(&case.before, "XMP-dc", "Subject").unwrap_or_default();
    before.iter().for_each(|item| push(&mut own, item));
    let of_fpt = match (text.strip_prefix("+++"), text.strip_prefix("---")) {
        (Some(items), _) => {
            let items = typed_items(items);
            items.iter().for_each(|item| push(&mut own, item));
            one_list(&m.oracle) == Some(items)
        }
        (_, Some(items)) => {
            let items = typed_items(items);
            own.retain(|item| !items.contains(item));
            m.oracle.is_empty()
        }
        _ => false,
    };
    two && same_first && of_fpt && one_list(&m.subject) == Some(own)
}

fn typed_items(text: &str) -> Vec<String> {
    let mut items = Vec::new();
    for item in text.split(';').map(str::trim).filter(|item| !item.is_empty()) {
        push(&mut items, item);
    }
    items
}

fn push(list: &mut Vec<String>, item: &str) {
    if !list.iter().any(|other| other == item) {
        list.push(item.to_string());
    }
}

/// The lists that one edit of the hierarchical field and its flat pair, or of the flat field alone,
/// leaves in the photo. Empty: the tag is not there.
struct Lists {
    paths: Vec<String>,
    flat: Vec<String>,
}

/// The lists before the edit. `None` where the flat tags do not agree: no row speaks of that.
fn lists_before(case: &Case) -> Option<Lists> {
    let of = |group, name| list_of(&case.before, group, name);
    let flat = match (of("XMP-dc", "Subject"), of("IPTC", "Keywords")) {
        (Some(xmp), Some(iptc)) if xmp != iptc => return None,
        (xmp, iptc) => xmp.or(iptc).unwrap_or_default(),
    };
    Some(Lists {
        paths: of("XMP-lr", "HierarchicalSubject").unwrap_or_default(),
        flat,
    })
}

impl Lists {
    /// Whether these are the values of the tag with its list in it. A list that the edit leaves as
    /// it was before is in the tag as it was before, or not in it.
    fn is_in(&self, case: &Case, tag: (&str, &str), values: &[&MetadataValue]) -> bool {
        let Some(before) = lists_before(case) else {
            return false;
        };
        let (list, before) = match tag {
            PATHS => (&self.paths, &before.paths),
            SUBJECT | KEYWORDS => (&self.flat, &before.flat),
            _ => return false,
        };
        let untouched = list == before && values == values_of(&case.before, tag.0, tag.1);
        let written = match list.is_empty() {
            true => values.is_empty(),
            false => one_list(values).as_ref() == Some(list),
        };
        untouched || written
    }
}

/// Whether the mismatch is one between what these rows make FPT and FastTagger write.
fn as_written(case: &Case, m: &Mismatch<'_>, written: Option<(Lists, Lists)>) -> bool {
    let tag = (m.group, m.name);
    written.is_some_and(|(of_fpt, of_ours)| of_fpt.is_in(case, tag, &m.oracle) && of_ours.is_in(case, tag, &m.subject))
}

const PATHS: (&str, &str) = ("XMP-lr", "HierarchicalSubject");
const SUBJECT: (&str, &str) = ("XMP-dc", "Subject");
const KEYWORDS: (&str, &str) = ("IPTC", "Keywords");

fn is_paths(m: &Mismatch<'_>) -> bool {
    (m.group, m.name) == PATHS
}

fn is_flat(m: &Mismatch<'_>) -> bool {
    [SUBJECT, KEYWORDS].contains(&(m.group, m.name))
}

/// The list tags that do not hold what these rows make FastTagger write. For every tag, also one
/// that does not differ from FPT's: where FPT lost an item, FastTagger may not lose it too.
fn unlike_the_rows(case: &Case) -> Vec<String> {
    let Some((_, of_ours)) = typed_paths(case).or_else(|| chosen(case)) else {
        return Vec::new();
    };
    let tags = [PATHS, SUBJECT, KEYWORDS].into_iter();
    tags.filter(|tag| !of_ours.is_in(case, *tag, &values_of(&case.ours, tag.0, tag.1)))
        .map(|(group, name)| format!("{}: {group}:{name} is not the list of the rows", case.id))
        .collect()
}

/// The single keywords of paths, behind those that are there.
fn flatten(paths: &[String], flat: &mut Vec<String>) {
    let parts = paths.iter().flat_map(|path| path.split('|'));
    parts.for_each(|part| push(flat, part));
}

/// What FPT and FastTagger make of a typed entry in the hierarchical field, by B4, B5 and B18.
fn typed_paths(case: &Case) -> Option<(Lists, Lists)> {
    let Some(Action::Typed(text)) = case.action() else {
        return None;
    };
    if !case.is_hierarchical() {
        return None;
    }
    let before = lists_before(case)?;
    let mut of_fpt = before.flat.clone();
    let paths: Vec<String> = match (text.strip_prefix("+++"), text.strip_prefix("---")) {
        (Some(_), _) => return None,
        (_, Some(items)) => {
            let items = typed_items(items);
            let mut gone = Vec::new();
            flatten(&items, &mut gone);
            of_fpt.retain(|keyword| !gone.contains(keyword));
            let kept = before.paths.iter().filter(|path| !items.contains(path));
            kept.cloned().collect()
        }
        _ => {
            let items = typed_items(text);
            of_fpt.clear();
            flatten(&items, &mut of_fpt);
            items
        }
    };
    let of_ours = flat_after(&before, &paths);
    let lists = |flat| Lists {
        paths: paths.clone(),
        flat,
    };
    Some((lists(of_fpt), lists(of_ours)))
}

/// B18: what FastTagger leaves in the flat list when the paths become others. The keywords of the
/// paths that go leave it, but those that a path that stays holds; then come those of the new paths.
/// What comes from no path stays.
fn flat_after(before: &Lists, paths: &[String]) -> Vec<String> {
    let parts = |these: &[String], those: &[String]| -> Vec<String> {
        let only: Vec<String> = these.iter().filter(|path| !those.contains(path)).cloned().collect();
        let mut parts = Vec::new();
        flatten(&only, &mut parts);
        parts
    };
    let stay = parts(paths, &[]);
    let gone = parts(&before.paths, paths);
    let mut flat = before.flat.clone();
    flat.retain(|keyword| !gone.contains(keyword) || stay.contains(keyword));
    for keyword in parts(paths, &before.paths) {
        push(&mut flat, &keyword);
    }
    flat
}

/// What the two choosers make of the photo's values.
fn chosen(case: &Case) -> Option<(Lists, Lists)> {
    let Some(Action::Chosen(choice)) = case.action() else {
        return None;
    };
    Some((chosen_in_fpt(case, choice)?, chosen_in_ours(case, choice)?))
}

/// FPT's chooser, by B3, B6, B7, B9, B12 to B18.
fn chosen_in_fpt(case: &Case, choice: &Choice) -> Option<Lists> {
    let library = case.library.as_ref();
    let before = lists_before(case)?;
    let is_keyword = |n: &usize| library.nodes[*n].kind == Entry::Keyword;
    let keywords = |n: usize| -> Vec<usize> { library.chain(n).into_iter().filter(is_keyword).collect() };
    let mut ticked = vec![false; library.nodes.len()];
    // B17: no box is ticked where the photos differ.
    let held: &[String] = match (case.differing, case.is_hierarchical()) {
        (true, _) => &[],
        (false, true) => &before.paths,
        (false, false) => &before.flat,
    };
    let mut in_none: Vec<&String> = Vec::new();
    // B14: opening ticks the keyword of each path, also by a synonym, and the keywords above it; in
    // a flat field the keywords of that name alone.
    for value in held {
        let parts: Vec<&str> = value.split('|').collect();
        let is_part = |(n, part): (&usize, &&str)| {
            let entry = &library.nodes[*n];
            entry.text == *part || entry.synonyms.iter().any(|synonym| synonym == part)
        };
        let is_value = |n: &usize| match case.is_hierarchical() {
            true => keywords(*n).len() == parts.len() && keywords(*n).iter().zip(&parts).all(is_part),
            false => library.nodes[*n].text == *value,
        };
        let found: Vec<usize> = (0..ticked.len()).filter(is_keyword).filter(is_value).collect();
        if found.is_empty() {
            in_none.push(value);
        }
        for n in found {
            match case.is_hierarchical() {
                true => keywords(n).into_iter().for_each(|above| ticked[above] = true),
                false => ticked[n] = true,
            }
        }
    }
    // B3 and B7: the options tick what is above a box when it is ticked.
    for names in &choice.ticked {
        let node = node_of(library, names);
        for above in library.chain(node) {
            let by_option = match library.nodes[above].kind {
                Entry::Category => choice.options.categories,
                _ => choice.options.parents,
            };
            ticked[above] |= above == node || by_option;
        }
    }
    for names in &choice.unticked {
        ticked[node_of(library, names)] = false;
    }
    let mut values = Vec::new();
    if case.is_hierarchical() {
        for root in &library.roots {
            ticked_paths(library, &ticked, choice.options.synonyms, *root, "", &mut values);
        }
        // B14 and B16: the values in no list, with the paths above them.
        for path in in_none {
            let ends = path.match_indices('|').map(|(at, _)| at).chain([path.len()]);
            ends.filter_map(|end| path.get(..end))
                .for_each(|path| push(&mut values, path));
        }
    } else {
        let listed = library.in_order().into_iter().filter(|n| ticked[*n]);
        listed.for_each(|n| push(&mut values, &library.nodes[n].text));
        in_none.into_iter().for_each(|value| push(&mut values, value));
    }
    // B9: the keywords of the + field, at the end.
    let plus = typed_items(&choice.plus);
    if !case.is_hierarchical() {
        flatten(&plus, &mut values);
        return Some(Lists {
            paths: before.paths,
            flat: values,
        });
    }
    plus.iter().for_each(|path| push(&mut values, path));
    let mut lists = if case.differing {
        before
    } else {
        // B18: the flat list is replaced.
        Lists {
            paths: Vec::new(),
            flat: Vec::new(),
        }
    };
    values.iter().for_each(|path| push(&mut lists.paths, path));
    flatten(&values, &mut lists.flat);
    Some(lists)
}

/// B12 and B6: for each ticked box, the path of the ticked boxes above it and itself; behind it and
/// all that is below it, the same with each synonym in its place.
fn ticked_paths(library: &Library, ticked: &[bool], synonyms: bool, node: usize, above: &str, paths: &mut Vec<String>) {
    let entry = &library.nodes[node];
    let below = |above: &str, paths: &mut Vec<String>| {
        for child in &entry.children {
            ticked_paths(library, ticked, synonyms, *child, above, paths);
        }
    };
    if !ticked[node] {
        return below(above, paths);
    }
    let more: &[String] = if synonyms { &entry.synonyms } else { &[] };
    for name in std::iter::once(&entry.text).chain(more) {
        let path = match above {
            "" => name.clone(),
            _ => format!("{above}|{name}"),
        };
        push(paths, &path);
        below(&path, paths);
    }
}

/// FastTagger's chooser, by the same rows and B15: only what was touched changes.
fn chosen_in_ours(case: &Case, choice: &Choice) -> Option<Lists> {
    let library = case.library.as_ref();
    let before = lists_before(case)?;
    let is_keyword = |n: &usize| library.nodes[*n].kind == Entry::Keyword;
    let names = |nodes: &[usize]| -> Vec<&str> { nodes.iter().map(|n| library.nodes[*n].text.as_str()).collect() };
    let mut ticked: BTreeSet<usize> = BTreeSet::new();
    for tick in &choice.ticked {
        let node = node_of(library, tick);
        ticked.insert(node);
        if choice.options.parents {
            ticked.extend(library.chain(node).into_iter().filter(is_keyword));
        }
    }
    let unticked: BTreeSet<usize> = choice.unticked.iter().map(|names| node_of(library, names)).collect();
    let held: &[String] = match (case.differing, case.is_hierarchical()) {
        (true, _) => &[],
        (false, true) => &before.paths,
        (false, false) => &before.flat,
    };
    let mut values = Vec::new();
    let mut in_none = Vec::new();
    // The boxes that are ticked: what the photos hold and what was ticked, but what was unticked.
    let mut boxes: BTreeSet<usize> = BTreeSet::new();
    for value in held {
        // B14: by its full path, or as a keyword written below unticked ones.
        let nodes = library.nodes_of(value, case.is_hierarchical());
        if nodes.is_empty() {
            in_none.push(value);
        } else if !nodes.iter().all(|n| unticked.contains(n)) {
            push(&mut values, value);
        }
        nodes.iter().for_each(|n| {
            ticked.remove(n);
            if !unticked.contains(n) {
                boxes.insert(*n);
            }
        });
    }
    boxes.extend(&ticked);
    // B6, B7, B12: for each newly ticked keyword, in list order, the path of the ticked keywords
    // above it and itself, with the categories above it when they are included.
    for node in library.in_order().into_iter().filter(|n| ticked.contains(n)) {
        if !case.is_hierarchical() {
            push(&mut values, &library.nodes[node].text);
            continue;
        }
        let of_category = |n: &usize| *n == node || (choice.options.categories && !is_keyword(n));
        for end in library.chain(node).into_iter().filter(of_category) {
            let in_path = |n: &usize| *n == end || boxes.contains(n) || (choice.options.categories && !is_keyword(n));
            let parts: Vec<usize> = library.chain(end).into_iter().filter(in_path).collect();
            push(&mut values, &names(&parts).join("|"));
            for (at, part) in parts.iter().enumerate().filter(|_| choice.options.synonyms) {
                for synonym in &library.nodes[*part].synonyms {
                    let mut with_synonym = names(&parts);
                    with_synonym[at] = synonym;
                    push(&mut values, &with_synonym.join("|"));
                }
            }
        }
    }
    // The + field: what was in no list, and what was typed.
    let held_in_none: Vec<&String> = in_none.clone();
    in_none.into_iter().for_each(|value| push(&mut values, value));
    for value in typed_items(&choice.plus) {
        // In a flat field a path that was newly typed is its single keywords, as FPT writes it; one
        // that the field held stays as it is (SPEC.md §7.4: never silently normalised).
        if !case.is_hierarchical() && !held_in_none.contains(&&value) {
            flatten(&[value], &mut values);
        } else {
            push(&mut values, &value);
        }
    }
    if !case.is_hierarchical() {
        return Some(Lists {
            paths: before.paths,
            flat: values,
        });
    }
    let mut paths = if case.differing {
        before.paths.clone()
    } else {
        Vec::new()
    };
    values.iter().for_each(|path| push(&mut paths, path));
    let flat = flat_after(&before, &paths);
    Some(Lists { paths, flat })
}

fn one_text<'a>(values: &[&'a MetadataValue]) -> Option<&'a str> {
    match values {
        [MetadataValue::Scalar(text)] => Some(text),
        _ => None,
    }
}

/// The items of a list tag that is there once. The oracle shows a list of one item as a text.
fn one_list(values: &[&MetadataValue]) -> Option<Vec<String>> {
    match values {
        [MetadataValue::Scalar(text)] => Some(vec![text.clone()]),
        [MetadataValue::OrderedList(items)] => Some(items.clone()),
        _ => None,
    }
}

fn values_of<'a>(snapshot: &'a Snapshot, group: &str, name: &str) -> Vec<&'a MetadataValue> {
    let tag = TagId::new(group, name);
    let of_tag = snapshot.occurrences.iter().filter(|o| o.tag == tag);
    of_tag.map(|o| &o.value).collect()
}

fn text_of<'a>(snapshot: &'a Snapshot, group: &str, name: &str) -> Option<&'a str> {
    one_text(&values_of(snapshot, group, name))
}

fn list_of(snapshot: &Snapshot, group: &str, name: &str) -> Option<Vec<String>> {
    one_list(&values_of(snapshot, group, name))
}

// ---------------------------------------------------------------------------------------------
// One photo of one step

/// What the user did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Typed or pasted into the field.
    Typed(String),
    /// Chosen in the chooser on the field.
    Chosen(Choice),
}

/// What the user did in the chooser. A keyword is named by its path from the top of the list
/// (`[category]`), or by the end of that path.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Choice {
    pub options: Options,
    pub ticked: Vec<Vec<String>>,
    pub unticked: Vec<Vec<String>>,
    /// Typed into the `+` field.
    pub plus: String,
}

/// One dataset of an IPTC block: its record and number, and its bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dataset {
    pub number: (u8, u8),
    pub value: Vec<u8>,
}

/// The datasets of a photo's IPTC block, in their order. This test's own reading: the photos of the
/// runs hold short datasets in one block, and anything else fails.
fn datasets_of(photo: &[u8]) -> Vec<Dataset> {
    const BLOCK: &[u8] = b"8BIM\x04\x04\0\0";
    let structure = jpeg::inspect(photo);
    let is_photoshop = |segment: &&jpeg::Segment| segment.class == jpeg::SegmentClass::PhotoshopIrb;
    let Some(segment) = structure.segments.iter().find(is_photoshop) else {
        return Vec::new();
    };
    let content = &photo[segment.offset as usize..(segment.offset + segment.length) as usize];
    let Some(at) = content.windows(BLOCK.len()).position(|window| window == BLOCK) else {
        return Vec::new();
    };
    let block = &content[at + BLOCK.len()..];
    let length = u32::from_be_bytes([block[0], block[1], block[2], block[3]]) as usize;
    let mut rest = &block[4..4 + length];
    let mut datasets = Vec::new();
    while let [0x1c, record, number, high @ 0..0x80, low, more @ ..] = rest {
        let (value, behind) = more.split_at(usize::from(u16::from_be_bytes([*high, *low])));
        datasets.push(Dataset {
            number: (*record, *number),
            value: value.to_vec(),
        });
        rest = behind;
    }
    assert!(rest.is_empty(), "an IPTC block that this test does not read");
    datasets
}

/// One photo of one step: before it, as FPT left it, and as FastTagger left it.
#[derive(Clone)]
pub struct Case {
    pub id: String,
    /// What was done: to one field, or to several, one after the other.
    pub actions: Vec<Action>,
    /// Several photos were selected, and they differ in the field.
    pub differing: bool,
    /// The tags that the edits name: those of each field, and those of its flat field.
    pub tags: Vec<String>,
    /// Whether FastTagger wrote the photo. Otherwise the edit would have changed nothing.
    pub written: bool,
    /// An XMP sidecar lay beside the photo in the run. FastTagger refuses such a photo (an INTENTIONAL_DIFFERENCE: FPT does not see a sidecar), so
    /// the photo is compared without it.
    pub sidecar: bool,
    /// The toolkit note of a backend that rewrites whole packets (the oracle). `None` for the
    /// native one.
    pub whole_packets: Option<String>,
    /// The keyword lists that the chooser showed.
    pub library: Arc<Library>,
    pub before: Snapshot,
    pub ours: Snapshot,
    pub fpt: Snapshot,
    /// The IPTC block of the three photos, byte for byte.
    pub datasets_of_before: Vec<Dataset>,
    pub datasets_of_ours: Vec<Dataset>,
    pub datasets_of_fpt: Vec<Dataset>,
    pub bytes_of_ours: Arc<Vec<u8>>,
    pub bytes_of_fpt: Arc<Vec<u8>>,
    /// What differs outside of the XMP and IPTC containers.
    pub structure: Vec<String>,
}

impl Case {
    fn is_native(&self) -> bool {
        self.whole_packets.is_none()
    }

    /// The action of a step that did one thing.
    fn action(&self) -> Option<&Action> {
        match self.actions.as_slice() {
            [action] => Some(action),
            _ => None,
        }
    }

    /// Whether the edit is one of the hierarchical field, which the settings pair with a flat one.
    fn is_hierarchical(&self) -> bool {
        let first = self.tags.first();
        first.is_some_and(|tag| tag.to_uppercase().ends_with(":HIERARCHICALSUBJECT"))
    }

    /// Whether the hierarchical field was emptied.
    fn empties_paths(&self) -> bool {
        let emptied = Action::Typed(String::new());
        self.is_hierarchical() && self.action() == Some(&emptied)
    }

    /// Whether the edit names an IPTC tag.
    fn names_iptc(&self) -> bool {
        self.tags.iter().any(|tag| tag.to_uppercase().starts_with("IPTC:"))
    }

    /// Whether the edit names the flat field, or any other tag that can make an IPTC block.
    fn names_keywords(&self) -> bool {
        self.names_iptc() || self.tags.iter().any(|tag| tag.eq_ignore_ascii_case("MWG:Keywords"))
    }

    /// Whether the edit writes to an IPTC block: one that the photo had, or a new one (a keyword edit makes the block, as in FPT).
    fn edits_iptc(&self) -> bool {
        let block = self.before.has_family("IPTC") || self.ours.has_family("IPTC");
        self.names_iptc() || (self.names_keywords() && block)
    }

    /// No IPTC block before, and none that FastTagger made.
    fn has_no_block(&self) -> bool {
        !self.before.has_family("IPTC") && !self.ours.has_family("IPTC")
    }

    /// The rules that the differences between the two photos need, and what is wrong: a difference
    /// that not exactly one rule of this fixture allows, and a rule of this fixture that nothing
    /// needs. (So where a rule says that FPT lost a value, FastTagger may not lose it too.)
    fn judge(&self) -> (BTreeSet<&'static str>, Vec<String>) {
        let starts = |start: &&str| self.id.starts_with(start);
        let of_fixture = |rule: &&Rule| rule.fixtures(self.is_native()).iter().any(starts);
        let rules: Vec<&'static Rule> = RULES.iter().filter(of_fixture).collect();
        let mut used = BTreeSet::new();
        let mut problems = Vec::new();
        for mismatch in shadow::compare(&self.fpt, &self.ours, Scope::Everything) {
            let allowing = rules.iter().filter(|rule| (rule.allows)(self, &mismatch));
            let names: Vec<&'static str> = allowing.map(|rule| rule.name).collect();
            if names.len() != 1 {
                let Mismatch {
                    family, group, name, ..
                } = mismatch;
                let (kind, id) = (mismatch.kind, &self.id);
                problems.push(format!("{id}: {family} {group}:{name}: {kind}, allowed by {names:?}"));
            }
            used.extend(names);
        }
        let not_needed = rules.iter().filter(|rule| !used.contains(rule.name));
        problems.extend(not_needed.map(|rule| format!("{}: the rule {} is not needed", self.id, rule.name)));
        problems.extend(unlike_the_rows(self));
        (used, problems)
    }
}

// ---------------------------------------------------------------------------------------------
// The comparison

/// Compares every case and reports each by its ID. Returns what is not allowed.
pub fn compare(cases: &[Case], writer: &str) -> Vec<String> {
    let mut problems = Vec::new();
    let mut photos_of: BTreeMap<&str, usize> = BTreeMap::new();
    let mut same = 0;
    for case in cases {
        let (used, of_case) = case.judge();
        problems.extend(of_case);
        problems.extend(case.structure.iter().map(|what| format!("{}: {what}", case.id)));
        for rule in &used {
            *photos_of.entry(rule).or_default() += 1;
        }
        same += usize::from(used.is_empty());
        let result = match used.is_empty() {
            true => "the tags that FPT wrote".to_string(),
            false => format!("by {}", used.into_iter().collect::<Vec<_>>().join(", ")),
        };
        let sidecar = if case.sidecar {
            " (without the sidecar of the run: with it, refused, D17)"
        } else {
            ""
        };
        report(&format!("CORPUS FPT {writer} {}: {result}{sidecar}", case.id));
    }
    for rule in RULES {
        // Every start of an ID stands for a fixture that is there, and so needs the rule.
        for start in rule.fixtures(writer == NATIVE) {
            if !cases.iter().any(|case| case.id.starts_with(start)) {
                problems.push(format!("the rule {} lists {start}, which is no fixture", rule.name));
            }
        }
        if let Some(photos) = photos_of.get(rule.name) {
            let rows = rule.rows.join(", ");
            report(&format!(
                "CORPUS FPT {writer} rule {} ({rows}): {photos} photos",
                rule.name
            ));
        }
    }
    report(&format!(
        "CORPUS FPT {writer}: {} photos compared: {same} with the tags that FPT wrote, {} with differences that a rule allows, {} problems",
        cases.len(),
        cases.len() - same,
        problems.len()
    ));
    problems
}

/// The control of the rules: each tag of the metadata that FastTagger wrote or kept is taken away,
/// doubled or changed, one at a time, and each of these must be a difference that no rule allows.
/// Returns how many were tried, and those that went unnoticed.
pub fn unnoticed(case: &Case) -> (usize, Vec<String>) {
    // The rules speak of these families only.
    let of_rules = |o: &&TagOccurrence| ["IPTC", "XMP", "MPF", shadow::IPTC_DIGEST].contains(&shadow::family_of(o));
    let only = |s: &Snapshot| Snapshot {
        occurrences: s.occurrences.iter().filter(of_rules).cloned().collect(),
    };
    let case = Case {
        before: only(&case.before),
        ours: only(&case.ours),
        fpt: only(&case.fpt),
        ..case.clone()
    };
    let ours = &case.ours;
    let allowed = |case: &Case| case.judge().1.is_empty();
    let mut tried = 0;
    let mut missed = Vec::new();
    if !allowed(&case) {
        missed.push(format!(
            "{}: the control needs a photo whose differences are allowed",
            case.id
        ));
    }
    let mut attempt = |changed: Snapshot, what: &str, tag: &TagId| {
        tried += 1;
        // The rules see the photo as the change left it.
        let damaged = Case {
            ours: changed,
            ..case.clone()
        };
        if allowed(&damaged) {
            missed.push(format!("{}: {tag} {what}", case.id));
        }
    };
    for (at, occurrence) in ours.occurrences.iter().enumerate() {
        let tag = &occurrence.tag;
        let mut without = ours.clone();
        without.occurrences.remove(at);
        attempt(without, "taken away", tag);
        let mut doubled = ours.clone();
        doubled.occurrences.push(occurrence.clone());
        attempt(doubled, "doubled", tag);
        // This one is computed from the block by the reader and is not stored.
        if tag.name == "CurrentIPTCDigest" {
            continue;
        }
        for (value, what) in changes_of(&occurrence.value) {
            let mut changed = ours.clone();
            changed.occurrences[at].value = value;
            attempt(changed, what, tag);
        }
    }
    for (family0, group, name) in [("IPTC", "IPTC", "Writer-Editor"), ("XMP", "XMP-dc", "Publisher")] {
        let mut more = ours.clone();
        more.occurrences.push(TagOccurrence {
            family0: family0.to_string(),
            tag: TagId::new(group, name),
            copy: 0,
            path: "JPEG".to_string(),
            value: MetadataValue::Scalar("another".to_string()),
            note_of: None,
        });
        attempt(more, "added", &TagId::new(group, name));
    }
    (tried, missed)
}

/// Other values, each with what was done to the value.
fn changes_of(value: &MetadataValue) -> Vec<(MetadataValue, &'static str)> {
    let mut changes = Vec::new();
    match value {
        MetadataValue::Scalar(text) => {
            changes.push((MetadataValue::Scalar(format!("{text}x")), "changed"));
            changes.push((MetadataValue::Scalar(String::new()), "emptied"));
        }
        MetadataValue::OrderedList(items) => {
            for at in 0..items.len() {
                let mut fewer = items.clone();
                fewer.remove(at);
                changes.push((MetadataValue::OrderedList(fewer), "with an item less"));
            }
            let mut more = items.clone();
            more.push("another".to_string());
            changes.push((MetadataValue::OrderedList(more), "with an item more"));
            let mut turned = items.clone();
            turned.reverse();
            if turned != *items {
                changes.push((MetadataValue::OrderedList(turned), "in another order"));
            }
        }
        MetadataValue::Structured(_) | MetadataValue::Unsupported(_) => {
            changes.push((MetadataValue::Scalar("another".to_string()), "changed"));
        }
    }
    changes
}

// ---------------------------------------------------------------------------------------------
// The same steps in FastTagger

/// A recorded run with FPT.
pub struct Run {
    pub id: &'static str,
    /// The SHA-256 of its settings export.
    pub export: &'static str,
    /// The keyword list that its chooser showed, where its settings name one.
    pub list: &'static str,
}

/// Does every recorded step of these runs in FastTagger and reads the photos with the oracle.
/// `recorded` describes the runs. Returns the cases, and the steps that are not comparable
/// ([`NOT_COMPARED`]): each was tried, and FastTagger refused it as it must.
pub fn cases(
    corpus: &Corpus,
    oracle: &ExifToolBackend,
    recorded: &toml::Value,
    runs: &[Run],
    lab: &dyn Fn() -> Lab,
) -> (Vec<Case>, Vec<&'static NotCompared>) {
    let mut cases = Vec::new();
    let mut not_compared = Vec::new();
    for run in runs {
        let lab = configured(corpus, lab(), run);
        let of_run = |step: &&toml::Value| step["run"].as_str() == Some(run.id) && is_write(step);
        let steps: Vec<&toml::Value> = recorded["fixture"]
            .as_array()
            .expect("the steps")
            .iter()
            .filter(of_run)
            .collect();
        // Photos that were selected together are edited together.
        let together = |a: &&toml::Value, b: &&toml::Value| {
            let same = |name: &str| a[name] == b[name];
            photos_of(a) > 1 && same("selection") && same("step") && same("user_input")
        };
        for group in steps.chunk_by(together) {
            let id = text(group[0], "id");
            assert_eq!(group.len(), photos_of(group[0]), "{id}: the photos of the selection");
            match NOT_COMPARED.iter().find(|one| one.id == id) {
                Some(one) => {
                    refused(corpus, recorded, &lab, group[0], one);
                    not_compared.push(one);
                }
                None => cases.extend(step(corpus, oracle, recorded, &lab, group)),
            }
        }
    }
    (cases, not_compared)
}

/// Whether this is a recorded write of a JPEG that [`cases`] repeats. The runs hold imports of
/// settings, too, and (runs G to I) writes that failed, writes of a PNG or a HEIC, and
/// rotations: [`is_other_step`] names them, and tests/corpus.rs takes them apart.
pub fn is_write(step: &toml::Value) -> bool {
    match step.get("kind").map(|kind| kind.as_str()) {
        None => true,
        Some(Some("settings")) => false,
        Some(Some(kind)) if OTHER_STEPS.contains(&kind) => false,
        Some(_) => unreachable!("{}: another kind of step", text(step, "id")),
    }
}

/// The kinds of recorded steps that are not repeated by [`cases`].
pub const OTHER_STEPS: [&str; 3] = ["failed_write", "other_format", "rotation"];

/// Whether this recorded step is of one of [`OTHER_STEPS`].
pub fn is_other_step(step: &toml::Value) -> bool {
    let kind = step.get("kind").and_then(toml::Value::as_str);
    kind.is_some_and(|kind| OTHER_STEPS.contains(&kind))
}

/// How many photos were selected for the step.
fn photos_of(step: &toml::Value) -> usize {
    let selection = text(step, "selection");
    let counts = [("one photo ", 1), ("two photos ", 2), ("three photos ", 3)];
    let found = counts.iter().find(|(start, _)| selection.starts_with(start));
    found
        .unwrap_or_else(|| unreachable!("{}: the selection", text(step, "id")))
        .1
}

fn text<'a>(table: &'a toml::Value, name: &str) -> &'a str {
    table[name]
        .as_str()
        .unwrap_or_else(|| unreachable!("the runs hold a text {name}"))
}

/// A lab with everything that the run's settings export holds, in place of FastTagger's defaults,
/// and with the keyword list of the run.
pub fn configured(corpus: &Corpus, mut lab: Lab, run: &Run) -> Lab {
    let file = lab.dir.path().join(format!("{}.xml", run.id));
    std::fs::write(&file, corpus.run_file(run.export).unwrap()).unwrap();
    let preview = import::preview(&file, None).unwrap();
    let choice = ImportChoice {
        fields: preview
            .fields
            .iter()
            .map(|field| (field.key.clone(), field.label.clone()))
            .collect(),
        replace_fields: true,
        abbreviations: preview.abbreviations.iter().map(|one| one.key.clone()).collect(),
        ..ImportChoice::default()
    };
    import::apply(&mut lab.engine, &preview, &choice).unwrap();
    if !preview.keyword_files.is_empty() {
        let list = corpus.by_id(run.list).expect("the keyword list of the run");
        let list = corpus.disposable_copy(list, lab.dir.path()).unwrap();
        let mut settings = lab.engine.settings().clone();
        settings.keyword_files = vec![KeywordFileSetting {
            path: list.to_str().expect("a temporary path").to_string(),
            active: true,
        }];
        let fields = lab.engine.fields().to_vec();
        lab.engine.save_configuration(fields, settings, "test").unwrap();
    }
    lab
}

/// What one step does to one field.
struct Edit {
    field: FieldDefinition,
    /// The tags of the field, and those of its flat field.
    tags: Vec<String>,
    action: Action,
}

/// What the user did in the step: to one field (`Title`), or to several (`Title, then …`).
fn edits_of(lab: &Lab, step: &toml::Value) -> Vec<Edit> {
    let id = text(step, "id");
    let labels: Vec<&str> = text(step, "field").split(", then ").collect();
    let tags: Vec<&str> = text(step, "field_tags").split("; ").collect();
    assert_eq!(labels.len(), tags.len(), "{id}: the fields");
    let edit = |(label, tags): (&&str, &&str)| {
        let field = lab.engine.fields().iter().find(|field| field.label == *label);
        let field = field.unwrap_or_else(|| unreachable!("{id}: the field")).clone();
        assert!(
            field.tags.join(", ") == *tags,
            "{id}: the imported field is not the one of the run"
        );
        let pair = field
            .flat_field
            .as_deref()
            .and_then(|id| lab.engine.fields().iter().find(|other| other.id == id));
        let pair = pair.iter().flat_map(|pair| &pair.tags);
        let input = text(step, "user_input");
        let action = match labels.len() {
            1 => action_of(id, input),
            // `typed "…" in Title and "…" in …`
            _ => {
                let (before, _) = input
                    .split_once(&format!("\" in {label}"))
                    .unwrap_or_else(|| unreachable!("{id}: the entry of the field"));
                let (_, typed) = before.rsplit_once('"').expect("the start of the entry");
                Action::Typed(unescaped(typed))
            }
        };
        Edit {
            tags: field.tags.iter().chain(pair).cloned().collect(),
            field,
            action,
        }
    };
    labels.iter().zip(&tags).map(edit).collect()
}

/// A disposable copy of the photo before the step, in a folder of its own: several steps begin with
/// the same photo.
fn photo_before(corpus: &Corpus, lab: &Lab, step: &toml::Value) -> PathBuf {
    let folder = lab.photos().join(text(step, "id"));
    std::fs::create_dir(&folder).unwrap();
    disposable(corpus, text(step, "source_sha256"), &folder)
}

/// A copy of the photo with this content. Photos that FPT left with the same bytes are in the
/// corpus once.
fn disposable(corpus: &Corpus, sha256: &str, folder: &Path) -> PathBuf {
    let fixture = corpus.fixtures.iter().find(|fixture| fixture.sha256 == sha256);
    let fixture = fixture.expect("the photo is in the corpus");
    corpus.disposable_copy(fixture, folder).unwrap()
}

/// One write step of a run, on the photos that were selected for it.
fn step(
    corpus: &Corpus,
    oracle: &ExifToolBackend,
    recorded: &toml::Value,
    lab: &Lab,
    group: &[&toml::Value],
) -> Vec<Case> {
    let first = group[0];
    let edits = edits_of(lab, first);
    let read = |photo: &Path| oracle.read(&Reading::of(photo).unwrap()).unwrap();
    let photos: Vec<PathBuf> = group.iter().map(|step| photo_before(corpus, lab, step)).collect();
    let read_before: Vec<(Snapshot, Vec<Dataset>)> = photos
        .iter()
        .map(|photo| (read(photo), datasets_of(&std::fs::read(photo).unwrap())))
        .collect();
    let sidecar = has_sidecar(recorded, first);
    if sidecar {
        refused_beside_a_sidecar(lab, &photos, &edits);
    }
    let mut unchanged = Vec::new();
    let mut is_staged = false;
    let mut differing = false;
    for edit in &edits {
        differing |= values_of_selection(lab, &photos, &edit.field.id).1;
        let staged = stage(lab, &photos, edit).unwrap();
        assert!(
            staged.not_staged.is_empty(),
            "{}: an edit was not staged",
            text(first, "id")
        );
        is_staged |= !staged.staged.is_empty();
        unchanged.extend(staged.unchanged);
    }
    let outcomes = if is_staged { lab.write().files } else { Vec::new() };

    let mut cases = Vec::new();
    for ((step, photo), (before, datasets_of_before)) in group.iter().zip(&photos).zip(read_before) {
        let id = text(step, "id");
        // By its name and its folder's: a path may be spelled in another way.
        let is_photo = |path: &str| {
            let name = |path: &Path| {
                let folder = path.parent().and_then(Path::file_name);
                (folder.map(|f| f.to_owned()), path.file_name().map(|f| f.to_owned()))
            };
            name(Path::new(path)) == name(photo)
        };
        let outcome = outcomes.iter().find(|(path, _)| is_photo(path));
        let outcome = outcome.map(|(_, outcome)| outcome);
        match outcome {
            Some(outcome) => {
                let kind = format!("{outcome:?}");
                let kind = kind.split(['(', '{']).next().unwrap_or("");
                assert!(
                    matches!(outcome, FileOutcome::Committed { .. }),
                    "{id}: the edit was not written: {kind}"
                );
            }
            None => {
                let (sha256, _) = fasttagger_core::fsops::sha256_file(photo).unwrap();
                assert!(
                    unchanged.iter().any(|path| is_photo(path)),
                    "{id}: the edit has no outcome"
                );
                assert_eq!(
                    sha256,
                    text(step, "source_sha256"),
                    "{id}: a photo that was not written changed"
                );
            }
        }
        let folder = lab.dir.path().join("of-fpt").join(id);
        std::fs::create_dir_all(&folder).unwrap();
        let of_fpt = disposable(corpus, text(step, "expected_sha256"), &folder);
        let [bytes_of_ours, bytes_of_fpt] = [photo, &of_fpt].map(|photo| std::fs::read(photo).unwrap());
        cases.push(Case {
            id: id.to_string(),
            actions: edits.iter().map(|edit| edit.action.clone()).collect(),
            differing,
            tags: edits.iter().flat_map(|edit| edit.tags.iter().cloned()).collect(),
            written: outcome.is_some(),
            sidecar,
            whole_packets: lab.engine.backend().rewrites_whole_packets(),
            library: lab.engine.library().library,
            before,
            ours: read(photo),
            fpt: read(&of_fpt),
            datasets_of_before,
            datasets_of_ours: datasets_of(&bytes_of_ours),
            datasets_of_fpt: datasets_of(&bytes_of_fpt),
            structure: jpeg::compare(
                &jpeg::inspect(&bytes_of_fpt),
                &jpeg::inspect(&bytes_of_ours),
                &[jpeg::Container::Xmp, jpeg::Container::Iptc],
            ),
            bytes_of_ours: Arc::new(bytes_of_ours),
            bytes_of_fpt: Arc::new(bytes_of_fpt),
        });
    }
    cases
}

/// A step that FastTagger refuses: as [`NOT_COMPARED`] says, with the photo left as it was.
fn refused(corpus: &Corpus, recorded: &toml::Value, lab: &Lab, step: &toml::Value, expected: &NotCompared) {
    let id = expected.id;
    assert!(!has_sidecar(recorded, step), "{id}: a sidecar is another reason");
    let photos = [photo_before(corpus, lab, step)];
    for edit in edits_of(lab, step) {
        let staged = stage(lab, &photos, &edit);
        if expected.refusal == RefusalCode::UnverifiedMapping {
            let refusal = edit.field.writable().expect_err("the field can be edited now");
            assert_eq!(refusal.code, RefusalCode::UnverifiedMapping, "{id}");
            assert!(staged.is_err(), "{id}: an edit was staged");
        } else {
            // Refused when it is staged, or staged and refused by the plan of the write.
            let report = staged.unwrap_or_else(|_| unreachable!("{id}: the field can be edited"));
            let as_expected =
                |reason: &Reason| matches!(reason, Reason::Refused(refusal) if refusal.code == expected.refusal);
            if report.staged.is_empty() {
                assert_eq!(report.not_staged.len(), photos.len(), "{id}: each photo is refused");
                assert!(
                    report.not_staged.iter().all(|(_, reason)| as_expected(reason)),
                    "{id}: another reason"
                );
            } else {
                let outcomes = lab.write().files;
                assert_eq!(outcomes.len(), photos.len(), "{id}: each photo has an outcome");
                let refused = |(_, outcome): &(String, FileOutcome)| matches!(outcome, FileOutcome::Refused(refusal) if refusal.code == expected.refusal);
                assert!(
                    outcomes.iter().all(refused),
                    "{id}: the write is refused for another reason"
                );
            }
        }
    }
    let (sha256, _) = fasttagger_core::fsops::sha256_file(&photos[0]).unwrap();
    assert_eq!(sha256, text(step, "source_sha256"), "{id}: a refused photo changed");
    let left: Vec<String> = lab.engine.pending().unwrap().into_iter().map(|op| op.id).collect();
    lab.engine.discard(&left).unwrap();
}

/// The entry that the user typed or pasted in a recorded step.
pub fn typed_entry(step: &toml::Value) -> String {
    let id = text(step, "id");
    match action_of(id, text(step, "user_input")) {
        Action::Typed(typed) => typed,
        Action::Chosen(_) => unreachable!("{id}: a choice in the chooser"),
    }
}

/// What the runs say that the user did: `typed "…"`, `pasted …, clipboard text "…"`, where `\n` and
/// `\r` are line breaks; `emptied (…)`; or a choice in the chooser.
fn action_of(id: &str, input: &str) -> Action {
    if input.starts_with("emptied (") {
        return Action::Typed(String::new());
    }
    if input.starts_with("right-click in the field opens the chooser") {
        return Action::Chosen(choice_of(id, input));
    }
    let (_, rest) = input
        .split_once('"')
        .unwrap_or_else(|| unreachable!("{id}: what was typed"));
    let (typed, _) = rest.rsplit_once('"').expect("the end of what was typed");
    Action::Typed(unescaped(typed))
}

fn unescaped(typed: &str) -> String {
    typed.replace("\\n", "\n").replace("\\r", "\r")
}

/// A choice in the chooser, in clauses: `options ticked: …`, `tick PARENT > KEYWORD (a note)`,
/// `untick ONE and OTHER`, `type '…' in the + field`. The other clauses say what was seen.
fn choice_of(id: &str, input: &str) -> Choice {
    let mut choice = Choice::default();
    let mut rest = input.to_string();
    if let Some((before, typed)) = input.split_once("type '") {
        let (typed, after) = typed
            .split_once("' in the + field")
            .unwrap_or_else(|| unreachable!("{id}: the + field"));
        choice.plus = typed.to_string();
        rest = format!("{before}{after}");
    }
    let names = |path: &str| path.split(" > ").map(str::to_string).collect::<Vec<String>>();
    for clause in rest.split([';', ',']).map(str::trim) {
        let clause = clause.split(" (").next().unwrap_or("");
        match clause.split_once(' ') {
            Some(("tick", "nothing")) => {}
            Some(("tick", path)) => choice.ticked.push(names(path)),
            Some(("untick", paths)) => choice.unticked.extend(paths.split(" and ").map(names)),
            _ => {}
        }
    }
    let untouched = choice.ticked.is_empty() && choice.unticked.is_empty() && choice.plus.is_empty();
    let says_so = input.contains("; nothing touched") || input.contains("; nothing ticked or unticked");
    assert_eq!(untouched, says_so, "{id}: what was done in the chooser");
    if let Some((_, options)) = input.split_once("options ticked: ") {
        for option in options.split(';').next().unwrap_or("").split(", ") {
            match option {
                "none" => {}
                "Include Parent Keywords" => choice.options.parents = true,
                "Include Parent [Categories]" => choice.options.categories = true,
                "Include {Synonyms}" => choice.options.synonyms = true,
                _ => unreachable!("{id}: another option"),
            }
        }
    } else {
        assert!(input.contains(" all unticked"), "{id}: the options of the chooser");
    }
    choice
}

/// The node of the list that the runs name by its path from the top, or by the end of it.
fn node_of(library: &Library, names: &[String]) -> usize {
    let name = |n: usize| match library.nodes[n].kind {
        Entry::Category => format!("[{}]", library.nodes[n].text),
        _ => library.nodes[n].text.clone(),
    };
    let chain = |n: usize| -> Vec<String> { library.chain(n).into_iter().map(name).collect() };
    let nodes: Vec<usize> = (0..library.nodes.len())
        .filter(|n| chain(*n).ends_with(names))
        .collect();
    let [node] = nodes.as_slice() else {
        unreachable!("the keyword of the chooser is in the list {} times", nodes.len());
    };
    *node
}

/// The values that the photos have in common in a list field, whether they differ, and whether
/// the field is hierarchical.
fn values_of_selection(lab: &Lab, photos: &[PathBuf], field_id: &str) -> (Vec<String>, bool, bool) {
    let view = lab.engine.view_selection(photos, &|| false, &mut |_| {}).unwrap();
    let view = view.expect("the selection");
    let field = view.fields.into_iter().find(|field| field.field_id == field_id);
    let field = field.expect("the field");
    (field.common, field.mixed, field.hierarchical)
}

/// Stages the edit as the window does it.
fn stage(lab: &Lab, photos: &[PathBuf], edit: &Edit) -> fasttagger_core::Result<StageReport> {
    let field_id = &edit.field.id;
    let choice = match &edit.action {
        Action::Typed(typed) => {
            return lab.engine.stage(&StageRequest {
                files: photos.to_vec(),
                field_id: field_id.clone(),
                text: typed.clone(),
            });
        }
        Action::Chosen(choice) => choice,
    };
    let library = lab.engine.library().library;
    let (common, mixed, hierarchical) = values_of_selection(lab, photos, field_id);
    let mut chooser = Chooser::open(&library, &common, hierarchical, choice.options);
    for names in &choice.ticked {
        let node = node_of(&library, names);
        assert!(!chooser.checked[node], "the keyword was not ticked yet");
        chooser.toggle(&library, node);
    }
    for names in &choice.unticked {
        let node = node_of(&library, names);
        // FPT ticks parents, and keywords by their synonyms, that FastTagger leaves open (FPT's chooser ticks more boxes than FastTagger's).
        if chooser.checked[node] {
            chooser.toggle(&library, node);
        }
    }
    chooser.extra = format!("{} {}", chooser.extra, choice.plus);
    let values = chooser.values(&library);
    let actions = if mixed {
        let added: Vec<String> = values.iter().filter(|v| !common.contains(v)).cloned().collect();
        let removed: Vec<String> = common.iter().filter(|v| !values.contains(v)).cloned().collect();
        let append = (!added.is_empty()).then_some(EditAction::Append(added));
        let remove = (!removed.is_empty()).then_some(EditAction::Remove(removed));
        append.into_iter().chain(remove).collect()
    } else if values.is_empty() {
        vec![EditAction::Clear]
    } else {
        vec![EditAction::Set(FieldValue::List(values))]
    };
    lab.engine
        .stage_actions(photos, field_id, &actions, &library.fingerprint)
}

/// Whether a sidecar lay beside the photo of this step, as the run's list of its files says.
fn has_sidecar(runs: &toml::Value, step: &toml::Value) -> bool {
    let of_step = |run: &&toml::Value| run["id"] == step["run"];
    let run = runs["run"]
        .as_array()
        .expect("the runs")
        .iter()
        .find(of_step)
        .expect("the run of the step");
    let (photo, _) = text(step, "work_file").split_once(" (").expect("the photo of the step");
    let name = photo.rsplit('/').next().unwrap_or(photo);
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    let files = run["start_files"].as_array().expect("the files of the run");
    files
        .iter()
        .filter_map(toml::Value::as_str)
        .any(|file| file.starts_with(&format!("{stem}.xmp = ")))
}

/// D17: with the sidecar, the edit is refused, and the photo and the sidecar stay as they are. The
/// sidecar is then moved out of the way.
fn refused_beside_a_sidecar(lab: &Lab, photos: &[PathBuf], edits: &[Edit]) {
    for (photo, edit) in photos
        .iter()
        .flat_map(|photo| edits.iter().map(move |edit| (photo, edit)))
    {
        let before = std::fs::read(photo).unwrap();
        let sidecar = photo.with_extension("xmp");
        std::fs::write(&sidecar, "a sidecar").unwrap();
        let staged = stage(lab, std::slice::from_ref(photo), edit).unwrap();
        let refused = if staged.staged.is_empty() {
            staged.not_staged.len() == 1
        } else {
            let outcome = lab.write().files.remove(0).1;
            matches!(outcome, FileOutcome::Refused(refusal) if refusal.code == RefusalCode::AssociatedSidecar)
        };
        assert!(refused, "a photo with a sidecar was not refused");
        assert!(std::fs::read(photo).unwrap() == before, "a refused photo changed");
        assert_eq!(std::fs::read(&sidecar).unwrap(), b"a sidecar");
        let left: Vec<String> = lab.engine.pending().unwrap().into_iter().map(|op| op.id).collect();
        lab.engine.discard(&left).unwrap();
        // Beside the photos' folder, on their disk: a rename across volumes fails.
        std::fs::rename(&sidecar, lab.dir.beside().join("sidecar.txt")).unwrap();
    }
}
