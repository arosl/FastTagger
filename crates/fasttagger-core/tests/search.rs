//! The search index and the search, against FastPhotoTagger 4.3's recorded searches
//! (`fpt_search.json`) and against themselves: what an update reads, what it takes out, what the
//! index holds, and that searches of 10,000 photos work (SPEC.md §3.2, §15).

mod common;

use fasttagger_core::ErrorKind;
use fasttagger_core::engine::Engine;
use fasttagger_core::keywords::{self, Library};
use fasttagger_core::plan::{FieldDefinition, default_fields};
use fasttagger_core::search::{
    Counted, Entry, FILE_DATE, FILE_PATH, Index, Join, Search, Term, UpdateEvent, UpdateReport, UpdateRequest, Updater,
    VIEWS, filter_values,
};
use fasttagger_core::store::Store;
use fasttagger_core::synth::{self, JpegSpec};
use fasttagger_core::thumbs;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};

/// The photos and the searches that FastPhotoTagger made.
#[derive(Deserialize)]
struct Goldens {
    lists: String,
    photos: BTreeMap<String, Photo>,
    queries: Vec<Query>,
    /// Searches for the path of a photo and for its time, over set 1.
    file_queries: Vec<FileQuery>,
}

#[derive(Deserialize)]
struct FileQuery {
    id: String,
    /// `path` or `modified`.
    field: String,
    /// With `{folder}` for the folder that the photos were in.
    text: String,
    found: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct Photo {
    keywords: Vec<String>,
    caption: String,
    title: String,
    rating: Option<u8>,
    hier: Vec<String>,
}

#[derive(Deserialize)]
struct Query {
    id: String,
    /// 1: the photos whose ID does not start with `n`; 2: all of them.
    set: u8,
    terms: Vec<QueryTerm>,
    /// The photos that FPT found; `None` where it said that the search could not be made.
    found: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct QueryTerm {
    row: i64,
    col: i64,
    link: String,
    fields: BTreeMap<String, String>,
}

/// The searches that FastTagger makes differently on purpose: the row of the classification record
/// (SPEC.md §3.1) that says why, and the reason.
const GOLDEN_DIFFERENCES: &[(&str, &str, &str)] = &[
    (
        "b024",
        "I3",
        "FPT's ExifTool writes a line break of a caption as a full stop, so dog. finds it there",
    ),
    ("e002", "I3", "the same as b024"),
    ("e003", "I3", "the same as b024"),
    (
        "c026",
        "I8",
        "FPT finds nothing for [ ]; here nothing stands between the brackets, which is an error",
    ),
    (
        "a072",
        "I6",
        "{éclair} also finds É, as every other word does; FPT's finds é only",
    ),
    (
        "c007",
        "I8",
        "FPT refuses [dog:puppy], whose tree is not at the top of the lists",
    ),
    (
        "c020",
        "I8",
        "FPT refuses [nature:geyser], whose tree has no other entry",
    ),
];

fn goldens() -> Goldens {
    serde_json::from_str(include_str!("fpt_search.json")).expect("the golden searches are valid JSON")
}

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

/// The fields of the recorded FPT installation.
fn fpt_fields() -> Vec<FieldDefinition> {
    vec![
        field("caption", "XMP-dc:Description"),
        field("keywords", "XMP-dc:Subject"),
        field("hier", "XMP-lr:HierarchicalSubject"),
        field("title", "XMP-dc:Title"),
        field("rating", "XMP-xmp:Rating"),
    ]
}

fn escape(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '&' => "&amp;".to_string(),
            '<' => "&lt;".to_string(),
            '>' => "&gt;".to_string(),
            '"' => "&quot;".to_string(),
            '\n' => "&#10;".to_string(),
            c => c.to_string(),
        })
        .collect()
}

/// A photo with the metadata of one of FPT's photos.
fn photo(of: &Photo) -> Vec<u8> {
    let list = |name: &str, items: &[String], bag: &str| {
        if items.is_empty() {
            return String::new();
        }
        let items: String = items
            .iter()
            .map(|item| format!("<rdf:li>{}</rdf:li>", escape(item)))
            .collect();
        format!("<{name}><rdf:{bag}>{items}</rdf:{bag}></{name}>")
    };
    let text = |name: &str, value: &str| {
        if value.is_empty() {
            return String::new();
        }
        format!(
            "<{name}><rdf:Alt><rdf:li xml:lang='x-default'>{}</rdf:li></rdf:Alt></{name}>",
            escape(value)
        )
    };
    let mut body = list("dc:subject", &of.keywords, "Bag");
    body.push_str(&list("lr:hierarchicalSubject", &of.hier, "Bag"));
    body.push_str(&text("dc:description", &of.caption));
    body.push_str(&text("dc:title", &of.title));
    if let Some(rating) = of.rating {
        body.push_str(&format!("<xmp:Rating>{rating}</xmp:Rating>"));
    }
    let packet = format!(
        "<?xpacket begin='\u{feff}' id='W5M0MpCehiHzreSzNTczkc9d'?>\n\
         <x:xmpmeta xmlns:x='adobe:ns:meta/'>\n\
         <rdf:RDF xmlns:rdf='http://www.w3.org/1999/02/22-rdf-syntax-ns#'>\n\
         <rdf:Description rdf:about='' xmlns:dc='http://purl.org/dc/elements/1.1/' \
         xmlns:lr='http://ns.adobe.com/lightroom/1.0/' xmlns:xmp='http://ns.adobe.com/xap/1.0/'>\n\
         {body}\n</rdf:Description></rdf:RDF></x:xmpmeta>\n<?xpacket end='w'?>"
    );
    synth::jpeg(&JpegSpec {
        segments: vec![synth::xmp_segment(&packet).expect("a packet of a usable size")],
        ..JpegSpec::default()
    })
    .expect("a synthetic JPEG")
}

/// The index of a folder for some fields, brought up to date.
fn indexed(data: &Path, folder: &Path, fields: &[FieldDefinition]) -> (Index, UpdateReport) {
    let mut index = Index::open(data).expect("the index opens");
    let report = update(&mut index, &[folder.to_path_buf()], fields);
    (index, report)
}

fn update(index: &mut Index, folders: &[PathBuf], fields: &[FieldDefinition]) -> UpdateReport {
    index
        .update(
            &UpdateRequest {
                folders: folders.to_vec(),
                fields: fields.to_vec(),
            },
            &AtomicBool::new(false),
            &mut |_| {},
        )
        .expect("the index is updated")
}

