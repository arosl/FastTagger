//! The shadow comparison (SPEC.md §10.10, §17.2): what a metadata backend reads and writes,
//! held against the ExifTool oracle.
//!
//! - **Reads:** [`Shadow::reads`] compares the subject's snapshot of a file with the oracle's
//!   physical read of the same file.
//! - **Writes:** [`Shadow::writes`] makes one plan per file and edit, from the oracle's reading,
//!   and has both backends prepare it. The oracle reads both prepared files. The two reads are
//!   compared with each other, each with the footprint of the plan, and each file with its source
//!   through the JpegInspector.
//! - **Refusals:** a backend accepts an edit when it prepares a file that passes the verification
//!   of the transaction (the footprint and the JpegInspector); anything else refuses the write.
//!   A file or an edit that only one of the two accepts is listed and is a difference. What both
//!   refuse is listed by its reason: the transaction writes neither file. Both fail the
//!   verification in the same way only when every violation is the same; a violation that only
//!   one of two failing files has is a difference. The files are compared all the same.
//!
//! **What is compared** is named by a [`Scope`]. A family of tags outside it is left out by its
//! name and counted in the report, never silently. Derived values (composites, the oracle's own
//! messages, the file system's attributes) are in no scope.
//!
//! **Order.** The order of the items of a list, and the order of several occurrences of one tag
//! at one place in the file. The oracle numbers such occurrences in their order and leaves the
//! last one without a number (observed; `shadow.rs` of the tests pins it). The numbers themselves
//! are not compared: they count over all groups. The order of *different* tags is not in the
//! oracle's answer, so it cannot be compared here; the bytes inside the containers are compared
//! elsewhere (SPEC.md §9.3). The oracle's answer does not say either whether
//! an XMP list is a bag, a sequence or a set of alternatives.
//!
//! **Allowed differences** are the named [`RULES`], each with a fixture. Any other difference
//! fails, and so does a run that compared nothing.
//!
//! **Reports** hold counts, names of tags and names of synthetic profiles. The values are never
//! put into them, nor is a path or the text of an error (it may name a file).

use super::oracle::ExifToolBackend;
use super::{corpus, profiles};
use fasttagger_core::commit::{self, BackendDiagnostics, MetadataBackend, PrepareRequest, Reading};
use fasttagger_core::inspect::{self, Structure};
use fasttagger_core::model::{Error, ErrorKind, MetadataValue, NOT_DECODED, NOTES, Result, Snapshot, TagOccurrence};
use fasttagger_core::plan::{
    self, FieldDefinition, FileFacts, PHYSICAL_TAGS, PhysicalTag, PlanState, PlannedOperation, TagKind,
};
use serde_json::Value as Json;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------------------------------------
// The allowed differences

/// A difference from the oracle that is allowed, by a name, on evidence.
#[derive(Clone, Copy)]
pub struct Rule {
    /// Cited by `docs/CAPABILITIES.md`.
    pub name: &'static str,
    pub why: &'static str,
    /// The synthetic profile on which the rule must be needed. A rule that its fixture does not
    /// need fails the comparison.
    pub fixture: &'static str,
    pub allows: fn(&Finding<'_>) -> bool,
}

/// The one list of allowed differences (SPEC.md §17.2). A rule is added with the change that needs it,
/// and its name starts with the family that it is about.
pub const RULES: &[Rule] = &[
    Rule {
        name: "iptc-list-of-one",
        why: "the oracle shows a list of one dataset as a text; a list is a list whatever it holds (§4.1)",
        fixture: "iptc",
        allows: |f| {
            let same = |oracle: &str, subject: &str| oracle == subject;
            iptc_read(f).is_some_and(|m| items_differ_as(m, same))
        },
    },
    Rule {
        name: "iptc-date-as-stored",
        why: "the oracle puts colons into dates and times; the value is what is stored (§4.5)",
        fixture: "iptc-dates",
        allows: |f| {
            const DATES: [&str; 11] = [
                "DateSent",
                "TimeSent",
                "ReleaseDate",
                "ReleaseTime",
                "ExpirationDate",
                "ExpirationTime",
                "ReferenceDate",
                "DateCreated",
                "TimeCreated",
                "DigitalCreationDate",
                "DigitalCreationTime",
            ];
            let bare = |text: &str| text.replace([':', '-'], "");
            let same = |oracle: &str, subject: &str| bare(oracle) == bare(subject);
            iptc_read(f).is_some_and(|m| DATES.contains(&m.name) && items_differ_as(m, same))
        },
    },
    Rule {
        name: "iptc-nul-in-text",
        why: "the oracle's answer leaves NUL characters out; the value is what is stored (§4.5)",
        fixture: "iptc-odd-text",
        allows: |f| {
            let same = |oracle: &str, subject: &str| oracle == subject.replace('\0', "");
            iptc_read(f).is_some_and(|m| items_differ_as(m, same))
        },
    },
    Rule {
        name: "iptc-undecoded-text",
        why: "text that is not in the coding of its block is not decoded; the oracle shows question marks",
        fixture: "iptc-other-character-set",
        allows: |f| iptc_read(f).is_some_and(|m| undecoded(m, "text ") && oracle_shows(m, "?")),
    },
    Rule {
        name: "iptc-odd-number",
        why: "a number of no bytes or of more than eight is not decoded; the oracle shows 0 or the bytes",
        fixture: "iptc-numbers",
        allows: |f| iptc_read(f).is_some_and(|m| undecoded(m, "a number of ")),
    },
    Rule {
        name: "iptc-unnamed-dataset",
        why: "a dataset without a name is shown as a text when it is one; the oracle guesses a number",
        fixture: "iptc-unnamed-datasets",
        allows: |f| {
            let binary = |value: &MetadataValue| matches!(value, MetadataValue::Unsupported(w) if w.starts_with("binary data, "));
            iptc_read(f).is_some_and(|m| {
                let mut pairs = m.oracle.iter().zip(&m.subject);
                m.name.starts_with("IPTC_")
                    && m.oracle.len() == m.subject.len()
                    && pairs.all(|(oracle, subject)| oracle == subject || binary(subject))
            })
        },
    },
    Rule {
        name: "iptc-unknown-record",
        why: "the datasets of every record are shown; the oracle leaves out a record that it does not know",
        fixture: "iptc-unnamed-datasets",
        allows: |f| iptc_read(f).is_some_and(|m| m.name.starts_with("IPTC_Record") && m.oracle.is_empty()),
    },
    Rule {
        name: "iptc-subfiles",
        why: "the parts of the object data are occurrences of their own; the oracle makes a list of them",
        fixture: "iptc-binary",
        allows: |f| iptc_read(f).is_some_and(|m| m.name == "SubFile" && undecoded(m, "binary data, ")),
    },
    Rule {
        name: "iptc-not-decoded",
        why: "a container that cannot be accounted for to its last byte is one entry that says so (§4.5); the oracle gives what it finds in it",
        fixture: "iptc-extended-dataset",
        allows: |f| {
            let of_the_block = |m: &Mismatch<'_>| ["IPTC", IPTC_DIGEST].contains(&m.family) && m.subject.is_empty();
            mismatch(f, Step::Read).is_some_and(of_the_block) && UNREAD_CONTAINERS.contains(&f.profile)
        },
    },
    Rule {
        name: "iptc-of-a-cut-file",
        why: "the oracle does not give the IPTC block of a photo that ends before its image does; the reader gives it",
        fixture: "cut-off",
        allows: |f| {
            let of_the_block = |m: &Mismatch<'_>| ["IPTC", IPTC_DIGEST].contains(&m.family) && m.oracle.is_empty();
            mismatch(f, Step::Read).is_some_and(of_the_block) && f.profile == "cut-off"
        },
    },
    Rule {
        name: "iptc-declares-utf8",
        why: "a block that declares nothing declares UTF-8 when its text is edited (§4.5)",
        fixture: "iptc-undeclared-utf8",
        allows: |f| {
            iptc_prepared(f).is_some_and(|m| {
                // (Each block that declares nothing, where there are several.)
                let added = m.oracle.is_empty() && plan::iptc_block(m.group).is_some();
                added
                    && (m.name == "CodedCharacterSet" && is_text(&m.subject, "\u{1b}%G")
                        || m.name == "EnvelopeRecordVersion" && is_text(&m.subject, "4"))
            })
        },
    },
    Rule {
        name: "iptc-block-bytes",
        why: "the same datasets in other places, and those that only one writer adds, have another MD5",
        fixture: "iptc-fields",
        allows: |f| iptc_prepared(f).is_some_and(|m| m.family == IPTC_DIGEST && m.kind == Kind::Value),
    },
    Rule {
        name: "iptc-several-digests",
        why: "of several digests each is renewed where it is, and no resource goes (§4.5); the oracle leaves one of them",
        fixture: "digest-doubled-last.jpg",
        allows: |f| {
            let is_one = |name: &str| profiles::digests_in_one_list().iter().any(|(n, _)| *n == name);
            iptc_prepared(f).is_some_and(|m| {
                let alike = m.subject.windows(2).all(|pair| pair[0] == pair[1]);
                let added = m.name == "IPTCDigest" && m.kind == Kind::Added && m.oracle.len() == 1;
                added && alike && is_one(f.profile)
            })
        },
    },
    Rule {
        name: "iptc-blocks-own-text",
        why: "of several IPTC blocks, +++ and --- change each block's own text (§4.1, §4.5); the oracle writes an IPTC tag into every block with one value, so its arguments cannot ask for that",
        fixture: "iptc-two-blocks-captions.jpg",
        allows: |f| {
            // (Of two lists, the oracle's warning is the reason: `jpeg-lists-apart`.)
            let is_one = profiles::two_blocks()
                .iter()
                .any(|(name, _)| *name == f.profile && !name.contains("lists"));
            let oracle_cannot = matches!(
                f.what,
                What::OneSided {
                    oracle_accepts: false,
                    refusal: Refused::Error(ErrorKind::Backend),
                    ..
                }
            );
            f.step == Step::Prepared && oracle_cannot && is_one
        },
    },
    Rule {
        name: "mpf-image-start",
        why: "a further image starts elsewhere in a file of another length; the footprint checks by how much",
        fixture: "preview.jpg",
        allows: |f| {
            mismatch(f, Step::Prepared)
                .is_some_and(|m| m.family == "MPF" && m.name == "MPImageStart" && m.kind == Kind::Value)
        },
    },
    Rule {
        name: "position-of-the-exif-block",
        why: "what the EXIF block gives the place of (a thumbnail, a strip) is elsewhere in a file where the block is; the footprint checks by how much it moved",
        fixture: "exif-behind-xmp",
        allows: |f| {
            let places = |values: &[&MetadataValue]| -> Option<Vec<i64>> {
                let numbers = values.iter().map(|value| match value {
                    MetadataValue::Scalar(text) => text.split(' ').map(|n| n.parse().ok()).collect(),
                    _ => None,
                });
                Some(numbers.collect::<Option<Vec<Vec<i64>>>>()?.concat())
            };
            mismatch(f, Step::Prepared).is_some_and(|m| {
                let names = ["ThumbnailOffset", "OtherImageStart", "StripOffsets"];
                let (Some(oracle), Some(subject)) = (places(&m.oracle), places(&m.subject)) else {
                    return false;
                };
                // All of them are as far from each other as the two blocks are.
                let apart: BTreeSet<i64> = oracle.iter().zip(&subject).map(|(o, s)| s - o).collect();
                m.family == "EXIF"
                    && names.contains(&m.name)
                    && m.kind == Kind::Value
                    && oracle.len() == subject.len()
                    && apart.len() == 1
            })
        },
    },
    Rule {
        name: "afcp-trailer-not-decoded",
        why: "an AFCP trailer is data after the image, which FastTagger shows as present and not decoded; the oracle reads the IPTC block in it (the photo is read-only)",
        fixture: "afcp.jpg",
        allows: |f| {
            iptc_read(f).is_some_and(|m| m.group == "IPTC2" && m.subject.is_empty() && m.place.contains("AFCP"))
        },
    },
    Rule {
        name: "iptc-record-not-completed",
        why: "a record that exists does not get a version dataset (§4.5); the oracle adds it",
        fixture: "iptc-other-records",
        allows: |f| {
            let version = iptc_prepared(f).is_some_and(|m| {
                ["EnvelopeRecordVersion", "NewsPhotoVersion"].contains(&m.name)
                    && m.subject.is_empty()
                    && is_text(&m.oracle, "4")
            });
            version || only_the_oracle_violates(f, "IPTC:IPTC:NewsPhotoVersion")
        },
    },
    Rule {
        name: "iptc-emptied-block",
        why: "a block with nothing but versions and the UTF-8 declaration goes with its last tag; the oracle keeps the envelope",
        fixture: "iptc-declared-utf8",
        allows: |f| {
            iptc_prepared(f).is_some_and(|m| {
                let names = ["CodedCharacterSet", "EnvelopeRecordVersion"];
                m.subject.is_empty() && (m.family == IPTC_DIGEST || names.contains(&m.name))
            })
        },
    },
    Rule {
        name: "iptc-emptied-record",
        why: "the version of a record stays when its last tag goes and the block stays (§4.5); the oracle removes it",
        fixture: "iptc-envelope",
        allows: |f| iptc_prepared(f).is_some_and(|m| m.name == "ApplicationRecordVersion" && m.oracle.is_empty()),
    },
    // The rules of the native EXIF reader. Their fixtures are the blocks that
    // `tests/exif.rs` assembles, besides the profile of the maker note.
    Rule {
        name: "exif-maker-note",
        why: "A maker note is opaque (SPEC.md §10.9): the reader lists it as present and not decoded, \
              with its size, as `MakerNote`. The oracle decodes it, or for a maker that it does \
              not know shows its text as `MakerNoteUnknownText`.",
        fixture: "exif-maker-note",
        allows: exif_maker_note,
    },
    Rule {
        name: "exif-embedded-structure",
        why: "An EXIF tag that holds another structure (XMP, IPTC, Photoshop resources, a colour \
              profile, printer settings, a sub-directory) is listed as present and not decoded. \
              The oracle decodes it into the group of that structure and shows no EXIF tag.",
        fixture: "exif-text-and-structures-le",
        allows: exif_embedded_structure,
    },
    Rule {
        name: "exif-not-decoded",
        why: "A value in a format that no table knows, a comment in the JIS character set, and a \
              place in the block that is no integer, are listed as present and not decoded. The \
              oracle drops the first (with a warning), reads some of them as another format, \
              decodes the second, and drops the third.",
        fixture: "exif-value-types-le",
        allows: exif_not_decoded,
    },
    Rule {
        name: "exif-damaged-block",
        why: "an EXIF block that cannot be read to its end has an entry that says so, besides what could be read; the oracle has a message",
        fixture: "exif-damaged",
        allows: |f| exif_read(f).is_some_and(|m| m.name == NOT_DECODED && m.kind == Kind::Added),
    },
    Rule {
        name: "xmp-date-format",
        why: "the reader gives a date as it is stored (ISO 8601), the oracle in EXIF's form",
        fixture: "xmp-formats",
        allows: |finding| explained(finding).contains("xmp-date-format"),
    },
    Rule {
        name: "xmp-number-format",
        why: "the reader gives a ratio, an APEX value or a GPS position as it is stored, the oracle a decimal number",
        fixture: "xmp-formats",
        allows: |finding| explained(finding).contains("xmp-number-format"),
    },
    Rule {
        name: "xmp-white-space",
        why: "the reader gives line ends and the white space of attributes as XML defines them, the oracle as written",
        fixture: "xmp-white-space",
        allows: |finding| explained(finding).contains("xmp-white-space"),
    },
    Rule {
        name: "xmp-binary",
        why: "the reader gives the stored base64 text, the oracle the length of what it stands for",
        fixture: "xmp-binary",
        allows: |finding| explained(finding).contains("xmp-binary"),
    },
    Rule {
        name: "xmp-empty-container",
        why: "the reader keeps an empty list or structure apart from an empty text, the oracle gives a text for both",
        fixture: "xmp-empty-values",
        allows: |finding| explained(finding).contains("xmp-empty-container"),
    },
    Rule {
        name: "xmp-doubled-list",
        why: "the reader keeps two lists of one name apart, the oracle merges them and loses items, not always the same",
        fixture: "xmp-doubled-list",
        allows: merged_lists,
    },
    Rule {
        name: "xmp-repeated-about",
        why: "the reader gives the resource that a description names each time, the oracle the same one once",
        fixture: "xmp-about",
        allows: |finding| {
            xmp_read(finding).is_some_and(|m| {
                let is_about = m.group == "XMP-rdf" && m.name == "About";
                is_about && m.oracle.len() == 1 && m.subject.iter().all(|value| m.oracle.contains(value))
            })
        },
    },
    Rule {
        name: "xmp-quiet-qualifier",
        why: "the reader gives the language or type of a value that is no language alternative, the oracle does not",
        fixture: "xmp-quiet-qualifiers",
        allows: |finding| {
            xmp_read(finding)
                .is_some_and(|m| m.oracle.is_empty() && (m.name.ends_with("Lang") || m.name.ends_with("Datatype")))
        },
    },
    Rule {
        name: "xmp-foreign-prefix",
        why: "a prefix that stands for another namespace already: the reader names the namespace, the oracle says tmp0",
        fixture: "xmp-foreign-prefix",
        allows: |finding| {
            xmp_read(finding).is_some_and(|m| {
                let (by_uri, unnamed) = (m.group.contains("://"), m.group.starts_with("XMP-tmp"));
                finding.profile == "xmp-foreign-prefix"
                    && ((by_uri && m.kind == Kind::Added) || (unnamed && m.kind == Kind::Removed))
            })
        },
    },
    Rule {
        name: "xmp-capitals",
        why: "dc:Title is not dc:title: the reader gives it as it is written, the oracle takes one for the other",
        fixture: "xmp-capitals",
        allows: |finding| {
            xmp_read(finding).is_some_and(|m| {
                let named = match m.kind {
                    Kind::Added => ["dc:Title", "photoshop:city"].contains(&m.name),
                    Kind::Removed => ["Title", "City"].contains(&m.name),
                    _ => false,
                };
                finding.profile == "xmp-capitals" && named
            })
        },
    },
    Rule {
        name: "xmp-unknown-form",
        why: "a form that XMP does not have: the reader says that it is there and not decoded, the oracle reads parts",
        fixture: "xmp-unknown-forms",
        allows: |finding| {
            xmp_read(finding).is_some_and(|m| {
                let undecoded = |v: &&MetadataValue| matches!(v, MetadataValue::Unsupported(_));
                let part = m.kind == Kind::Removed && ["CitySource", "Numbered_1"].contains(&m.name);
                let said = !m.subject.is_empty() && m.subject.iter().all(undecoded);
                finding.profile == "xmp-unknown-forms" && (part || said)
            })
        },
    },
    Rule {
        name: "xmp-not-decoded",
        why: "a packet that is cut off, declares a document type or is not UTF-8 is one entry that says so; the oracle reads what it can",
        fixture: "xmp-cut-off",
        allows: |finding| {
            xmp_read(finding).is_some_and(|m| {
                let said = m.name == NOT_DECODED && m.oracle.is_empty();
                UNREAD_PACKETS.contains(&finding.profile) && (said || m.subject.is_empty())
            })
        },
    },
    Rule {
        name: "xmp-extended-part",
        why: "extended XMP that is not complete, is there twice or has another MD5 is one entry that says so; the oracle reads what it can",
        fixture: "extended-md5.jpg",
        allows: |finding| {
            xmp_read(finding).is_some_and(|m| {
                let said = m.name == NOT_DECODED && m.oracle.is_empty();
                let of_the_part = ["City", "Title-fr", "Source"].contains(&m.name) && m.subject.is_empty();
                is_incomplete_extended(finding.profile) && (said || of_the_part)
            })
        },
    },
    Rule {
        name: "jpeg-fill-bytes",
        why: "the fill bytes in front of a marker stay with every other byte of the file (§4.1); the oracle drops them, and the verification refuses its file",
        fixture: "fill-bytes",
        allows: |f| match &f.what {
            What::OneSided {
                oracle_accepts: false,
                refusal: Refused::Verification,
                violations,
            } => {
                let profiles = [
                    "fill-bytes",
                    "fill-bytes.jpg",
                    "fill-everywhere.jpg",
                    "fill-without-containers.jpg",
                    // Where it joins the parts of a list, it also puts the stray bytes between them in
                    // front of it.
                    "photoshop-split-between.jpg",
                ];
                let has_fill = profiles.contains(&f.profile) || f.profile == "stray-and-fill.jpg";
                has_fill && *violations == ["a segment outside the edit was changed, added, removed or reordered"]
            }
            _ => false,
        },
    },
    Rule {
        name: "jpeg-lists-apart",
        why: "of several lists of image resources, an edit writes those with an IPTC block, or the first (§4.5); the oracle writes a block into each, with a warning, and its result is not used",
        fixture: "photoshop-apart.jpg",
        allows: |f| {
            let apart = [profiles::lists_apart(), profiles::digests_in_several_lists()].concat();
            let is_one = apart.iter().any(|(name, _)| *name == f.profile) || f.profile == "iptc-two-lists.jpg";
            matches!(
                f.what,
                What::OneSided {
                    oracle_accepts: false,
                    refusal: Refused::Error(ErrorKind::Backend),
                    ..
                }
            ) && is_one
        },
    },
    // The rules of the native XMP editor.
    Rule {
        name: "xmp-edit-toolkit",
        why: "the editor signs only a packet that it creates (§4.5), the oracle every packet that it writes; the verification checks the subject's note",
        fixture: "xmp",
        allows: |f| {
            mismatch(f, Step::Prepared).is_some_and(|m| {
                let signed =
                    matches!(m.oracle.as_slice(), [MetadataValue::Scalar(note)] if note.starts_with("Image::ExifTool"));
                (m.group, m.name) == ("XMP-x", "XMPToolkit") && signed && m.subject.len() < 2
            })
        },
    },
    Rule {
        name: "xmp-edit-refused",
        why: "a packet that declares a document type or is not UTF-8 is not edited (§4.5); the oracle writes what it could read",
        fixture: "xmp-document-type",
        allows: |f| {
            let packets = ["xmp-document-type", "xmp-utf-16", "xmp-not-utf-8"];
            f.step == Step::Prepared && refuses_alone(f) && packets.contains(&f.profile)
        },
    },
    Rule {
        name: "xmp-edit-oracle-warns",
        why: "the oracle warns of a form that it changes or of an empty or doubled property, or finds nothing to write, and its file is refused; the editor changes the one property, and its file passes the verification",
        fixture: "xmp-languages-elsewhere",
        allows: |f| {
            let refuses = matches!(
                f.what,
                What::OneSided {
                    oracle_accepts: false,
                    refusal: Refused::Error(ErrorKind::Backend),
                    ..
                }
            );
            f.step == Step::Prepared && refuses && ORACLE_WARNS.contains(&f.profile)
        },
    },
    Rule {
        name: "xmp-edit-empty-about",
        why: "an empty rdf:about names no resource of its own, so the packet is edited; the oracle does so only where the empty value is in front of the other",
        fixture: "xmp-about-empty-last",
        allows: |f| {
            let refuses = matches!(
                f.what,
                What::OneSided {
                    oracle_accepts: false,
                    refusal: Refused::Error(ErrorKind::Backend),
                    ..
                }
            );
            f.step == Step::Prepared && refuses && f.profile == "xmp-about-empty-last"
        },
    },
    Rule {
        name: "xmp-edit-qualifier",
        why: "the editor keeps the qualifiers of a value that it changes and refuses to lose them; the oracle adds a second value beside the qualified one, and the verification refuses its file",
        fixture: "xmp-qualifiers",
        allows: |f| {
            let of_a_value = |m: &Mismatch<'_>| {
                let names = ["Subject", "City", "Country", "Headline"];
                let is_one =
                    names.contains(&m.name) || m.name.strip_suffix("Source").is_some_and(|n| names.contains(&n));
                m.family == "XMP" && is_one
            };
            let found = match &f.what {
                What::Tag(m) => f.step == Step::Prepared && of_a_value(m),
                What::Violation(_) => f.step == Step::OracleFile,
                What::OneSided {
                    oracle_accepts,
                    refusal,
                    ..
                } => {
                    f.step == Step::Prepared
                        && match oracle_accepts {
                            true => refuses_alone(f),
                            false => matches!(refusal, Refused::Verification),
                        }
                }
            };
            found && f.profile == "xmp-qualifiers"
        },
    },
];