fn names_of(paths: &[String]) -> Vec<String> {
    let mut names: Vec<String> = paths
        .iter()
        .map(|path| Path::new(path).file_stem().unwrap().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// The search of a golden query. FPT evaluates the terms in the order of their rows and columns;
/// the first has no link.
fn search_of(query: &Query) -> Search {
    let mut terms: Vec<&QueryTerm> = query.terms.iter().collect();
    terms.sort_by_key(|term| (term.row, term.col));
    Search {
        terms: terms
            .into_iter()
            .map(|term| Term {
                join: if term.link == "OR" { Join::Or } else { Join::And },
                entries: term
                    .fields
                    .iter()
                    .map(|(field, text)| Entry {
                        field: field.clone(),
                        text: text.clone(),
                    })
                    .collect(),
            })
            .collect(),
    }
}

fn lists(text: &str) -> Library {
    Library::build(&[keywords::parse("lists.txt", text.as_bytes())])
}

#[test]
fn the_searches_of_fpt_find_the_same_photos() {
    let goldens = goldens();
    let lists = lists(&goldens.lists);
    let dir = tempfile::tempdir().unwrap();
    // Set 1 has no photo that FPT did not have yet; set 2 has all of them.
    let mut wrong = Vec::new();
    let mut checked = 0;
    for set in [1u8, 2] {
        let root = dir.path().join(format!("photos-{set}"));
        std::fs::create_dir(&root).unwrap();
        for (name, of) in &goldens.photos {
            if set == 1 && name.starts_with('n') {
                continue;
            }
            std::fs::write(root.join(format!("{name}.jpg")), photo(of)).unwrap();
        }
        let data = dir.path().join(format!("data-{set}"));
        let (index, report) = indexed(&data, &root, &fpt_fields());
        assert_eq!(report.unreadable_count, 0, "{report:?}");
        assert_eq!(report.photos, if set == 1 { 73 } else { 93 });
        for query in goldens.queries.iter().filter(|query| query.set == set) {
            checked += 1;
            let found = index
                .search(&search_of(query), &fpt_fields(), Ok(&lists))
                .map(|result| names_of(&result.photos));
            let same = match (&found, &query.found) {
                (Ok(found), Some(expected)) => {
                    let mut expected = expected.clone();
                    expected.sort();
                    *found == expected
                }
                (Err(_), None) => true,
                _ => false,
            };
            let difference = GOLDEN_DIFFERENCES.iter().find(|(id, ..)| *id == query.id);
            match (same, difference) {
                (true, None) | (false, Some(_)) => {}
                (true, Some((id, row, why))) => wrong.push(format!("{id}: no difference any more ({row}: {why})")),
                (false, None) => wrong.push(format!(
                    "{}: {:?}\n  FPT:        {:?}\n  FastTagger: {:?}",
                    query.id,
                    query.terms.iter().map(|term| &term.fields).collect::<Vec<_>>(),
                    query.found,
                    found.as_ref().map_err(|e| e.message.clone()),
                )),
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of {checked} searches differ:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    assert!(checked > 200, "{checked}");
    // Each difference names a row that the classification record has, and a search that the goldens have.
    let assumptions = common::assumptions("the rows that the differences from FPT's searches cite");
    for (id, row, why) in GOLDEN_DIFFERENCES {
        assert!(goldens.queries.iter().any(|query| query.id == *id), "{id}");
        assert!(!why.is_empty(), "{id}");
        if let Some(assumptions) = &assumptions {
            assert!(
                assumptions.lines().any(|line| line.starts_with(&format!("| {row} |"))),
                "{id} cites {row}, which the classification record does not have"
            );
        }
    }
}

/// What FPT found for a path or a time, in the same folder structure. Paths of Windows are other
/// texts than the recorded ones.
#[test]
fn the_searches_of_fpt_for_paths_and_times_find_the_same_photos() {
    if cfg!(windows) {
        common::report("NOT_RUN: the recorded paths are of another system");
        return;
    }
    let goldens = goldens();
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("photos").join("repo");
    std::fs::create_dir_all(&folder).unwrap();
    let when = SystemTime::UNIX_EPOCH + Duration::from_secs(1_795_621_200);
    for (name, of) in goldens.photos.iter().filter(|(name, _)| !name.starts_with('n')) {
        let path = folder.join(format!("{name}.jpg"));
        std::fs::write(&path, photo(of)).unwrap();
        common::set_modified(&path, when);
    }
    let (index, report) = indexed(
        &dir.path().join("data"),
        dir.path().join("photos").as_path(),
        &fpt_fields(),
    );
    assert_eq!(report.photos, 73, "{report:?}");
    let mut wrong = Vec::new();
    for query in &goldens.file_queries {
        let field = if query.field == "path" { FILE_PATH } else { FILE_DATE };
        let text = query.text.replace("{folder}", &folder.to_string_lossy());
        let search = Search {
            terms: vec![Term {
                join: Join::And,
                entries: vec![Entry {
                    field: field.to_string(),
                    text,
                }],
            }],
        };
        let found = index
            .search(&search, &fpt_fields(), Err("no lists"))
            .map(|result| names_of(&result.photos));
        let same = match (&found, &query.found) {
            (Ok(found), Some(expected)) => {
                let mut expected = expected.clone();
                expected.sort();
                *found == expected
            }
            (Err(_), None) => true,
            _ => false,
        };
        if !same {
            wrong.push(format!("{}: {}: {:?} {found:?}", query.id, query.text, query.found));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    assert_eq!(goldens.file_queries.len(), 17);
}

/// Writes a photo with these keywords.
fn keyword_photo(path: &Path, keywords: &[&str]) {
    let jpeg = synth::jpeg(&JpegSpec {
        segments: vec![synth::xmp_segment(&synth::xmp_packet(keywords)).unwrap()],
        ..JpegSpec::default()
    })
    .unwrap();
    std::fs::write(path, jpeg).unwrap();
}

/// Makes a file seem as it was `seconds` ago, so that the index must notice the change by its time.
fn older(path: &Path, seconds: u64) {
    let when = SystemTime::now() - Duration::from_secs(seconds);
    common::set_modified(path, when);
}

fn fields() -> Vec<FieldDefinition> {
    vec![field("keywords", "XMP-dc:Subject"), field("title", "XMP-dc:Title")]
}

fn keywords_search(text: &str) -> Search {
    Search {
        terms: vec![Term {
            join: Join::And,
            entries: vec![Entry {
                field: "keywords".to_string(),
                text: text.to_string(),
            }],
        }],
    }
}

fn found(index: &Index, text: &str, fields: &[FieldDefinition]) -> Vec<String> {
    names_of(
        &index
            .search(&keywords_search(text), fields, Err("no lists"))
            .unwrap()
            .photos,
    )
}

#[test]
fn an_update_reads_what_is_new_or_changed_and_takes_out_what_is_gone() {
    let dir = tempfile::tempdir().unwrap();
    let photos = dir.path().join("photos");
    let sub = photos.join("trips").join("2026");
    std::fs::create_dir_all(&sub).unwrap();
    // FastTagger's own folder next to the photos is not indexed (SPEC.md §8.8).
    let own = photos.join(".fasttagger").join("originals");
    std::fs::create_dir_all(&own).unwrap();
    keyword_photo(&photos.join("a.jpg"), &["dog"]);
    keyword_photo(&sub.join("b.JPEG"), &["cat"]);
    keyword_photo(&own.join("c.jpg"), &["dog"]);
    std::fs::write(photos.join("notes.txt"), "dog").unwrap();
    std::fs::write(photos.join("d.gif"), "dog").unwrap();
    for file in [photos.join("a.jpg"), sub.join("b.JPEG")] {
        older(&file, 1000);
    }
    let (mut index, report) = indexed(&dir.path().join("data"), &photos, &fields());
    assert_eq!((report.photos, report.read, report.removed), (2, 2, 0), "{report:?}");
    assert_eq!(found(&index, "dog", &fields()), ["a"]);
    assert_eq!(found(&index, "cat", &fields()), ["b"]);
    let status = index.status(&fields()).unwrap();
    assert_eq!((status.photos, status.unreadable, status.out_of_date), (2, 0, false));
    assert!(status.updated_ms.is_some());

    // Nothing has changed: nothing is read.
    let report = update(&mut index, std::slice::from_ref(&photos), &fields());
    assert_eq!((report.photos, report.read, report.removed), (2, 0, 0), "{report:?}");

    // A new photo, a changed one and a photo that is gone.
    keyword_photo(&sub.join("e.jpg"), &["dog"]);
    keyword_photo(&photos.join("a.jpg"), &["bird"]);
    std::fs::remove_file(sub.join("b.JPEG")).unwrap();
    let report = update(&mut index, std::slice::from_ref(&photos), &fields());
    assert_eq!((report.photos, report.read, report.removed), (2, 2, 1), "{report:?}");
    assert_eq!(found(&index, "dog", &fields()), ["e"]);
    assert_eq!(found(&index, "bird", &fields()), ["a"]);

    // A folder that is taken out of the request takes its photos with it.
    let other = dir.path().join("other");
    std::fs::create_dir(&other).unwrap();
    keyword_photo(&other.join("z.jpg"), &["zebra"]);
    let report = update(&mut index, &[photos.clone(), other.clone()], &fields());
    assert_eq!(report.photos, 3);
    let report = update(&mut index, std::slice::from_ref(&other), &fields());
    assert_eq!((report.photos, report.removed), (1, 2));
    assert_eq!(found(&index, "zebra", &fields()), ["z"]);

    // A folder in another one of the request is in it once.
    let report = update(&mut index, &[photos.clone(), sub.clone(), other], &fields());
    assert_eq!((report.photos, report.read), (3, 2), "{report:?}");
}

#[test]
fn a_folder_that_cannot_be_listed_keeps_its_photos() {
    let dir = tempfile::tempdir().unwrap();
    let photos = dir.path().join("photos");
    std::fs::create_dir(&photos).unwrap();
    keyword_photo(&photos.join("a.jpg"), &["dog"]);
    let (mut index, _) = indexed(&dir.path().join("data"), &photos, &fields());
    // The drive with the photos is not connected: its folder is not there.
    let gone = dir.path().join("moved-away");
    std::fs::rename(&photos, &gone).unwrap();
    let report = update(&mut index, std::slice::from_ref(&photos), &fields());
    assert_eq!((report.photos, report.removed), (1, 0), "{report:?}");
    assert_eq!(report.folders.len(), 1);
    assert_eq!(found(&index, "dog", &fields()), ["a"]);
    std::fs::rename(&gone, &photos).unwrap();
    let report = update(&mut index, &[photos], &fields());
    assert!(report.folders.is_empty());
}

#[test]
fn links_are_not_followed_and_other_names_are_not_photos() {
    let dir = tempfile::tempdir().unwrap();
    let photos = dir.path().join("photos");
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(&photos).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    keyword_photo(&outside.join("a.jpg"), &["dog"]);
    if common::symlink_file(&outside.join("a.jpg"), &photos.join("link.jpg")).is_err() {
        // Windows gives symbolic links only to an administrator.
        common::report("NOT_RUN: no symbolic link can be made here");
        return;
    }
    let (index, report) = indexed(&dir.path().join("data"), &photos, &fields());
    assert_eq!((report.photos, report.skipped), (0, 1));
    assert!(found(&index, "dog", &fields()).is_empty());
}

/// What macOS writes beside a file on exFAT, FAT and many shares, `._` and its name, is no photo
/// (an AppleDouble companion), even where it holds what a photo does, and is not counted as one that is skipped.
#[test]
fn an_apple_double_companion_is_no_photo() {
    let dir = tempfile::tempdir().unwrap();
    let photos = dir.path().join("photos");
    std::fs::create_dir_all(&photos).unwrap();
    keyword_photo(&photos.join("a.jpg"), &["dog"]);
    keyword_photo(&photos.join("._a.jpg"), &["cat"]);
    keyword_photo(&photos.join("._gone.JPG"), &["cat"]);
    let (index, report) = indexed(&dir.path().join("data"), &photos, &fields());
    assert_eq!((report.photos, report.skipped), (1, 0));
    assert_eq!(names_of(&found(&index, "dog", &fields())), ["a"]);
    assert!(found(&index, "cat", &fields()).is_empty());
}

#[test]
fn what_cannot_be_read_is_in_the_index_and_no_search_finds_it() {
    let dir = tempfile::tempdir().unwrap();
    let photos = dir.path().join("photos");
    std::fs::create_dir(&photos).unwrap();
    std::fs::write(photos.join("broken.jpg"), b"this is no JPEG").unwrap();
    keyword_photo(&photos.join("a.jpg"), &["dog"]);
    let (mut index, report) = indexed(&dir.path().join("data"), &photos, &fields());
    assert_eq!(
        (report.photos, report.read, report.unreadable_count),
        (2, 2, 1),
        "{report:?}"
    );
    assert!(report.unreadable[0].path.ends_with("broken.jpg"));
    assert_eq!(index.status(&fields()).unwrap().unreadable, 1);
    let result = index.search(&keywords_search("-dog"), &fields(), Err("")).unwrap();
    assert!(result.photos.is_empty() && result.unreadable == 1, "{result:?}");
    // It is read again at every update.
    let report = update(&mut index, &[photos], &fields());
    assert_eq!((report.read, report.unreadable_count), (1, 1));
}

#[test]
fn a_value_that_is_not_read_is_unknown_and_not_missing() {
    let dir = tempfile::tempdir().unwrap();
    let photos = dir.path().join("photos");
    std::fs::create_dir(&photos).unwrap();
    keyword_photo(&photos.join("a.jpg"), &["dog"]);
    // FastTagger does not read this tag.
    let with_unknown = [
        field("keywords", "XMP-dc:Subject"),
        field("size", "Composite:ImageSize"),
    ];
    let (index, _) = indexed(&dir.path().join("data"), &photos, &with_unknown);
    let search = |text: &str| Search {
        terms: vec![Term {
            join: Join::And,
            entries: vec![Entry {
                field: "size".to_string(),
                text: text.to_string(),
            }],
        }],
    };
    for text in ["x", "-x", "<\" \"", "count=0"] {
        let result = index.search(&search(text), &with_unknown, Err("")).unwrap();
        assert_eq!((result.photos.len(), result.unknown), (0, 1), "{text}");
    }
    // Joined with OR, the photo is found by the other term.
    let mut or = search("x");
    or.terms.push(Term {
        join: Join::Or,
        entries: vec![Entry {
            field: "keywords".to_string(),
            text: "dog".to_string(),
        }],
    });
    let result = index.search(&or, &with_unknown, Err("")).unwrap();
    assert_eq!((names_of(&result.photos), result.unknown), (vec!["a".to_string()], 0));
}

#[test]
fn changed_fields_are_read_anew_and_the_search_says_so_before() {
    let dir = tempfile::tempdir().unwrap();
    let photos = dir.path().join("photos");
    std::fs::create_dir(&photos).unwrap();
    keyword_photo(&photos.join("a.jpg"), &["dog"]);
    let (mut index, _) = indexed(&dir.path().join("data"), &photos, &fields());
    // The title is read from another tag: the index does not hold it.
    let changed = vec![field("keywords", "XMP-dc:Subject"), field("title", "IPTC:ObjectName")];
    assert!(index.status(&changed).unwrap().out_of_date);
    let title = Search {
        terms: vec![Term {
            join: Join::And,
            entries: vec![Entry {
                field: "title".to_string(),
                text: "x".to_string(),
            }],
        }],
    };
    let refused = index.search(&title, &changed, Err("")).unwrap_err();
    assert_eq!(refused.kind, ErrorKind::InvalidInput);
    assert!(refused.message.contains("Update the index"), "{}", refused.message);
    // A field that did not change is searched on.
    assert_eq!(found(&index, "dog", &changed), ["a"]);
    let report = update(&mut index, &[photos], &changed);
    assert_eq!((report.photos, report.read), (1, 1));
    assert!(!index.status(&changed).unwrap().out_of_date);
    assert!(index.search(&title, &changed, Err("")).unwrap().photos.is_empty());
    // A field that is not there any more is said too.
    let gone = Search {
        terms: vec![Term {
            join: Join::And,
            entries: vec![Entry {
                field: "nowhere".to_string(),
                text: "x".to_string(),
            }],
        }],
    };
    assert!(index.search(&gone, &changed, Err("")).is_err());
}

#[test]
fn an_update_that_is_stopped_is_gone_on_with_and_takes_nothing_out() {
    let dir = tempfile::tempdir().unwrap();
    let photos = dir.path().join("photos");
    for number in 0..500 {
        let folder = photos.join(format!("f{}", number / 50));
        std::fs::create_dir_all(&folder).unwrap();
        keyword_photo(&folder.join(format!("p{number:03}.jpg")), &["dog"]);
    }
    let mut index = Index::open(&dir.path().join("data")).unwrap();
    let stop = AtomicBool::new(false);
    let request = UpdateRequest {
        folders: vec![photos.clone()],
        fields: fields(),
    };
    // Stopped when the sixth folder begins.
    let report = index
        .update(&request, &stop, &mut |at| {
            if at.found >= 250 {
                stop.store(true, Ordering::SeqCst);
            }
        })
        .unwrap();
    let before = report.photos;
    assert_eq!((report.cancelled, before), (true, 250), "{report:?}");
    assert!(index.status(&fields()).unwrap().updated_ms.is_none());
    // What was read is kept, and the rest is read by the next one.
    stop.store(false, Ordering::SeqCst);
    let report = index.update(&request, &stop, &mut |_| {}).unwrap();
    assert_eq!(report.photos, 500);
    assert!(report.read < 500, "{report:?}");
    assert!(!report.cancelled);
}

#[test]
fn the_updater_thread_reports_and_stops_when_it_is_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let photos = dir.path().join("photos");
    std::fs::create_dir(&photos).unwrap();
    for number in 0..50 {
        keyword_photo(&photos.join(format!("p{number:02}.jpg")), &["dog"]);
    }
    let request = UpdateRequest {
        folders: vec![photos],
        fields: fields(),
    };
    let (sender, events) = mpsc::channel();
    let updater = Updater::start(
        dir.path().join("data"),
        request.clone(),
        Arc::new(AtomicBool::new(false)),
        move |event| {
            let _ = sender.send(event);
        },
    )
    .unwrap();
    let finished = loop {
        match events
            .recv_timeout(Duration::from_secs(120))
            .expect("the update reports")
        {
            UpdateEvent::Progress(at) => assert!(at.read <= 50),
            UpdateEvent::Finished(result) => break result.unwrap(),
        }
    };
    assert_eq!((finished.photos, finished.read), (50, 50));
    drop(updater);

    // Dropped in the middle, it stops; nothing is wrong with what it read.
    let cancel = Arc::new(AtomicBool::new(true));
    let updater = Updater::start(dir.path().join("data"), request, cancel, |_| {}).unwrap();
    drop(updater);
    let index = Index::open(&dir.path().join("data")).unwrap();
    assert_eq!(index.status(&fields()).unwrap().photos, 50);
}

#[test]
fn dates_and_paths_are_searched_as_fpt_does() {
    let dir = tempfile::tempdir().unwrap();
    let photos = dir.path().join("Photos").join("Animals");
    std::fs::create_dir_all(&photos).unwrap();
    keyword_photo(&photos.join("Dog.jpg"), &["dog"]);
    let when = SystemTime::UNIX_EPOCH + Duration::from_secs(1_342_997_121);
    common::set_modified(&photos.join("Dog.jpg"), when);
    let (index, _) = indexed(&dir.path().join("data"), dir.path(), &fields());
    let search = |field: &str, text: &str| Search {
        terms: vec![Term {
            join: Join::And,
            entries: vec![Entry {
                field: field.to_string(),
                text: text.to_string(),
            }],
        }],
    };
    let matches = |field: &str, text: &str| {
        !index
            .search(&search(field, text), &fields(), Err(""))
            .unwrap()
            .photos
            .is_empty()
    };
    // The path is searched with regard to case, and the photo's own name is part of it.
    assert!(matches(FILE_PATH, "Dog") && !matches(FILE_PATH, "dog.jpg") && !matches(FILE_PATH, "/photos/"));
    assert!(matches(FILE_PATH, "Animals") && matches(FILE_PATH, "\"Photos/Animals\"") == cfg!(not(windows)));
    // The date is the time of the last change, in GMT.
    for found in ["2012", "2012:07", ">2000", "+>=2012:07:22 +<2012:07:23", "\"22:45:21\""] {
        assert!(matches(FILE_DATE, found), "{found}");
    }
    for nothing in [">2013", "2011", "<2012", "\"22:45:22\""] {
        assert!(!matches(FILE_DATE, nothing), "{nothing}");
    }
}

/// What the index holds of a field is what the Metadata panel shows of it, for photos of every
/// synthetic profile.
#[test]
fn the_index_holds_what_the_panel_shows_for_every_profile() {
    let dir = tempfile::tempdir().unwrap();
    let photos = dir.path().join("photos");
    std::fs::create_dir(&photos).unwrap();
    let mut files = Vec::new();
    let jpegs = common::profiles::all().into_iter().map(|p| (p.name, p.bytes, "jpg"));
    let pngs = common::png::all().into_iter().map(|p| (p.name, p.bytes, "png"));
    let damaged = common::png::unverifiable().into_iter();
    let damaged = damaged.map(|(name, bytes, _)| (name, bytes, "png"));
    let heics = common::heic::all().into_iter().map(|p| (p.name, p.bytes, "heic"));
    let refused = common::heic::unverifiable()
        .into_iter()
        .chain(common::heic::unverifiable_xmp());
    let refused = refused.map(|(name, bytes, _)| (name, bytes, "heic"));
    for (name, bytes, extension) in jpegs.chain(pngs).chain(damaged).chain(heics).chain(refused) {
        let file = photos.join(format!("{}.{extension}", name.replace(['/', ' '], "-")));
        std::fs::write(&file, &bytes).unwrap();
        files.push(file);
    }
    let fields = default_fields();
    let engine = Engine::open(&dir.path().join("data")).expect("the engine opens");
    let (index, report) = indexed(&dir.path().join("index"), &photos, &fields);
    assert_eq!(report.unreadable_count, 0, "{:?}", report.unreadable);
    let mut compared = 0;
    for file in &files {
        let view = match engine.view(file) {
            Ok(view) => view,
            Err(e) => {
                let shown = index.values(&file.to_string_lossy()).unwrap();
                assert!(
                    shown.is_none() || e.kind == ErrorKind::Backend,
                    "{}: {e}",
                    file.display()
                );
                continue;
            }
        };
        let held = index
            .values(&file.to_string_lossy())
            .unwrap()
            .expect("the photo is in the index");
        for (field, (shown, held)) in fields.iter().zip(view.fields.iter().map(|f| &f.value).zip(&held)) {
            assert_eq!(shown, held, "{} of {}", field.id, file.display());
            compared += 1;
        }
    }
    assert!(compared > 100, "{compared}");
}

/// PNGs and HEICs are in the index as JPEGs are, also with their tags behind the picture, whose data is not read for
/// it.
#[test]
fn photos_of_every_format_are_found_together() {
    use common::heic;
    use common::png::{iptc, photo, photo_behind, xmp};
    let dir = tempfile::tempdir().unwrap();
    let photos = dir.path().join("photos");
    std::fs::create_dir(&photos).unwrap();
    keyword_photo(&photos.join("a.jpg"), &["dog"]);
    for (name, bytes) in [
        ("b.png", photo(vec![xmp(&["dog"])])),
        ("c.PNG", photo_behind(vec![xmp(&["dog"])])),
        ("d.png", photo(vec![iptc(&["dog"])])),
        ("e.png", photo(vec![xmp(&["cat"])])),
        ("f.png", b"no picture".to_vec()),
        ("g.heic", heic::photo(Some(heic::xmp(2, &["dog"])))),
        (
            "h.HEIC",
            heic::phone(2, 2, Some(synth::xmp_packet(&["dog"]).as_bytes())).bytes(),
        ),
        ("i.heif", heic::photo(Some(heic::deflated(2, &["dog"])))),
        ("j.heic", heic::photo(Some(heic::xmp(2, &["cat"])))),
        ("k.heic", heic::photo(None)),
        // The packet of another picture in the file is not the photo's.
        (
            "l.heic",
            heic::Layout::simple(
                vec![heic::gain_map(2, 9), heic::xmp(3, &["dog"])],
                vec![(b"auxl", 2, vec![1]), (b"cdsc", 3, vec![2])],
            )
            .bytes(),
        ),
        ("m.hif", b"no picture".to_vec()),
    ] {
        std::fs::write(photos.join(name), bytes).unwrap();
    }
    let fields = [field("keywords", "MWG:Keywords")];
    let (index, report) = indexed(&dir.path().join("data"), &photos, &fields);
    assert_eq!(
        (report.photos, report.unreadable_count),
        (13, 2),
        "{:?}",
        report.unreadable
    );
    assert_eq!(found(&index, "dog", &fields), ["a", "b", "c", "d", "g", "h", "i"]);
}

/// The tagging loop and the index at 10,000 photos: an update of them, one after a change, and a
/// search, each within a generous bound (`cargo test` runs this in a debug build too).
#[test]
fn ten_thousand_photos_are_indexed_updated_and_searched() {
    let count: u32 = 10_000;
    let dir = tempfile::tempdir().unwrap();
    let photos = dir.path().join("photos");
    for folder in 0..7 {
        std::fs::create_dir_all(photos.join(format!("f{folder}"))).unwrap();
    }
    for number in 0..count {
        let path = photos
            .join(format!("f{}", number % 7))
            .join(format!("IMG_{number:05}.jpg"));
        let mut keywords = vec![format!("serial {number}")];
        if number % 100 == 0 {
            keywords.push("every hundredth".to_string());
        }
        let keywords: Vec<&str> = keywords.iter().map(String::as_str).collect();
        keyword_photo(&path, &keywords);
    }
    let started = Instant::now();
    let (mut index, report) = indexed(&dir.path().join("data"), &photos, &fields());
    let first = started.elapsed();
    assert_eq!((report.photos, report.read), (10_000, 10_000));
    let started = Instant::now();
    let report = update(&mut index, std::slice::from_ref(&photos), &fields());
    let again = started.elapsed();
    assert_eq!((report.read, report.removed), (0, 0));

    let started = Instant::now();
    let result = index
        .search(&keywords_search("{every hundredth}"), &fields(), Err(""))
        .unwrap();
    let one = started.elapsed();
    assert_eq!(result.photos.len(), 100);
    assert_eq!(result.searched, 10_000);
    // Folders, then names in the order of the grid.
    assert!(result.photos[0].contains("f0") && result.photos[99].contains("f6"));
    let started = Instant::now();
    let result = index
        .search(
            &Search {
                terms: vec![
                    Term {
                        join: Join::And,
                        entries: vec![Entry {
                            field: "keywords".into(),
                            text: "-serial".into(),
                        }],
                    },
                    Term {
                        join: Join::Or,
                        entries: vec![Entry {
                            field: "keywords".into(),
                            text: "+\"serial 42\" -0".into(),
                        }],
                    },
                ],
            },
            &fields(),
            Err(""),
        )
        .unwrap();
    let many = started.elapsed();
    let expected = (0..count)
        .filter(|n| !format!("serial {n}").contains('0') && format!("serial {n}").contains("serial 42"))
        .count();
    assert_eq!(result.photos.len(), expected);
    // All of them found, and listed for the grid, as the window does it for "View the Photos".
    let result = index.search(&keywords_search("serial"), &fields(), Err("")).unwrap();
    assert_eq!(result.photos.len(), 10_000);
    let paths: Vec<PathBuf> = result.photos.iter().map(PathBuf::from).collect();
    let started = Instant::now();
    let listing = thumbs::list_photos(&paths);
    let listed = started.elapsed();
    assert_eq!((listing.entries.len(), listing.unreadable_entries), (10_000, 0));

    // The Metadata Explorer, its Search and its export, and a view of each of them (SPEC.md §3.2).
    let started = Instant::now();
    let store = Store::open(&dir.path().join("data")).unwrap();
    store.count_views(&result.photos).unwrap();
    let views = store.views().unwrap();
    let explored = index.explore("keywords", &fields(), &views).unwrap();
    assert_eq!((explored.all, explored.searched), (10_001, 10_000));
    assert_eq!(explored.values[0].value, "every hundredth");
    assert_eq!(explored.values[1].value, "serial 0");
    assert_eq!(explored.values[10_000].value, "serial 9999", "numbers in their order");
    let left = filter_values(explored.values, "hundred", Err("")).unwrap();
    assert_eq!(left.len(), 1);
    let values: Vec<String> = left.into_iter().map(|counted| counted.value).collect();
    let by_value = index.find_values("keywords", &values, &fields(), &views).unwrap();
    assert_eq!(by_value.photos.len(), 100);
    let viewed = index.explore(VIEWS, &fields(), &views).unwrap();
    assert_eq!(
        viewed.values,
        [Counted {
            value: "1".to_string(),
            photos: 10_000
        }]
    );
    let file = dir.path().join("export.csv");
    let exported = index.export_csv(&file, &fields(), &views).unwrap();
    assert_eq!(exported.photos, 10_000);
    let text = std::fs::read_to_string(&file).unwrap();
    assert_eq!(text.lines().count(), 10_001);
    let explorer = started.elapsed();
    common::report(&format!(
        "10,000 photos: first update {first:.1?}, update without changes {again:.1?}, searches {one:.1?} and {many:.1?}, all listed {listed:.1?}, viewed, explored, filtered, searched by value and exported {explorer:.1?}"
    ));
    let limit = Duration::from_secs(if cfg!(debug_assertions) { 90 } else { 30 });
    assert!(first < limit && again < limit && one < limit && many < limit && listed < limit && explorer < limit);
}

/// The photos of the explorer's tests: lists with an item twice and in two cases, a text, a rating, a
/// photo without a title, and one that is no JPEG.
fn explorer_photos(folder: &Path) {
    std::fs::create_dir_all(folder).unwrap();
    let with = |keywords: &[&str], title: &str, caption: &str, rating: Option<u8>| Photo {
        keywords: keywords.iter().map(|k| k.to_string()).collect(),
        caption: caption.to_string(),
        title: title.to_string(),
        rating,
        hier: Vec::new(),
    };
    for (name, of) in [
        (
            "a.jpg",
            with(
                &["Paris", "dog", "Paris"],
                "Eiffel tower",
                "One\tline\nand \"two\"",
                Some(3),
            ),
        ),
        ("b.jpg", with(&["paris", "Dog"], "Eiffel tower", "", None)),
        ("c.jpg", with(&["Paris"], "", "", None)),
    ] {
        std::fs::write(folder.join(name), photo(&of)).unwrap();
    }
    std::fs::write(folder.join("broken.jpg"), b"this is no JPEG").unwrap();
}

fn counted(values: &[(&str, usize)]) -> Vec<Counted> {
    let counted = values.iter().map(|(value, photos)| Counted {
        value: value.to_string(),
        photos: *photos,
    });
    counted.collect()
}

/// The Metadata Explorer (as FPT's, SPEC.md §3.2): each value of a field with the
/// number of photos that hold it, upper and lower case apart; filters as rows of a search; its Search
/// finds the photos of the values exactly.
#[test]
fn the_explorer_counts_the_photos_of_each_value_and_filters_and_searches_them() {
    let dir = tempfile::tempdir().unwrap();
    let photos = dir.path().join("photos");
    explorer_photos(&photos);
    let mut fields = fpt_fields();
    // FastTagger does not read this tag: its values are unknown, not missing.
    fields.push(field("size", "Composite:ImageSize"));
    let (index, report) = indexed(&dir.path().join("data"), &photos, &fields);
    assert_eq!((report.photos, report.unreadable_count), (4, 1));
    let a = photos.join("a.jpg").to_string_lossy().into_owned();
    let views = HashMap::from([(a.clone(), 2_u64)]);

    let keywords = index.explore("keywords", &fields, &views).unwrap();
    assert_eq!(
        keywords.values,
        counted(&[("Dog", 1), ("dog", 1), ("Paris", 2), ("paris", 1)]),
        "an item that a photo holds twice is one photo"
    );
    assert_eq!(
        (keywords.all, keywords.searched, keywords.unknown, keywords.unreadable),
        (4, 3, 0, 1)
    );
    let titles = index.explore("title", &fields, &views).unwrap();
    assert_eq!(
        titles.values,
        counted(&[("Eiffel tower", 2)]),
        "a text is one value, a blank none"
    );
    let captions = index.explore("caption", &fields, &views).unwrap();
    assert_eq!(captions.values, counted(&[("One\tline\nand \"two\"", 1)]));
    let ratings = index.explore("rating", &fields, &views).unwrap();
    assert_eq!(ratings.values, counted(&[("3", 1)]));
    let sizes = index.explore("size", &fields, &views).unwrap();
    assert!(sizes.values.is_empty());
    assert_eq!(sizes.unknown, 3);
    let viewed = index.explore(VIEWS, &fields, &views).unwrap();
    assert_eq!(viewed.values, counted(&[("0", 2), ("2", 1)]));
    let gone = index.explore("gone", &fields, &views).unwrap_err();
    assert_eq!(gone.kind, ErrorKind::InvalidInput);

    // Filters, as rows of a search, one on what the one before left (FPT: "iterative").
    let library = lists("animal\n\tdog\n");
    let lists = Ok(&library);
    let filter = |values: &[Counted], text: &str| filter_values(values.to_vec(), text, lists).unwrap();
    let par = filter(&keywords.values, "PAR");
    assert_eq!(par, counted(&[("Paris", 2), ("paris", 1)]), "without regard to case");
    assert_eq!(filter(&par, "{paris}"), par);
    assert!(filter(&par, "dog").is_empty());
    assert_eq!(filter(&keywords.values, "-par"), counted(&[("Dog", 1), ("dog", 1)]));
    assert_eq!(filter(&keywords.values, "[animal]"), counted(&[("Dog", 1), ("dog", 1)]));
    assert_eq!(
        filter(&keywords.values, "  "),
        keywords.values,
        "an empty filter leaves all"
    );
    assert_eq!(filter(&viewed.values, ">=1"), counted(&[("2", 1)]));
    let wrong = filter_values(keywords.values.clone(), "+dog cat", lists).unwrap_err();
    assert!(
        wrong.message.starts_with("Filter: Words with + or -"),
        "{}",
        wrong.message
    );

    // The Search of the explorer: the photos of exactly these values.
    let find = |field: &str, values: &[&str]| {
        let values: Vec<String> = values.iter().map(|value| value.to_string()).collect();
        index.find_values(field, &values, &fields, &views).unwrap()
    };
    assert_eq!(names_of(&find("keywords", &["Paris"]).photos), ["a", "c"]);
    assert_eq!(names_of(&find("keywords", &["Dog", "paris"]).photos), ["b"]);
    assert_eq!(names_of(&find("title", &["Eiffel tower"]).photos), ["a", "b"]);
    assert!(find("title", &["Eiffel"]).photos.is_empty(), "a whole value");
    assert_eq!(names_of(&find(VIEWS, &["0"]).photos), ["b", "c"]);
    let unknown = find("size", &["x"]);
    assert_eq!((unknown.photos.len(), unknown.unknown, unknown.unreadable), (0, 3, 1));
    assert!(index.find_values("keywords", &[], &fields, &views).is_err());
}

/// The export of the explorer (FPT's CSV export, SPEC.md §3.2): every photo of the index, with tabs
/// between the columns, in UTF-8, in the order of the paths; written beside the file and put in its
/// place; never into a photo.
#[test]
fn the_index_is_exported_as_text_with_tabs_and_a_photo_is_never_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let photos = dir.path().join("photos");
    explorer_photos(&photos);
    let fields = fpt_fields();
    let (index, _) = indexed(&dir.path().join("data"), &photos, &fields);
    let path = |name: &str| photos.join(name).to_string_lossy().into_owned();
    let views = HashMap::from([(path("c.jpg"), 4_u64)]);
    let out = dir.path().join("out");
    std::fs::create_dir(&out).unwrap();
    let file = out.join("export.csv");
    std::fs::write(&file, "an older export").unwrap();
    let report = index.export_csv(&file, &fields, &views).unwrap();
    assert_eq!((report.photos, report.unreadable), (4, 1));
    let names: Vec<String> = std::fs::read_dir(&out)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["export.csv"], "nothing is left beside it");
    let text = std::fs::read_to_string(&file).unwrap();
    let lines: Vec<&str> = text.split("\r\n").collect();
    assert_eq!(lines.len(), 6, "{text}");
    assert_eq!(
        lines[0],
        "File path\tFile date (GMT)\tcaption\tkeywords\thier\ttitle\trating\tView count\tNot read"
    );
    let cells = |line: &str| line.split('\t').map(str::to_string).collect::<Vec<_>>();
    // The caption holds a tab, a line break and quotation marks: it is quoted, and the line goes on.
    assert!(lines[1].starts_with(&format!("{}\t", path("a.jpg"))), "{}", lines[1]);
    assert!(lines[1].contains("\t\"One\tline\nand \"\"two\"\"\"\t"), "{}", lines[1]);
    assert!(lines[1].ends_with("\tEiffel tower\t3\t0\t"), "{}", lines[1]);
    let b = cells(lines[2]);
    assert_eq!(b[0], path("b.jpg"));
    assert_eq!(b[3], "paris; Dog;");
    assert_eq!(&b[5..], ["Eiffel tower", "", "0", ""]);
    let broken = cells(lines[3]);
    assert_eq!(broken[0], path("broken.jpg"));
    assert_eq!(&broken[2..7], ["", "", "", "", ""]);
    assert_eq!(broken[7], "0");
    assert!(!broken[8].is_empty(), "why it was not read");
    let c = cells(lines[4]);
    assert_eq!((c[0].as_str(), c[7].as_str()), (path("c.jpg").as_str(), "4"));
    assert_eq!(lines[5], "");
    // The date of each photo, as FPTMODIFYDATE.
    assert_eq!(b[1].len(), "2026:11:25 12:00:00".len());

    // A photo or a folder is never the file, and the export is not written there.
    for refused in [photos.join("a.jpg"), photos.join("new.JPG"), out.clone()] {
        let before = std::fs::read(&refused).ok();
        let e = index.export_csv(&refused, &fields, &views).unwrap_err();
        assert_eq!(e.kind, ErrorKind::InvalidInput, "{refused:?}");
        assert_eq!(std::fs::read(&refused).ok(), before);
    }
    assert!(!photos.join("new.JPG").exists());
    // An index without photos is said, and nothing is written.
    let empty = Index::open(&dir.path().join("empty")).unwrap();
    assert!(empty.export_csv(&out.join("none.csv"), &fields, &views).is_err());
    assert!(!out.join("none.csv").exists());
}

/// The engine counts the views of found photos in its store and never in the photos; the explorer
/// shows them, its filters run in turn, and they are set back to zero (FPT's view counts,
/// SPEC.md §3.2).
#[test]
fn the_engine_counts_views_in_its_store_and_explores_with_filters_in_turn() {
    let lab = common::Lab::new();
    let fields = lab.engine.fields().to_vec();
    let photos = lab.photos();
    let a = lab.photo(
        "a.jpg",
        vec![synth::xmp_segment(&synth::xmp_packet(&["dog", "dingo"])).unwrap()],
    );
    let b = lab.photo("b.jpg", vec![synth::xmp_segment(&synth::xmp_packet(&["cat"])).unwrap()]);
    let before = [std::fs::read(&a).unwrap(), std::fs::read(&b).unwrap()];
    let mut engine = lab.engine;
    let settings = fasttagger_core::engine::Settings {
        repositories: vec![photos.to_string_lossy().into_owned()],
        ..Default::default()
    };
    engine.save_configuration(fields.clone(), settings, "user").unwrap();
    let mut index = Index::open(engine.index_folder()).unwrap();
    update(&mut index, &engine.index_request().unwrap().folders, &fields);
    drop(index);
    let keywords = fields
        .iter()
        .find(|field| field.label == "Keywords")
        .map(|field| field.id.clone())
        .unwrap();
    let explored = engine.explore(&keywords, &[]).unwrap();
    assert_eq!(explored.values, counted(&[("cat", 1), ("dingo", 1), ("dog", 1)]));
    let filters = ["d".to_string(), "-dog".to_string()];
    let explored = engine.explore(&keywords, &filters).unwrap();
    assert_eq!(
        explored.values,
        counted(&[("dingo", 1)]),
        "the second filter on what the first left"
    );
    assert_eq!(explored.all, 3);
    assert!(engine.explore(&keywords, &["+d o".to_string()]).is_err());

    let text = |path: &Path| path.to_string_lossy().into_owned();
    engine.count_views(&[text(&a), text(&b)]).unwrap();
    engine.count_views(&[text(&a)]).unwrap();
    assert_eq!(
        engine.explore(VIEWS, &[]).unwrap().values,
        counted(&[("1", 1), ("2", 1)])
    );
    let twice = engine.find_values(VIEWS, &["2".to_string()]).unwrap();
    assert_eq!(names_of(&twice.photos), ["a"]);
    let file = engine.index_folder().join("export.csv");
    engine.export_index(&file).unwrap();
    let exported = std::fs::read_to_string(&file).unwrap();
    assert!(exported.lines().nth(1).unwrap().contains("\t2\t"), "{exported}");
    assert_eq!(engine.reset_views().unwrap(), 2);
    assert_eq!(engine.explore(VIEWS, &[]).unwrap().values, counted(&[("0", 2)]));
    assert_eq!(
        [std::fs::read(&a).unwrap(), std::fs::read(&b).unwrap()],
        before,
        "no photo is written"
    );
}

#[test]
fn the_engine_keeps_the_last_searches_and_the_saved_ones() {
    let lab = common::Lab::new();
    let fields = lab.engine.fields().to_vec();
    let photos = lab.photos();
    lab.photo("a.jpg", vec![synth::xmp_segment(&synth::xmp_packet(&["dog"])).unwrap()]);
    // Nothing to search is said so.
    assert!(lab.engine.search(&Search::default()).is_err());
    let mut engine = lab.engine;
    // Without search folders there is nothing to update, and it says where they are added.
    let none = engine.index_request().unwrap_err();
    assert!(none.message.contains("Search folders"), "{none:?}");
    let settings = fasttagger_core::engine::Settings {
        repositories: vec![photos.to_string_lossy().into_owned()],
        ..Default::default()
    };
    engine.save_configuration(fields.clone(), settings, "user").unwrap();
    assert_eq!(engine.index_request().unwrap().folders, std::slice::from_ref(&photos));
    // Before the index was made, nothing is found, and it says what there is to do.
    assert_eq!(engine.index_status().unwrap().photos, 0);
    let mut index = Index::open(engine.index_folder()).unwrap();
    let report = update(&mut index, &engine.index_request().unwrap().folders, &fields);
    assert_eq!(report.photos, 1);
    drop(index);
    let dog = keywords_search("dog");
    let result = engine.search(&dog).unwrap();
    assert_eq!(result.photos.len(), 1);
    // A search that finds nothing is kept as well.
    engine.search(&keywords_search("cat")).unwrap();
    engine.search(&dog).unwrap();
    let kept = engine.kept_searches().unwrap();
    assert_eq!(kept.recent.len(), 2);
    assert_eq!(kept.recent[0], dog);
    assert!(engine.save_search(" ", &dog).is_err());
    assert!(engine.save_search("Dogs", &Search::default()).is_err());
    engine.save_search("Dogs", &dog).unwrap();
    engine.save_search("cats", &keywords_search("cat")).unwrap();
    let kept = engine.save_search("dogs", &keywords_search("{dog}")).unwrap();
    assert_eq!(kept.saved.len(), 2, "a name is there once, whatever its case");
    assert_eq!(kept.saved[0].name, "cats");
    assert_eq!(kept.saved[1].name, "dogs");
    let kept = engine.delete_saved_search("DOGS").unwrap();
    assert_eq!(kept.saved.len(), 1);
    // The recent ones end at 100.
    for number in 0..150 {
        engine.search(&keywords_search(&format!("word{number}"))).unwrap();
    }
    assert_eq!(engine.kept_searches().unwrap().recent.len(), 100);

    // Another FastTagger has the same searches.
    let again = common::engine(engine.index_folder());
    assert_eq!(again.kept_searches().unwrap().saved.len(), 1);
}

/// An index file that is damaged, or of another schema, is made anew. Nothing else of the data
/// folder is touched.
#[test]
fn a_damaged_index_is_made_anew() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let photos = dir.path().join("photos");
    std::fs::create_dir(&photos).unwrap();
    keyword_photo(&photos.join("a.jpg"), &["dog"]);
    drop(indexed(&data, &photos, &fields()));
    std::fs::write(data.join("keep.txt"), "mine").unwrap();
    std::fs::write(data.join("search.sqlite3"), vec![7u8; 20_000]).unwrap();
    let mut index = Index::open(&data).unwrap();
    assert_eq!(index.status(&fields()).unwrap().photos, 0);
    assert_eq!(std::fs::read_to_string(data.join("keep.txt")).unwrap(), "mine");
    let report = update(&mut index, &[photos], &fields());
    assert_eq!((report.photos, report.read), (1, 1));
    drop(index);
    let conn = rusqlite_version_bump(&data.join("search.sqlite3"));
    drop(conn);
    let index = Index::open(&data).unwrap();
    assert_eq!(index.status(&fields()).unwrap().photos, 0, "another schema is not read");
}

/// Makes the index look like one of another schema.
fn rusqlite_version_bump(path: &Path) -> rusqlite::Connection {
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.pragma_update(None, "user_version", 99).unwrap();
    conn
}