/// The profiles of some edits of which the oracle says more than that it wrote a file.
const ORACLE_WARNS: [&str; 6] = [
    "xmp-containers",
    "xmp-doubled-forms",
    "xmp-doubled-property",
    "xmp-empty-values",
    "xmp-languages-elsewhere",
    "xmp-prefixes",
];

/// The profiles whose XMP packet the native reader does not read.
pub const UNREAD_PACKETS: [&str; 4] = ["xmp-cut-off", "xmp-document-type", "xmp-utf-16", "xmp-not-utf-8"];

/// Whether the extended XMP of the profile with this name cannot be read completely.
pub fn is_incomplete_extended(profile: &str) -> bool {
    let of_this_name = |case: &(&str, Vec<Vec<u8>>, &str)| case.0 == profile;
    profiles::incomplete_extended_xmp().iter().any(of_this_name)
}

/// The profiles whose Photoshop segment the native reader does not read, and the oracle does.
pub const UNREAD_CONTAINERS: [&str; 6] = [
    "iptc-extended-dataset",
    "iptc-damaged-length",
    "photoshop-damaged",
    "photoshop-split-misfit",
    "photoshop-split-unpadded",
    "photoshop-cut-apart",
];

fn mismatch<'a, 'b>(finding: &'a Finding<'b>, step: Step) -> Option<&'a Mismatch<'b>> {
    match &finding.what {
        What::Tag(mismatch) if finding.step == step => Some(mismatch),
        _ => None,
    }
}

fn iptc_read<'a, 'b>(finding: &'a Finding<'b>) -> Option<&'a Mismatch<'b>> {
    mismatch(finding, Step::Read).filter(|m| m.family == "IPTC")
}

fn iptc_prepared<'a, 'b>(finding: &'a Finding<'b>) -> Option<&'a Mismatch<'b>> {
    mismatch(finding, Step::Prepared).filter(|m| ["IPTC", IPTC_DIGEST].contains(&m.family))
}

/// As many occurrences on both sides, with as many items, of which each pair is the `same`; and
/// where the oracle has a list, the subject has one too.
fn items_differ_as(m: &Mismatch<'_>, same: impl Fn(&str, &str) -> bool) -> bool {
    let items = |value: &MetadataValue| match value {
        MetadataValue::Scalar(text) => Some((false, vec![text.clone()])),
        MetadataValue::OrderedList(items) => Some((true, items.clone())),
        _ => None,
    };
    let alike = |oracle: &MetadataValue, subject: &MetadataValue| match (items(oracle), items(subject)) {
        (Some((oracle_list, a)), Some((subject_list, b))) => {
            (subject_list || !oracle_list) && a.len() == b.len() && a.iter().zip(&b).all(|(a, b)| same(a, b))
        }
        _ => false,
    };
    m.oracle.len() == m.subject.len() && m.oracle.iter().zip(&m.subject).all(|(a, b)| alike(a, b))
}

/// The subject has the tag, and did not decode any of it, for a reason that starts so.
fn undecoded(m: &Mismatch<'_>, reason: &str) -> bool {
    let is_so = |value: &&MetadataValue| matches!(value, MetadataValue::Unsupported(w) if w.starts_with(reason));
    !m.subject.is_empty() && m.subject.iter().all(is_so)
}

fn oracle_shows(m: &Mismatch<'_>, sign: &str) -> bool {
    m.oracle.iter().any(|value| match value {
        MetadataValue::Scalar(text) => text.contains(sign),
        MetadataValue::OrderedList(items) => items.iter().any(|item| item.contains(sign)),
        _ => false,
    })
}

fn is_text(values: &[&MetadataValue], text: &str) -> bool {
    matches!(values, [MetadataValue::Scalar(one)] if one == text)
}

/// The subject refuses with its own words what the oracle accepts.
fn refuses_alone(finding: &Finding<'_>) -> bool {
    matches!(
        finding.what,
        What::OneSided {
            oracle_accepts: true,
            refusal: Refused::Error(ErrorKind::Backend),
            ..
        }
    )
}

/// The verification lets the subject's file through, and says against the oracle's that this tag
/// changed, and nothing more.
fn only_the_oracle_violates(finding: &Finding<'_>, tag: &str) -> bool {
    match &finding.what {
        What::OneSided {
            oracle_accepts: false,
            refusal: Refused::Verification,
            violations,
        } => *violations == [format!("the tag {tag} changed outside the edit")],
        _ => false,
    }
}

/// The tag of a finding of the read, if it is an EXIF tag.
fn exif_read<'a, 'b>(finding: &'b Finding<'a>) -> Option<&'b Mismatch<'a>> {
    mismatch(finding, Step::Read).filter(|m| m.family == "EXIF")
}

fn exif_maker_note(finding: &Finding<'_>) -> bool {
    exif_read(finding).is_some_and(|m| m.group == "ExifIFD" && m.name.starts_with("MakerNote"))
}

fn exif_embedded_structure(finding: &Finding<'_>) -> bool {
    const NAMES: [&str; 6] = [
        "ApplicationNotes",
        "IPTC-NAA",
        "ICC_Profile",
        "PhotoshopSettings",
        "PrintIM",
        "SubIFD",
    ];
    let only_ours =
        |m: &Mismatch<'_>| m.oracle.is_empty() && m.subject.iter().all(|v| is_unsupported(v, "not decoded"));
    exif_read(finding).is_some_and(|m| m.kind == Kind::Added && NAMES.contains(&m.name) && only_ours(m))
}

fn exif_not_decoded(finding: &Finding<'_>) -> bool {
    let ours = |m: &Mismatch<'_>| {
        let not_decoded = ["unknown format", "text in the JIS", "no position"];
        m.subject
            .iter()
            .any(|v| not_decoded.iter().any(|start| is_unsupported(v, start)))
    };
    exif_read(finding).is_some_and(|m| ours(m) && matches!(m.kind, Kind::Added | Kind::Structure))
}

fn is_unsupported(value: &MetadataValue, start: &str) -> bool {
    matches!(value, MetadataValue::Unsupported(text) if text.starts_with(start))
}

/// A difference between two reads of an XMP tag. No rule of the reader holds for a write.
fn xmp_read<'f, 'a>(finding: &'f Finding<'a>) -> Option<&'f Mismatch<'a>> {
    mismatch(finding, Step::Read).filter(|m| m.family == "XMP")
}

/// One list of the oracle that holds nothing but items of several lists of the subject.
fn merged_lists(finding: &Finding<'_>) -> bool {
    let Some(m) = xmp_read(finding) else {
        return false;
    };
    let lists: Option<Vec<&Vec<String>>> = m
        .subject
        .iter()
        .map(|value| match value {
            MetadataValue::OrderedList(items) => Some(items),
            _ => None,
        })
        .collect();
    match (m.oracle.as_slice(), lists) {
        ([MetadataValue::OrderedList(merged)], Some(lists)) => {
            lists.len() > 1 && merged.iter().all(|item| lists.iter().any(|list| list.contains(item)))
        }
        _ => false,
    }
}

/// How the differences between the values of one tag are explained; nothing when one is not.
fn explained(finding: &Finding<'_>) -> BTreeSet<&'static str> {
    let mut how = BTreeSet::new();
    let Some(m) = xmp_read(finding) else {
        return how;
    };
    let json = |value: &MetadataValue| match value {
        MetadataValue::Scalar(text) => Some(Json::from(text.clone())),
        MetadataValue::OrderedList(items) => Some(Json::from(items.clone())),
        MetadataValue::Structured(text) => serde_json::from_str(text).ok(),
        MetadataValue::Unsupported(what) => Some(serde_json::json!({ "unsupported": what })),
    };
    let mut pairs = m.oracle.iter().zip(&m.subject);
    let all = pairs.all(|(a, b)| match (json(a), json(b)) {
        (Some(a), Some(b)) => explain(m.name, &a, &b, &mut how),
        _ => false,
    });
    if !all || m.oracle.len() != m.subject.len() {
        how.clear();
    }
    how
}

fn explain(name: &str, oracle: &Json, subject: &Json, how: &mut BTreeSet<&'static str>) -> bool {
    if oracle == subject {
        return true;
    }
    let rule = match (oracle, subject) {
        (Json::Array(a), Json::Array(b)) if a.len() == b.len() => {
            return a.iter().zip(b).all(|(a, b)| explain(name, a, b, how));
        }
        (Json::Object(a), Json::Object(b)) if a.keys().eq(b.keys()) => {
            return a.iter().zip(b.values()).all(|((part, a), b)| explain(part, a, b, how));
        }
        (Json::String(a), Json::Array(b)) if a.trim().is_empty() && b.is_empty() => "xmp-empty-container",
        (Json::String(a), Json::Object(b)) if a.trim().is_empty() && b.is_empty() => "xmp-empty-container",
        (Json::Object(a), Json::String(b)) => {
            let length = base64_length(b).map(|n| format!("binary data, {n} bytes"));
            match a.get("unsupported").and_then(Json::as_str) {
                Some(what) if length.as_deref() == Some(what) => "xmp-binary",
                _ => return false,
            }
        }
        (Json::String(a), Json::String(b)) => {
            let lines = a.replace("\r\n", "\n").replace('\r', "\n");
            let spaces = a.replace("\r\n", " ").replace(['\r', '\n', '\t'], " ");
            if exif_date(b).as_ref() == Some(a) {
                "xmp-date-format"
            } else if decimal(name, b).is_some_and(|numbers| same_numbers(a, &numbers)) {
                "xmp-number-format"
            } else if *b == lines || *b == spaces {
                "xmp-white-space"
            } else {
                return false;
            }
        }
        _ => return false,
    };
    how.insert(rule);
    true
}

/// An ISO 8601 date as EXIF writes it: `2024-01-02T03:04` is `2024:01:02 03:04`.
fn exif_date(text: &str) -> Option<String> {
    let (date, time) = match text.split_once('T') {
        Some((date, time)) => (date, Some(time)),
        None => (text, None),
    };
    let parts: Vec<&str> = date.split('-').collect();
    let digits = |part: &&str, n: usize| part.len() == n && part.bytes().all(|b| b.is_ascii_digit());
    let (year, others) = parts.split_first()?;
    if !digits(year, 4) || !(1..=2).contains(&others.len()) || !others.iter().all(|part| digits(part, 2)) {
        return None;
    }
    let date = parts.join(":");
    Some(match time {
        Some(time) => format!("{date} {time}"),
        None => date,
    })
}

/// The numbers that a stored value stands for: ratios, APEX values, degrees and minutes.
fn decimal(name: &str, text: &str) -> Option<Vec<f64>> {
    let position = |ends: [char; 2], sign: f64| {
        let parts = text.strip_suffix(ends)?.split(',').map(|part| part.parse::<f64>().ok());
        let parts: Vec<f64> = parts.collect::<Option<_>>()?;
        let units = [1.0, 60.0, 3600.0];
        Some(vec![
            sign * parts.iter().zip(units).map(|(part, unit)| part / unit).sum::<f64>(),
        ])
    };
    if let Some(found) = position(['N', 'E'], 1.0).or_else(|| position(['S', 'W'], -1.0)) {
        return Some(found);
    }
    let ratio = |part: &str| {
        let (a, b) = part.split_once('/')?;
        Some(a.parse::<f64>().ok()? / b.parse::<f64>().ok()?)
    };
    let numbers: Vec<f64> = text.split(' ').map(ratio).collect::<Option<_>>()?;
    Some(match name {
        "ApertureValue" | "MaxApertureValue" => numbers.iter().map(|n| (n / 2.0).exp2()).collect(),
        "ShutterSpeedValue" => numbers.iter().map(|n| (-n).exp2()).collect(),
        _ => numbers,
    })
}

/// Whether a text holds these numbers, to the fifteen digits that the oracle prints. A ratio with
/// the denominator 0 is `undef` or `Inf` in its words.
fn same_numbers(text: &str, numbers: &[f64]) -> bool {
    let printed: Vec<&str> = text.split(' ').collect();
    let close = |(a, b): (&&str, &f64)| match *a {
        "undef" => b.is_nan(),
        "Inf" => *b == f64::INFINITY,
        a => a.parse::<f64>().is_ok_and(|a| (a - b).abs() <= 1e-13 * b.abs()),
    };
    printed.len() == numbers.len() && printed.iter().zip(numbers).all(close)
}

/// How many bytes a base64 text stands for.
fn base64_length(text: &str) -> Option<usize> {
    let data = text.trim_end_matches('=');
    let known = |b: u8| b.is_ascii_alphanumeric() || b == b'+' || b == b'/';
    data.bytes().all(known).then_some(data.len() * 3 / 4)
}

/// A read-only stand-in for a backend, for a reader that has no writer yet.
pub struct ReadOnly<F> {
    pub name: &'static str,
    pub read: F,
}

impl<F: Fn(&Reading) -> Result<Snapshot> + Send + Sync> MetadataBackend for ReadOnly<F> {
    fn read(&self, reading: &Reading) -> Result<Snapshot> {
        (self.read)(reading)
    }

    fn prepare(&self, _: &PrepareRequest<'_>) -> Result<()> {
        Err(Error::new(ErrorKind::Backend, "this reader does not write"))
    }

    fn diagnostics(&self) -> BackendDiagnostics {
        BackendDiagnostics {
            name: self.name.to_string(),
            version: String::new(),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Comparing two snapshots

/// The families of the standard tags (SPEC.md §17.2).
pub const STANDARD: [&str; 3] = ["EXIF", "IPTC", "XMP"];

/// The IPTC digest and what it should be: the oracle shows them in two other families.
pub const IPTC_DIGEST: &str = "IPTC digest";

/// The family of a tag, by which it is compared or left out.
pub fn family_of(occurrence: &TagOccurrence) -> &str {
    match (occurrence.family0.as_str(), occurrence.tag.name.as_str()) {
        ("Photoshop", "IPTCDigest") | ("File", "CurrentIPTCDigest") => IPTC_DIGEST,
        ("File", _) if occurrence.is_derived() => "file system",
        ("ExifTool", _) => "messages",
        (family0, _) => family0,
    }
}

/// Which families are compared.
#[derive(Debug, Clone, Copy)]
pub enum Scope<'a> {
    /// All that are not derived. For the oracle against itself and for two reads of the oracle.
    Everything,
    /// These families, by the names of [`family_of`]. Each must be met at least once in a run.
    Only(&'a [&'a str]),
}

impl Scope<'_> {
    fn holds(&self, occurrence: &TagOccurrence) -> bool {
        !occurrence.is_derived()
            && match self {
                Scope::Everything => true,
                Scope::Only(families) => families.contains(&family_of(occurrence)),
            }
    }

    /// The families that a run must have met to mean anything.
    fn required(&self) -> &[&str] {
        match self {
            Scope::Everything => &STANDARD,
            Scope::Only(families) => families,
        }
    }
}

/// How two readings of one tag at one place differ.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The oracle has it, the subject does not (an occurrence, or all of them).
    Removed,
    /// The subject has it, the oracle does not.
    Added,
    Value,
    /// The same items or occurrences in another order.
    Order,
    /// Text, list, structure or undecoded data: the two disagree about what it is; or two
    /// structures have different parts.
    Structure,
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Kind::Removed => "an occurrence is missing",
            Kind::Added => "an occurrence was added",
            Kind::Value => "a value differs",
            Kind::Order => "the order differs",
            Kind::Structure => "the structure differs",
        })
    }
}

/// One tag at one place that the two snapshots do not agree on.
#[derive(Debug)]
pub struct Mismatch<'a> {
    pub family: &'a str,
    pub group: &'a str,
    pub name: &'a str,
    /// Where in the file, as the oracle says it (`JPEG-APP1-XMP`).
    pub place: &'a str,
    pub kind: Kind,
    /// The values, for a rule to look at. They are never printed.
    pub oracle: Vec<&'a MetadataValue>,
    pub subject: Vec<&'a MetadataValue>,
}

type Place<'a> = (&'a str, &'a str, &'a str, &'a str);

fn by_place<'a>(snapshot: &'a Snapshot, scope: Scope<'_>) -> BTreeMap<Place<'a>, Vec<&'a MetadataValue>> {
    let mut places: BTreeMap<Place<'a>, Vec<&'a MetadataValue>> = BTreeMap::new();
    for o in snapshot.occurrences.iter().filter(|o| scope.holds(o)) {
        let place = (family_of(o), o.tag.group.as_str(), o.tag.name.as_str(), o.path.as_str());
        places.entry(place).or_default().push(&o.value);
    }
    places
}

/// Compares two snapshots whose occurrences of one tag are in their stored order.
pub fn compare<'a>(oracle: &'a Snapshot, subject: &'a Snapshot, scope: Scope<'_>) -> Vec<Mismatch<'a>> {
    let (left, right) = (by_place(oracle, scope), by_place(subject, scope));
    let places: BTreeSet<Place<'a>> = left.keys().chain(right.keys()).copied().collect();
    let mut found = Vec::new();
    for place in places {
        let values = |side: &BTreeMap<Place<'a>, Vec<&'a MetadataValue>>| side.get(&place).cloned().unwrap_or_default();
        let (oracle, subject) = (values(&left), values(&right));
        if let Some(kind) = difference(&oracle, &subject) {
            let (family, group, name, at) = place;
            found.push(Mismatch {
                family,
                group,
                name,
                place: at,
                kind,
                oracle,
                subject,
            });
        }
    }
    found
}

fn difference(oracle: &[&MetadataValue], subject: &[&MetadataValue]) -> Option<Kind> {
    if oracle.len() != subject.len() {
        return Some(if oracle.len() > subject.len() {
            Kind::Removed
        } else {
            Kind::Added
        });
    }
    if same_items(oracle, subject) {
        return (oracle != subject).then_some(Kind::Order);
    }
    let kinds: Vec<Kind> = oracle
        .iter()
        .zip(subject)
        .filter_map(|(a, b)| value_difference(a, b))
        .collect();
    // The gravest one speaks for the tag.
    [Kind::Structure, Kind::Value, Kind::Order]
        .into_iter()
        .find(|kind| kinds.contains(kind))
}

/// The same items, however often each, in any order.
fn same_items<T: PartialEq>(a: &[T], b: &[T]) -> bool {
    let count = |items: &[T], item: &T| items.iter().filter(|other| *other == item).count();
    a.len() == b.len() && a.iter().all(|item| count(a, item) == count(b, item))
}

fn value_difference(a: &MetadataValue, b: &MetadataValue) -> Option<Kind> {
    if a == b {
        return None;
    }
    match (a, b) {
        (MetadataValue::OrderedList(a), MetadataValue::OrderedList(b)) if same_items(a, b) => Some(Kind::Order),
        (MetadataValue::Structured(a), MetadataValue::Structured(b)) => {
            let parsed = |text: &str| serde_json::from_str::<serde_json::Value>(text);
            match (parsed(a), parsed(b)) {
                (Ok(a), Ok(b)) => structure_difference(&a, &b),
                _ => Some(Kind::Structure),
            }
        }
        (a, b) if std::mem::discriminant(a) == std::mem::discriminant(b) => Some(Kind::Value),
        _ => Some(Kind::Structure),
    }
}

/// Compares two structures. The names of the parts of a structure have no order; the items of a
/// list do.
fn structure_difference(a: &serde_json::Value, b: &serde_json::Value) -> Option<Kind> {
    use serde_json::Value;
    if a == b {
        return None;
    }
    let parts: Vec<(&Value, &Value)> = match (a, b) {
        (Value::Array(a), Value::Array(b)) if same_items(a, b) => return Some(Kind::Order),
        (Value::Array(a), Value::Array(b)) if a.len() == b.len() => a.iter().zip(b).collect(),
        (Value::Object(a), Value::Object(b)) if a.keys().eq(b.keys()) => a.values().zip(b.values()).collect(),
        (Value::Array(_) | Value::Object(_), _) | (_, Value::Array(_) | Value::Object(_)) => {
            return Some(Kind::Structure);
        }
        _ => return Some(Kind::Value),
    };
    let kinds: Vec<Kind> = parts.iter().filter_map(|(a, b)| structure_difference(a, b)).collect();
    [Kind::Structure, Kind::Value, Kind::Order]
        .into_iter()
        .find(|kind| kinds.contains(kind))
}

// ---------------------------------------------------------------------------------------------
// Findings and the report

/// Where in the comparison something was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// The two reads of one file.
    Read,
    /// The oracle's two reads of the two prepared files.
    Prepared,
    /// The oracle's own prepared file against its source and the footprint.
    OracleFile,
    /// The subject's prepared file against its source and the footprint.
    SubjectFile,
}

impl fmt::Display for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Step::Read => "read",
            Step::Prepared => "prepared files",
            Step::OracleFile => "the oracle's prepared file",
            Step::SubjectFile => "the subject's prepared file",
        })
    }
}

#[derive(Debug)]
pub enum What<'a> {
    Tag(Mismatch<'a>),
    /// Something other than one tag: the footprint, the structure of the file, or what a backend
    /// did to files that are not its own. It names tags and structures, never a value.
    Violation(String),
    /// Only one of the two accepts the file or the edit.
    OneSided {
        oracle_accepts: bool,
        refusal: Refused,
        /// What the verification says against the file, when that is the refusal.
        violations: Vec<String>,
    },
}

/// How a backend does not accept something.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// It said so.
    Error(ErrorKind),
    /// It prepared a file that the verification does not let through.
    Verification,
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refused::Error(kind) => write!(f, "{kind:?}"),
            Refused::Verification => f.write_str("verification"),
        }
    }
}

/// One thing that the comparison found, for the rules to look at.
#[derive(Debug)]
pub struct Finding<'a> {
    /// The synthetic profile; empty for a photo of the corpus.
    pub profile: &'a str,
    pub step: Step,
    pub what: What<'a>,
}

impl fmt::Display for Finding<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: ", self.step)?;
        match &self.what {
            What::Tag(m) => write!(f, "{}:{}: {}", m.group, m.name, m.kind),
            What::Violation(text) => f.write_str(text),
            What::OneSided {
                oracle_accepts,
                refusal,
                violations,
            } => {
                let (accepts, refuses) = if *oracle_accepts {
                    ("oracle", "subject")
                } else {
                    ("subject", "oracle")
                };
                write!(f, "only the {accepts} accepts it, the {refuses} refuses it ({refusal})")?;
                violations.iter().try_for_each(|text| write!(f, "; {text}"))
            }
        }
    }
}

/// How often, and on which synthetic profiles.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Tally {
    pub count: usize,
    pub profiles: BTreeSet<String>,
}

impl Tally {
    fn add(&mut self, profile: &str) {
        self.count += 1;
        if !profile.is_empty() {
            self.profiles.insert(profile.to_string());
        }
    }
}

impl fmt::Display for Tally {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.count)?;
        if !self.profiles.is_empty() {
            let names: Vec<&str> = self.profiles.iter().map(String::as_str).collect();
            write!(f, " on {}", names.join(", "))?;
        }
        Ok(())
    }
}

/// What a comparison did and found: counts and names, nothing of what is in a photo.
#[derive(Debug, Default)]
pub struct Report {
    /// The oracle's name and version.
    pub oracle: String,
    pub subject: String,
    /// Files that both read.
    pub files: usize,
    /// Edits that both prepared.
    pub edits: usize,
    /// The subject's prepared files that were compared with their source inside the containers
    /// too (SPEC.md §9.3): all of them, where the subject edits containers in place.
    pub inside: usize,
    /// Edits that change nothing, so nothing was prepared.
    pub no_ops: usize,
    /// Edits that the plan itself refuses, for either backend, by the code of the refusal.
    pub refused_by_plan: BTreeMap<String, Tally>,
    /// Files or edits that both backends refuse, by the step and the reason.
    pub refused_by_both: BTreeMap<String, Tally>,
    /// Compared occurrences, by family (the larger number of the two sides).
    pub compared: BTreeMap<String, usize>,
    /// Occurrences that were left out, by family: the oracle's and the subject's.
    pub left_out: BTreeMap<String, (usize, usize)>,
    /// What only one of the two accepts, whether a rule allows it or not.
    pub one_sided: BTreeMap<String, Tally>,
    /// Differences that a rule allows, by the name of the rule.
    pub allowed: BTreeMap<&'static str, Tally>,
    /// All other differences.
    pub differences: BTreeMap<String, Tally>,
}

impl Report {
    fn found(&mut self, finding: Finding<'_>, rules: &[Rule]) {
        let text = finding.to_string();
        if matches!(finding.what, What::OneSided { .. }) {
            self.one_sided.entry(text.clone()).or_default().add(finding.profile);
        }
        match rules.iter().find(|rule| (rule.allows)(&finding)) {
            Some(rule) => self.allowed.entry(rule.name).or_default().add(finding.profile),
            None => self.differences.entry(text).or_default().add(finding.profile),
        }
    }

    fn refused_by_both(&mut self, step: &str, reason: &str, profile: &str) {
        let refusals = self.refused_by_both.entry(format!("{step}: {reason}")).or_default();
        refusals.add(profile);
    }

    fn count(&mut self, oracle: &Snapshot, subject: &Snapshot, scope: Scope<'_>) {
        let mut seen: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
        let oracle = oracle.occurrences.iter().map(|o| (o, (1, 0)));
        let subject = subject.occurrences.iter().map(|o| (o, (0, 1)));
        for (o, (of_oracle, of_subject)) in oracle.chain(subject) {
            let family = if scope.holds(o) {
                seen.entry(family_of(o)).or_default()
            } else {
                self.left_out.entry(family_of(o).to_string()).or_default()
            };
            family.0 += of_oracle;
            family.1 += of_subject;
        }
        for (family, (a, b)) in seen {
            *self.compared.entry(family.to_string()).or_default() += a.max(b);
        }
    }

    /// A family that the run was asked to compare and never met: the comparison says nothing
    /// about it, so it must not look as if it had.
    fn check_met(&mut self, scope: Scope<'_>) {
        for family in scope.required() {
            if !self.compared.contains_key(*family) {
                let text = format!("the family {family} was never met, so it was not compared");
                self.differences.entry(text).or_default().add("");
            }
        }
    }

    /// No difference, and something was compared.
    pub fn passes(&self) -> bool {
        self.differences.is_empty() && self.files + self.edits > 0 && !self.compared.is_empty()
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let list = |items: Vec<String>| match items.as_slice() {
            [] => "none".to_string(),
            items => items.join(", "),
        };
        let compared = self.compared.iter().map(|(family, n)| format!("{family} {n}"));
        let left_out = self.left_out.iter();
        let left_out = left_out.map(|(family, (oracle, subject))| format!("{family} {oracle}/{subject}"));
        writeln!(
            f,
            "oracle {}, subject {}: {} files read, {} edits prepared ({} compared inside the containers), {} edits without a change",
            self.oracle, self.subject, self.files, self.edits, self.inside, self.no_ops
        )?;
        writeln!(f, "  compared occurrences: {}", list(compared.collect()))?;
        writeln!(f, "  left out by name (oracle/subject): {}", list(left_out.collect()))?;
        let allowed: BTreeMap<String, Tally> = self
            .allowed
            .iter()
            .map(|(name, tally)| (name.to_string(), tally.clone()))
            .collect();
        for (title, tallies) in [
            ("refused by the plan", &self.refused_by_plan),
            ("refused by both", &self.refused_by_both),
            ("accepted by one only", &self.one_sided),
            ("allowed by a rule", &allowed),
            ("differences", &self.differences),
        ] {
            let lines = tallies.iter().map(|(name, tally)| format!("{name} ({tally})"));
            write!(f, "  {title}: {}", list(lines.collect()))?;
            if title != "differences" {
                writeln!(f)?;
            }
        }
        Ok(())
    }
}

/// The rules that their own fixture did not need: each must explain a difference that exists.
pub fn idle_rules(rules: &[Rule], reports: &[&Report]) -> Vec<&'static str> {
    let needed = |rule: &&Rule| {
        reports.iter().any(|report| {
            let tally = report.allowed.get(rule.name);
            tally.is_some_and(|tally| tally.profiles.contains(rule.fixture))
        })
    };
    rules
        .iter()
        .filter(|rule| !needed(rule))
        .map(|rule| rule.name)
        .collect()
}

/// The result of a run. Only [`Verdict::is_pass`] is a pass.
#[derive(Debug)]
pub enum Verdict {
    /// What the run needs is not on this machine.
    NotRun(String),
    Ran(Box<Report>),
}

impl Verdict {
    pub fn is_pass(&self) -> bool {
        matches!(self, Verdict::Ran(report) if report.passes())
    }

    pub fn ran(&self) -> Option<&Report> {
        match self {
            Verdict::Ran(report) => Some(report),
            Verdict::NotRun(_) => None,
        }
    }
}

impl fmt::Display for Verdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Verdict::NotRun(reason) => write!(f, "NOT_RUN: {reason}"),
            Verdict::Ran(report) => {
                let word = if report.passes() {
                    "RUN, no difference"
                } else {
                    "FAILED"
                };
                write!(f, "{word}: {report}")
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The runner

/// One file to compare. `label` is the synthetic profile; a photo of the corpus has none.
pub struct Case {
    pub label: &'static str,
    pub path: PathBuf,
}

/// Every synthetic profile as a file in `dir`.
pub fn synthetic_cases(dir: &Path) -> Vec<Case> {
    cases_of(profiles::all(), dir)
}

/// Profiles as files in `dir`.
pub fn cases_of(profiles: Vec<profiles::Profile>, dir: &Path) -> Vec<Case> {
    profiles
        .into_iter()
        .map(|profile| {
            let name = profile.name.strip_suffix(".jpg").unwrap_or(profile.name);
            let path = dir.join(format!("{name}.jpg"));
            std::fs::write(&path, &profile.bytes).expect("a profile is written");
            Case {
                label: profile.name,
                path,
            }
        })
        .collect()
}

/// Profiles of another format as files in `dir`, with its extension.
pub fn cases_named(profiles: Vec<profiles::Profile>, extension: &str, dir: &Path) -> Vec<Case> {
    profiles
        .into_iter()
        .map(|profile| {
            let name = profile.name.strip_suffix(".jpg").unwrap_or(profile.name);
            let path = dir.join(format!("{name}.{extension}"));
            std::fs::write(&path, &profile.bytes).expect("a profile is written");
            Case {
                label: profile.name,
                path,
            }
        })
        .collect()
}

/// A disposable copy of every photo of the corpus in `dir`: the users' photos and those that FPT
/// wrote in its reference runs.
pub fn corpus_cases(corpus: &corpus::Corpus, dir: &Path) -> Vec<Case> {
    corpus
        .photos()
        .into_iter()
        .map(|fixture| Case {
            label: "",
            path: corpus
                .disposable_copy(fixture, dir)
                .expect("a photo of the corpus can be copied"),
        })
        .collect()
}

/// An edit of one or more fields: the fields by their IDs, with what is typed.
pub struct Edit {
    pub entries: Vec<(String, String)>,
}

impl Edit {
    pub fn one(field: &str, text: &str) -> Edit {
        Edit {
            entries: vec![(field.to_string(), text.to_string())],
        }
    }
}

/// The fields of the edits: the default fields, and one field per physical tag, whose ID is the
/// tag (`IPTC:City`).
pub fn fields() -> Vec<FieldDefinition> {
    let mut fields = plan::default_fields();
    fields.extend(PHYSICAL_TAGS.iter().map(|tag| FieldDefinition {
        id: tag.id().to_string(),
        label: tag.id().to_string(),
        tags: vec![format!("{}:{}:{}", tag.family0, tag.group, tag.name)],
        multiline: false,
        legacy_size: None,
        legacy_db: None,
        flat_field: None,
        provenance: "test".to_string(),
    }));
    fields
}

/// A value for a tag as it is typed: two items or a text, not only ASCII.
/// The last of the values of a tag that takes only certain ones.
fn sample(tag: &PhysicalTag) -> &'static str {
    match (tag.allowed, tag.kind) {
        ([.., last], _) => last,
        ([], TagKind::List) => "Ærlig; snø ☃",
        ([], TagKind::Text) => "Blåbær på fjellet ☃",
    }
}

/// What is typed into a field of one tag, one edit each: these texts, or each value of a tag that
/// takes only certain ones; and nothing, which removes it.
fn typed(tag: &PhysicalTag, texts: &[&'static str]) -> Vec<&'static str> {
    let values = match tag.allowed {
        [] => [&[sample(tag)], texts].concat(),
        allowed => allowed.to_vec(),
    };
    [&values[..], &[""]].concat()
}

/// The edits that every profile gets: keywords through the composite, all physical tags at once,
/// and all of them removed.
pub fn common_edits() -> Vec<Edit> {
    common_edits_of(&["XMP", "IPTC"])
}

/// The same for a format that holds the tags of these families only.
pub fn common_edits_of(families: &[&str]) -> Vec<Edit> {
    let tags = || PHYSICAL_TAGS.iter().filter(|tag| families.contains(&tag.family0));
    let of_all = |text: fn(&PhysicalTag) -> &'static str| Edit {
        entries: tags()
            .map(|tag| (tag.id().to_string(), text(tag).to_string()))
            .collect(),
    };
    vec![Edit::one("keywords", "+++delta; øy ☃"), of_all(sample), of_all(|_| "")]
}

/// Each physical tag alone: set, added to, and removed.
pub fn single_tag_edits() -> Vec<Edit> {
    let mut edits = Vec::new();
    for tag in PHYSICAL_TAGS {
        for text in typed(tag, &["+++more"]) {
            edits.push(Edit::one(&tag.id().to_string(), text));
        }
    }
    edits
}

/// Each tag of a family alone: set, added to, one value taken out, and removed.
pub fn single_edits_of(family0: &str) -> Vec<Edit> {
    let mut edits = Vec::new();
    for tag in PHYSICAL_TAGS.iter().filter(|tag| tag.family0 == family0) {
        for text in typed(tag, &["+++more", "---river; one; Second author"]) {
            edits.push(Edit::one(&tag.id().to_string(), text));
        }
    }
    edits
}

/// Every XMP tag that takes any text set to one that looks like markup, a packet end and an entity.
pub fn markup_edit() -> Edit {
    let text = "</rdf:li><own:a b='c' d=\"e\">&amp;&#65; ]]> <!-- <?xpacket end='w'?>";
    // A list would be cut at a semicolon.
    let of_kind = |kind| match kind {
        TagKind::Text => text.to_string(),
        TagKind::List => text.replace(';', "").replace("> <", ">; <"),
    };
    let tags = PHYSICAL_TAGS
        .iter()
        .filter(|tag| tag.family0 == "XMP" && tag.allowed.is_empty());
    Edit {
        entries: tags.map(|tag| (tag.id().to_string(), of_kind(tag.kind))).collect(),
    }
}

/// The plan of an edit of a file, whose facts come from the oracle's reading.
fn plan_of(edit: &Edit, facts: &FileFacts) -> plan::Plan {
    let fields = fields();
    let operations: Vec<PlannedOperation> = edit
        .entries
        .iter()
        .enumerate()
        .map(|(n, (id, text))| {
            let field = fields.iter().find(|f| f.id == *id).expect("a field of the edits");
            PlannedOperation {
                id: n.to_string(),
                field_id: field.id.clone(),
                field_fingerprint: field.fingerprint(),
                action: plan::parse_entry(text, field.kind()).expect("an entry that can be typed"),
            }
        })
        .collect();
    plan::plan_for(facts, &fields, &operations)
}

/// A photo whose XMP packet the oracle wrote, with every tag in it.
pub fn written_by(oracle: &ExifToolBackend, dir: &Path) -> Case {
    let source = dir.join("before-the-oracle.jpg");
    std::fs::write(&source, profiles::named("plain")).expect("a photo is written");
    let facts = commit::examine(oracle, &source).expect("the oracle reads it");
    let all = common_edits().swap_remove(1);
    let (bytes, _) = prepare(oracle, &source, &facts, &plan_of(&all, &facts).footprint);
    let path = dir.join("written-by-the-oracle.jpg");
    std::fs::write(&path, bytes.expect("the oracle writes it")).expect("a photo is written");
    Case {
        label: BY_THE_ORACLE,
        path,
    }
}

/// The label of the photo that the oracle wrote.
pub const BY_THE_ORACLE: &str = "written-by-the-oracle";

/// A comparison of a subject with the oracle.
pub struct Shadow<'a> {
    pub oracle: &'a dyn MetadataBackend,
    pub subject: &'a dyn MetadataBackend,
    /// The subject's snapshots number the occurrences of a tag as the oracle's do (a stand-in on
    /// top of the oracle does). Otherwise its occurrences are in their stored order.
    pub subject_numbers_copies: bool,
    pub scope: Scope<'a>,
    pub rules: &'a [Rule],
}

impl Shadow<'_> {
    fn report(&self) -> Report {
        let named = |backend: &dyn MetadataBackend| {
            let d = backend.diagnostics();
            format!("{} {}", d.name, d.version).trim_end().to_string()
        };
        Report {
            oracle: named(self.oracle),
            subject: named(self.subject),
            ..Report::default()
        }
    }

    fn oracle_read(&self, reading: &Reading) -> Result<Snapshot> {
        Ok(in_stored_order(self.oracle.read(reading)?))
    }

    /// Compares the two reads of every file.
    pub fn reads(&self, cases: &[Case]) -> Report {
        let mut report = self.report();
        for case in cases {
            let reading = Reading::of(&case.path).expect("a file of the comparison is readable");
            let oracle = self.oracle_read(&reading);
            let subject = self.subject.read(&reading).map(|read| {
                if self.subject_numbers_copies {
                    in_stored_order(read)
                } else {
                    in_the_oracles_places(read)
                }
            });
            let finding = |what| Finding {
                profile: case.label,
                step: Step::Read,
                what,
            };
            match (&oracle, &subject) {
                (Ok(oracle), Ok(subject)) => {
                    report.files += 1;
                    report.count(oracle, subject, self.scope);
                    for mismatch in compare(oracle, subject, self.scope) {
                        report.found(finding(What::Tag(mismatch)), self.rules);
                    }
                }
                (Err(e), Err(_)) => report.refused_by_both("read", &format!("{:?}", e.kind), case.label),
                (Ok(_), Err(e)) | (Err(e), Ok(_)) => {
                    let what = What::OneSided {
                        oracle_accepts: oracle.is_ok(),
                        refusal: Refused::Error(e.kind),
                        violations: Vec::new(),
                    };
                    report.found(finding(what), self.rules);
                }
            }
            if std::fs::read(&case.path).ok().as_ref() != Some(&reading.bytes) {
                let what = What::Violation("the file changed while it was read".to_string());
                report.found(finding(what), self.rules);
            }
        }
        report.check_met(self.scope);
        report
    }

    /// Has both backends prepare every edit of every file, and compares what the oracle reads in
    /// the prepared files. The edits of a case are chosen by its label.
    pub fn writes(&self, cases: &[Case], edits_of: &dyn Fn(&str) -> Vec<Edit>) -> Report {
        let mut report = self.report();
        for case in cases {
            let facts = match commit::examine(self.oracle, &case.path) {
                Ok(facts) => facts,
                // Without the oracle's reading there is no plan. Who else reads the file is the
                // business of the comparison of the reads.
                Err(e) => {
                    report.refused_by_both(
                        "no plan without the oracle's read",
                        &format!("{:?}", e.kind),
                        case.label,
                    );
                    continue;
                }
            };
            for edit in edits_of(case.label) {
                let plan = plan_of(&edit, &facts);
                match plan.state {
                    PlanState::Change => self.write(case, &facts, &plan.footprint, &mut report),
                    PlanState::NoOp => report.no_ops += 1,
                    PlanState::Refused(refusal) => {
                        let code = format!("{:?}", refusal.code);
                        report.refused_by_plan.entry(code).or_default().add(case.label);
                    }
                    PlanState::Conflict(_) => unreachable!("the fields do not change here"),
                }
            }
        }
        // A HEIC has no place for IPTC tags.
        let is_heic = |case: &Case| case.path.extension().is_some_and(|extension| extension == "heic");
        report.check_met(match cases.iter().all(is_heic) {
            true => Scope::Only(&["EXIF", "XMP"]),
            false => Scope::Everything,
        });
        report
    }

    fn write(&self, case: &Case, facts: &FileFacts, footprint: &plan::Footprint, report: &mut Report) {
        let finding = |step, what| Finding {
            profile: case.label,
            step,
            what,
        };
        let source = std::fs::read(&case.path).expect("a file of the comparison is readable");
        let mut prepared = Vec::new();
        for (backend, step) in [(self.oracle, Step::OracleFile), (self.subject, Step::SubjectFile)] {
            let (outcome, left) = prepare(backend, &case.path, facts, footprint);
            let mut violation = |text: &str| {
                report.found(finding(step, What::Violation(text.to_string())), self.rules);
            };
            if left {
                violation("files other than the prepared one are in the staging folder");
            }
            if std::fs::read(&case.path).ok().as_ref() != Some(&source) {
                violation("the source changed");
                std::fs::write(&case.path, &source).expect("the source is put back");
            }
            prepared.push(outcome);
        }
        let (Some(subject), Some(oracle)) = (prepared.pop(), prepared.pop()) else {
            return;
        };
        let (oracle, subject) = match (oracle, subject) {
            (Ok(oracle), Ok(subject)) => (oracle, subject),
            (Err(kind), Err(_)) => {
                report.refused_by_both("prepare", &format!("{kind:?}"), case.label);
                return;
            }
            (oracle, subject) => {
                let oracle_accepts = oracle.is_ok();
                let refusal = oracle.err().or(subject.as_ref().err().copied());
                let refusal = refusal.unwrap_or(ErrorKind::Internal);
                let what = What::OneSided {
                    oracle_accepts,
                    refusal: Refused::Error(refusal),
                    violations: Vec::new(),
                };
                report.found(finding(Step::Prepared, what), self.rules);
                // What the oracle has no file for is held against the footprint all the same.
                if let Ok(subject) = subject {
                    report.edits += 1;
                    report.inside += usize::from(self.subject.rewrites_whole_packets().is_none());
                    for text in self.verify(facts, &source, footprint, &subject, self.subject).0 {
                        report.found(finding(Step::SubjectFile, What::Violation(text)), self.rules);
                    }
                }
                return;
            }
        };
        report.edits += 1;
        report.inside += usize::from(self.subject.rewrites_whole_packets().is_none());
        let mut reads = Vec::new();
        let mut verified = Vec::new();
        for (bytes, backend) in [(&oracle, self.oracle), (&subject, self.subject)] {
            let (violations, read) = self.verify(facts, &source, footprint, bytes, backend);
            reads.extend(read);
            verified.push(violations);
        }
        if let [oracle, subject] = verified.as_slice() {
            self.judge(case, oracle, subject, report);
        }
        let [oracle, subject] = reads.as_slice() else {
            return;
        };
        report.count(oracle, subject, Scope::Everything);
        for mismatch in compare(oracle, subject, Scope::Everything) {
            report.found(finding(Step::Prepared, What::Tag(mismatch)), self.rules);
        }
    }
}

impl Shadow<'_> {
    /// The verification of the transaction on a prepared file, and the oracle's reading of it.
    fn verify(
        &self,
        facts: &FileFacts,
        source: &[u8],
        footprint: &plan::Footprint,
        bytes: &[u8],
        backend: &dyn MetadataBackend,
    ) -> (BTreeSet<String>, Option<Snapshot>) {
        let after = Structure::of(bytes);
        let mut violations: BTreeSet<String> = inspect::compare(&facts.structure, &after, &footprint.containers)
            .into_iter()
            .collect();
        let whole_packets = backend.rewrites_whole_packets();
        if whole_packets.is_none() {
            violations.extend(inspect::compare_inside(
                (&facts.structure, source),
                (&after, bytes),
                footprint,
            ));
        }
        let folder = tempfile::tempdir().expect("a temporary folder");
        let extension = match after {
            Structure::Jpeg(_) => "jpg",
            Structure::Png(_) => "png",
            Structure::Heic(_) => "heic",
        };
        let file = folder.path().join(format!("prepared.{extension}"));
        std::fs::write(&file, bytes).expect("a prepared file is kept for the read");
        let Ok(read) = Reading::of(&file).and_then(|reading| self.oracle_read(&reading)) else {
            violations.insert("the oracle cannot read the prepared file".to_string());
            return (violations, None);
        };
        violations.extend(plan::verify_snapshot(
            &said_once(without_skipped_bytes(in_stored_order(facts.snapshot.clone()))),
            &said_once(without_skipped_bytes(read.clone())),
            footprint,
            whole_packets.as_deref(),
            inspect::moves(&facts.structure, &after),
        ));
        (violations, Some(read))
    }

    /// Compares what the verification says about the two prepared files.
    fn judge(&self, case: &Case, oracle: &BTreeSet<String>, subject: &BTreeSet<String>, report: &mut Report) {
        let finding = |step, what| Finding {
            profile: case.label,
            step,
            what,
        };
        if !oracle.is_empty() && subject.is_empty() {
            let what = What::OneSided {
                oracle_accepts: false,
                refusal: Refused::Verification,
                violations: oracle.iter().cloned().collect(),
            };
            report.found(finding(Step::Prepared, what), self.rules);
        }
        for text in oracle.intersection(subject) {
            report.refused_by_both("verification", text, case.label);
        }
        // What one file violates and the other does not.
        for text in subject.difference(oracle) {
            report.found(finding(Step::SubjectFile, What::Violation(text.clone())), self.rules);
        }
        if !subject.is_empty() {
            for text in oracle.difference(subject) {
                report.found(finding(Step::OracleFile, What::Violation(text.clone())), self.rules);
            }
        }
    }
}

/// The oracle says of a tag of the extended XMP that it is where the standard packet is (observed);
/// the native reader says which of the two parts holds it.
fn in_the_oracles_places(mut snapshot: Snapshot) -> Snapshot {
    for occurrence in &mut snapshot.occurrences {
        if occurrence.path == "JPEG-APP1-ExtendedXMP" {
            occurrence.path = "JPEG-APP1-XMP".to_string();
        }
    }
    snapshot
}

/// Without the oracle's message about bytes between two segments, "[minor] Skipped unknown 5 bytes after
/// JPEG APP1 segment". It names their number and the segment in front of them, so a container that comes
/// or goes there changes its words. That the bytes are kept is the JpegInspector's check.
fn without_skipped_bytes(mut snapshot: Snapshot) -> Snapshot {
    let says_so = |value: &MetadataValue| match value {
        MetadataValue::Scalar(text) => text
            .strip_prefix("[minor] Skipped unknown ")
            .and_then(|rest| rest.split_once(" bytes after JPEG "))
            .and_then(|(count, rest)| Some((count.parse::<u64>().ok()?, rest.split_once(" segment")?)))
            // "[x2]" where there are two such.
            .is_some_and(|(_, (_, more))| more.is_empty() || more.starts_with(" [x")),
        _ => false,
    };
    snapshot
        .occurrences
        .retain(|o| !(o.family0 == NOTES && says_so(&o.value)));
    snapshot
}

/// The oracle's note that the digest of the IPTC block is not current, which it makes for each list of
/// image resources from the digest on, and gives once, with their number ("[x2]").
fn said_once(mut snapshot: Snapshot) -> Snapshot {
    for note in snapshot.occurrences.iter_mut().filter(|o| o.family0 == NOTES) {
        let MetadataValue::Scalar(text) = &mut note.value else {
            continue;
        };
        if let Some((said, _)) = text
            .split_once(" [x")
            .filter(|(said, _)| said.starts_with("IPTCDigest"))
        {
            *text = said.to_string();
        }
    }
    snapshot
}

/// The occurrences of each tag in their stored order: the numbered ones by their number, the one
/// without a number last.
pub fn in_stored_order(mut snapshot: Snapshot) -> Snapshot {
    snapshot
        .occurrences
        .sort_by_key(|o| if o.copy == 0 { u32::MAX } else { o.copy });
    snapshot
}

/// Asks a backend for a prepared file, in a staging folder next to the photo. Returns its bytes
/// or the kind of the refusal, and whether anything else was left in the folder.
pub fn prepare(
    backend: &dyn MetadataBackend,
    photo: &Path,
    facts: &FileFacts,
    footprint: &plan::Footprint,
) -> (std::result::Result<Vec<u8>, ErrorKind>, bool) {
    let folder = photo.parent().expect("a file of the comparison is in a folder");
    let staging = tempfile::Builder::new()
        .prefix("shadow")
        .tempdir_in(folder)
        .expect("a staging folder");
    let name = staging.path().file_name().and_then(|n| n.to_str());
    let extension = photo.extension().and_then(|e| e.to_str()).unwrap_or("jpg");
    let output_name = format!("prepared.{extension}");
    let outcome = backend.prepare(&PrepareRequest {
        source: photo,
        source_sha256: &facts.revision.sha256,
        source_bytes: None,
        staging: name.expect("a staging folder with a plain name"),
        output_name: &output_name,
        footprint,
    });
    let bytes = match outcome {
        Ok(()) => std::fs::read(staging.path().join(&output_name)).map_err(|_| ErrorKind::Io),
        Err(e) => Err(e.kind),
    };
    let others = std::fs::read_dir(staging.path())
        .expect("the staging folder is there")
        .filter(|entry| entry.as_ref().map_or(true, |e| e.file_name() != output_name.as_str()))
        .count();
    (bytes, others > 0)
}
