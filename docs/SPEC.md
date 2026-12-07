# FastTagger specification

This is the specification of FastTagger: what it does, the requirements it meets and their technical
reasons. Code and tests cite it as `SPEC.md §n`. Where the code and this text differ, the difference
is a bug in one of them, and it is fixed, not left.

FastTagger is a standalone desktop application that tags photos. It replaces FastPhotoTagger (FPT)
for the work people do with it, mostly keyword tagging of JPEG files from keyword lists. It is an
independent program. It does not use FPT's code, and FPT's author does not make or support it.

Contents:

1. Purpose and principles
2. Formats
3. Compatibility with FastPhotoTagger
4. Data safety
5. Metadata domain model
6. File structures and preservation
7. Keyword compiler
8. Local state, journal and backups
9. Per-file transaction
10. Native metadata backend
11. Image browser
12. The window
13. Architecture and code layout
14. Untrusted input, privacy and diagnostics
15. Text for users and other points
16. Access for agents and scripts
17. Testing
18. Distribution, signing and licence
19. Release checks

---

## 1. Purpose and principles

### 1.1 Goals, in order

1. **Standalone and zero-config.** One installer per operating system that works on first launch.
   No Java, no ExifTool, no Perl, no dcraw, ImageMagick or VLC: neither bundled nor expected on the
   machine.
2. **Safe.** Keep recoverable originals and durable tagging intent, within the file-system and
   durability contract of §4. Never silently overwrite external changes. Never report an uncertain
   commit as successful. A wrong but valid batch edit can be undone (restore).
3. **FPT parity for the features in use.** JPEG tagging and keyword lists come first.
4. **Familiar for people who come from FPT.** A "Classic" workflow that is the same where it
   matters, with imported field definitions and keyword lists, and a modern look.
5. **Native metadata code.** FastTagger's own code reads and writes the metadata. No metadata
   program is bundled or started (§10.1).
6. **Missing metadata parts later:** EXIF writing, named operations, maker notes and more formats,
   each when it is needed and only with its own evidence.
7. **Better UI and workflow:** a "Modern" mode beside "Classic", with the same core and storage.

**Targets.** macOS on Apple silicon (arm64) and Windows x64 are the release platforms. Intel Macs
(x86_64) are not supported: there is no x86_64 or universal build. A Linux AppImage is best effort.

### 1.2 Non-goals

A general ExifTool replacement, the FPT Android app, a copy of FPT's Swing look, and any cloud or
network feature.

### 1.3 Behaviour, not code

Only **observable behaviour** counts: what users see and do, and what is written into their image
files. Everything internal is FastTagger's own design.

FastTagger copies the *behaviour* of FPT and of ExifTool, never their code. ExifTool runs only on
development and test machines, unmodified, as a separate program (§10.11). A crate that is a port or
a translation of ExifTool or of FPT is not used, whatever licence it states.

### 1.4 Keep it small

A small, flat code base is a goal in itself.

- **Few layers.** The window calls pure core functions directly. Blocking work (SQLite, metadata,
  file I/O, hashing) goes to **bounded worker threads over channels**, as plain command and result
  enums. That is an execution boundary, not a service, repository or view-model layer. There is no
  generic task framework and no dependency injection.
- **Exactly one project-defined trait,** `MetadataBackend`, because it has two real
  implementations: the native backend of the product and the ExifTool oracle of the tests (§10).
  Implementing traits of Rust or of libraries is fine. Every other abstraction must have two real
  users.
- **The named concepts of §5 are data types and functions, not layers or crates.** "PatchPlanner" is
  a function, "BatchImpact" is a function over plans, "ChangeSet" is a `Vec`, and "MetadataProfile"
  is a few fields on the snapshot.
- **Two crates:** `fasttagger-core` (no GUI; this keeps the logic testable) and `fasttagger` (the
  egui application). Everything else is modules.
- **No async runtime.** OS threads and channels. SQLite through `rusqlite` with plain SQL and no ORM.
  `#[cfg]` functions for platform differences, not a trait.
- **A small dependency budget.** Every crate has a one-line reason in `Cargo.toml`. The metadata
  crates are named in §10.3.
- **Safety stays non-negotiable** (§8, §9). The rules are kept, and each is implemented in the
  simplest code that satisfies it.

### 1.5 A core without a window

Everything works through the core without a window. This is the rule "the window calls core
functions directly", made strict. It also lets the core integration tests drive the full flow.

1. **The window holds no state that the core needs.** Loading a folder, staging, preview and batch
   impact, write, restore and recovery all work through the same core functions without a window.
2. **The core API takes and returns plain data:** operation IDs, impact counts and typed errors that
   serialise cleanly to JSON (`serde`). No type of a window toolkit is in `fasttagger-core`.
3. **All safety checks live in the core**, as three kinds of typed result:
   - **hard refusals** (an unsupported profile, an associated sidecar, too little space, a failed
     verification, a failed folder check): no caller can override them,
   - **reviewable actions** (such as writing a reviewed batch): they need an explicit core call or
     confirmation,
   - **conflicts** (the photo changed elsewhere): they need a new, reviewed plan and never bypass
     the revision checks.

   The window only presents these results, so no caller can bypass a check.
4. **Another FastTagger process may use the same store and the same photos while the window runs.**
   The cross-instance lock, the revision checks and the conflict handling apply to every process,
   not only to windows.

The command line and the MCP server (§16) are subcommands of the same binary on this core.

### 1.6 Files of FastPhotoTagger

FPT's own files (settings XML, `autokeywords.txt`, `exiftool.txt`, search files, the HyperSQL
database) are **import sources only**. **Keyword list files** are the one exception: people edit
them by hand, so FastTagger reads them in place and never rewrites them without an explicit action.

---

## 2. Formats

| Format | Viewing | Editing |
|---|---|---|
| JPEG | Yes | **Yes**: files that the JpegInspector can verify (§6.2) |
| PNG | Yes | **Yes**: files that the PngInspector can verify (§6.4, §10.7) |
| HEIC | Yes, through the system's decoder where there is one | **Yes**: files that the HeicInspector can verify (§6.5, §10.8). A HEIC has no IPTC: IPTC Keywords and Caption are written as XMP |
| TIFF, WebP | Optional | **No.** Each needs its own preservation and write suite |
| AVIF, RAW, DNG | No | No. Later through OS decoders, embedded previews or OS thumbnailers |
| Video, audio | No | No. **Out of scope** |
| XMP sidecars | **Associated sidecars are detected** | **Never written or merged.** An edit of a photo with an associated sidecar is blocked, with an explanation: another application might keep reading the sidecar. Writing sidecars needs a verified sidecar policy first |

Each format keeps its own limits. A format does not become editable because ExifTool or a crate can
write it. Every editable format has its own suite of tests (§17.9).

---

## 3. Compatibility with FastPhotoTagger

### 3.1 The reference build

- **The compatibility target is FPT 4.3.** FPT 4.4 exists, and its public user guide is written for
  it. Behaviour that appears only in 4.4 or in its guide is **not** a compatibility requirement.
  Where the 4.4 guide is the only source for a 4.3 behaviour, it counts as `DOCUMENTED_FPT` only
  after it was checked against 4.3, and as `ASSUMED` until then.
- The reference runs record the FPT version, the archive's SHA-256 and source, the operating system
  of the runs, and FPT's ExifTool version.
- Every FPT behaviour that FastTagger relies on has a classification: `VERIFIED_FPT` (observed in
  the reference build), `DOCUMENTED_FPT`, `ASSUMED` or `INTENTIONAL_DIFFERENCE`. **A required
  behaviour that is still `ASSUMED` blocks the compatibility check (§19). An FPT behaviour that is
  not used does not.**
- **Missing FPT evidence does not forbid a safe edit.** A metadata operation whose safety was
  verified independently may be enabled without FPT parity evidence; it is then not reported as
  FPT-compatible. **Unknown write safety** (targets, side effects, preservation) **always blocks
  editing.**

### 3.2 Feature scope

An inventory of the FPT features in use defines the **required migration surface**: the taggable
formats, whether search is needed, and which commands become named operations (§3.4). The inventory
is approved before the compatibility check can pass (§19). Nearly all real use is keyword tagging
from lists.

**The core workflow:**
- the metadata backend (§10), the store, transactions and backups (§8, §9), the JpegInspector (§6),
- a scalable browser (§11),
- Metadata for Selected (`***multiple_values***`, `+++`/`---`, Change and Ctrl-S **stage**),
- the keyword compiler and the checkbox chooser with diagnostics (§7),
- hierarchical keywords (`XMP-lr:HierarchicalSubject` and `MWG:Keywords`, with resolved footprints),
- abbreviations, as the fixtures define them,
- durable Pending Changes with a **batch impact summary** and a per-file before/after view of the
  physical targets,
- Write Changed Metadata,
- the **Recovery view, Restore last write and Restore batch** (the last user batch), with a
  **space estimate before the write**,
- **sidecar detection** (block, don't write),
- Fast Tagger (Enter stages and advances),
- View All Metadata (§3.3),
- the **migration wizard and migration profile** (§3.10),
- Diagnostics and About, and `--selftest` (§14.3, §18).

**Further FPT features, as the inventory orders them:** the Command Builder's commands in use as
named operations (§3.4), Inspect, Compare, MultiTagger, sort and promote, labels, several folders,
file operations, the single-image view, settings export, keyword suggestions, a re-indexable SQLite
search index with FPT's search grammar, Metadata Explorer and CSV export, and the slideshow. More
*viewable* formats may be added; each extra *editable* format needs its own suite and its own native
reader and writer.

**Opening folders.** The system dialog that opens a folder takes one folder or several. One folder
opens alone, with its neighbours and its subfolders as a way to go on. Several folders open together,
as from the page of several folders: merged or grouped by folder, with one entry in the recent
folders. A subfolder is opened only when it is chosen too. Unrelated folders (two archives of one
day, kept apart by photographer) are tagged together in this way.

Choosing several folders takes no more steps than in FPT. The page of several folders holds a tree of
folders with a box at each folder, as FPT's folder dialog has, and one click beside the folder button
opens it. The tree begins at the places that the system lists: the home folder, the desktop and the
pictures, the drives on Windows, and the root and the mounted volumes and shares on macOS and Linux.
It opens unfolded down to the folders that are open, which are ticked. A ticked folder does not tick
the folders in it. A folder is read only when it is unfolded, away from the window's thread (§11.4),
so a drive or a share that does not answer holds only its own row. The system dialog stays beside the
tree, to add folders. The same set again is one entry of the recent folders.

### 3.3 View All Metadata

View All Metadata shows what is on disk. It shows the **standard EXIF, IPTC and XMP** tags, and it
names every other structure of the file (maker note, ICC profile, MPF index, Photoshop resources,
unknown segments, data after the end of the image) with its kind and size. **Maker notes are not
decoded.** What is not decoded is listed as *present, not decoded*; it is never shown as empty and
never left out. This is an `INTENTIONAL_DIFFERENCE` from FPT.

### 3.4 Named operations instead of the Command Builder

- The commands that people use become named, form-based operations.
- The product has no command line to a metadata tool, so arbitrary ExifTool commands can't run in
  it. This is an `INTENTIONAL_DIFFERENCE` from FPT.
- Imported `exiftool.txt` commands are **detected but never activated** automatically.

### 3.5 Behaviour that FPT's documentation does not give

Backups, sidecars, details of the keyword grammar, the schema of the settings XML, the **exact
physical tags written**, file-system time stamps, and the rules of order and duplicates are found
by black-box experiments with the reference build and with real user files.

Other software reads the files too: Lightroom, Photo Mechanic, Bridge, Explorer and Photos read IPTC
Keywords, XMP `dc:subject` and `lr:hierarchicalSubject` differently. This decides the write targets
and the interoperability tests (§17.7).

### 3.6 Editing semantics

- **Tags written** are compared semantically per **physical footprint**, not byte for byte, on files
  **with and without IPTC**. Logical equality alone does not prove that unrelated tags stayed.
- List order is kept. The same items in another order are different (`***multiple_values***`).
- Mixed is not empty. Clearing the mixed indicator is not "delete all" without an explicit request.
- `+++` and `---` apply **per image** and keep every other value. In a field with several tags they
  apply to **each tag's own list**; a plain replace writes the same list to all tags.
- Field-specific duplicate rules apply, for example MWG-linked dedupe.
- Semicolon lists, the `|` hierarchy and its expansion.
- The UI syntax (`+++`, `---`, `***multiple_values***`) is never stored.
  `***multiple_values***` is a display state, never a value and never an implicit clear.
- In a field with several tags, the first tag is shown and all are written. Composite or
  overlapping targets resolve as the reference build's observed semantics do.

### 3.7 Workflow states

1. `EDITING`
2. `STAGED`: Change or **Ctrl-S**. The intent is **written to SQLite**, and the image file is
   unchanged. The window shows STAGED once that write succeeds (it does not wait for an fsync). **A
   failed staging write is never acknowledged:** the edit stays in the editor, visibly unsaved, and
   can be tried again.
3. `WRITTEN`: an explicit Write Changed Metadata.

Classic always shows whether something is staged or written. **No-ops are skipped**, not reported
as modified. **Conflicts and unsupported items stay visible.**

### 3.8 Keyboard

- Ctrl-S stages.
- In Fast Tagger, Enter stages and advances, and never writes.
- Writing is a separate action.
- On macOS the ⌘ equivalents work too.
- Also: arrows, Shift+arrows, Ctrl-A, Ctrl-O, Esc, Tab, Home/End and Space.

FPT's keys and wording stay.

### 3.9 Navigation, external changes and keyword lists

- **Navigation never loses pending changes.** Changing settings or keyword files never alters edits
  that are already staged.
- **If a source image changes after staging,** the user can skip it, discard its pending operation,
  or review it and apply it again on purpose. **There is never an automatic rebase.**
- **Keyword lists** are read in place, unchanged.

### 3.10 Migration

Migration is one way.
- The import **activates** imported field definitions, keyword-list paths and verified
  abbreviations.
- Other legacy settings and search files are **kept as inactive import data**. Their behaviour is
  implemented when the feature that needs it is.
- `exiftool.txt` is detected and kept **inactive**.
- **Imported field definitions replace the new-install defaults after the wizard has shown what
  will change** and the user has confirmed it. A cancel changes nothing. Display sizes, DB flags and
  settings without an implementation are kept as inactive data.
- Every setting records where it came from. Unsupported is distinct from invalid.
- Relative and absolute keyword paths are resolved explicitly.
- A read-only comparison shows the legacy settings beside the imported ones.
- The wizard previews everything and lists problems **before** it enables writes. Unverified
  mappings stay visible but read-only.
- Applying is transactional. A second import offers replace or merge, without duplicates. Legacy
  files are never modified. The import report can be exported.

---

## 4. Data safety

This is the summary. The normative detail is in §8, §9 and §10.

### 4.1 The model

- The metadata backend (the native code; in tests also the oracle) **never writes a user's image**.
  It only creates new staged files.
- FastTagger commits through a **journaled per-file transaction** with a retained original.
- Recovery decides from **what is actually on disk** (fingerprints of the source, the staged file,
  the backup and the destination), never from the journal alone.
- **Staged edits are immutable** and survive crashes and restarts of the application.
- **Accepted risk:** a **power cut or an OS crash** may lose the most recently staged edits, or the
  restore of files written in the last moments before it. Those edits are simply done again. **The
  photo itself is never lost or left corrupt**: it is always either the complete old version or the
  complete new one.
- External changes become **conflicts**. They are never silently overwritten or rebased.
- **Restore last write** is part of every release.
- There are no metadata mocks in user-facing paths, and no safety check is ever disabled. Narrow in
  features, never weak in correctness.

### 4.2 Writable folders

**There is no fixed list of file systems.** FastTagger checks **each destination folder** for what
the write needs: a safe replace, the flush, the preserved attributes and the no-overwrite publish
(§9.6). A folder is read-only because of its file system **only when a check fails or can't be
answered**, and the reason is shown. Safety is never inferred from the name of a file system, and
neither is the lack of it.

- **Test list:** ext4, NTFS, APFS, exFAT, SMB shares and cloud folders. Each has its own recorded
  runs, with their platform, or is `NOT_RUN`. No result is taken from another file system. OneDrive
  has no tests of its own: it stays `NOT_RUN`, is not claimed as supported and does not hold up a
  release. The folder check applies there as in any folder.
- **A check can't prove that a photo survives a power cut.** The rule of §4.1, that the photo is
  never lost or left corrupt, binds FastTagger's own procedure (§9). Whether the disk, the server or
  the synchronisation service below keeps what it confirmed is outside what a check can show, and is
  never reported as shown (§17.3).

### 4.3 Rejected files

Symlinks, **files with more than one hard link**, reparse-point aliases and special files are not
written. Hard links are rejected where the file system reports a file's names. Where it does not (a
Samba share seen from Windows), the photo is written under its own name, and another name keeps the
old version.

### 4.4 File-system metadata

- FastTagger keeps the original's **preservable** file-system time stamps (the applicable creation
  and access times; for the modification time see below), ownership, permissions, ACLs, extended
  attributes, NTFS named streams and applicable flags, unless a fixture-backed compatibility rule
  requires a change.
- **A written photo gets the time of the write as its modification time**, as FPT does. **A restore
  gives it back its original time.**
- **POSIX ctime and file IDs are not kept** across a replace.
- Capture dates inside the image metadata are a separate matter.
- **A file whose required attributes can't be kept is read-only.**

---

## 5. Metadata domain model

The window works with semantic operations. The backend **prepares a new file** from a validated
per-file patch. Only FastTagger commits.

### 5.1 Tags and values

- **TagId:** a qualified group or namespace, and a name. Tags with similar names are never assumed
  equal.
- **MetadataValue:** `Scalar`, `OrderedList`, `LanguageAlternatives` (language → value), `Structured`
  (read-only unless supported), `Unsupported` (read-only). **Missing, an empty scalar, an empty list
  and unsupported are all distinct.** An edit of one language keeps the others.

### 5.2 Canonical read representation

- It keeps the provenance, the physical namespace and **duplicate occurrences**.
- It separates physical tags from composite or derived values.
- **List or scalar is never inferred from the number of items.**
- It has no presentation formatting.

### 5.3 Field definitions

A FieldDefinition has:
- a stable ID, a label and an input type,
- the **legacy display size and DB flag** (kept from the import),
- a primary read target (FPT shows the *first* tag) and ordered write targets (FPT writes to *all*),
- list or scalar semantics, a duplicate rule, validation and writability,
- its provenance (import or default).

**Defaults of a new installation:** Title, Caption, Keywords, Hierarchical Keywords, Creator,
Copyright, City, Country. A migrated installation uses the imported definitions instead. Default
mappings need the same verification as imported ones. No imported field becomes writable until its
mapping is validated.

### 5.4 Metadata profile

A MetadataProfile holds a file's relevant physical tag locations and structures: whether IPTC
exists, the state of the IPTC digest (matching, mismatching or absent), whether the XMP continues in
extended segments, and the **associated XMP sidecars**. Whether a sidecar exists is **part of the
precondition of an edit**: a sidecar that is created, removed or changed after staging invalidates
the plan.

### 5.5 Write footprint

A WriteFootprint is, for one specific file, the resolved physical targets, the **expected side
effects**, the permitted structural changes and the forbidden changes.

- Composites such as `MWG:Keywords` are **not** physical locations; FastTagger expands them into
  effects itself. `MWG:Keywords` updates XMP-dc:Subject, and IPTC:Keywords with the IPTCDigest.
- **In a photo without IPTC,** keywords create the IPTC block with IPTC:Keywords and the digest, as
  FPT 4.3 does. Removing all keywords there creates nothing, and no edit of another XMP tag creates
  a block.
- Where IPTC exists, the expansion is compared with the MWG behaviour of the pinned oracle; where it
  doesn't, with what FPT writes.
- **Overlaps** are reconciled after composites are expanded against the file's MetadataProfile:
  - the same physical target with the same intended effect is **coalesced**,
  - disjoint effects are combined,
  - incompatible effects are **rejected**, with the fields, the target and the values shown.

  No outcome may depend on the order in which effects are applied. Where FPT needs ordered
  behaviour, it is encoded explicitly, with fixture evidence.

### 5.6 Staged operations and change sets

- **StagedOperation:** **immutable**. It holds a unique operation ID, the source VerifiedRevision,
  fingerprints of the versions of the field definitions and the keyword library, and the resolved
  semantic intent and expected outcome.
  - Staging the same ID again never duplicates it. A new user action always gets a new ID, also
    with the same value.
  - **Changes to keyword files or settings never reinterpret staged edits.** A changed field
    definition invalidates the affected plans until they are reviewed, without discarding the
    intent.
- **ChangeSet:** the ordered StagedOperations of a file, evaluated against **one pinned source
  VerifiedRevision** and resolved into **one final semantic result and one physical patch per
  file**.
  - Each file is written **at most once per Write**. Intermediate operations never cause
    intermediate rewrites.
  - `+++` and `---` are evaluated against **that file's projected value**, never against an
    aggregate of the selection, and for each tag of a field against **that tag's own value**. A
    composite tag has one value. A plain replace gives all tags the same value.
  - A conflict of the source revision invalidates the resolved patch but keeps the staged intent.
    Applying it again creates a new, reviewed operation.

### 5.7 Patch and batch impact

- **MetadataPatch:** the semantic intent and the resolved WriteFootprint, with a precondition on the
  source revision. Each part stays distinct.
- **BatchImpact:** a read-only summary derived **only** from the final per-file patches: will
  change, already matches (no-op), conflict, unsupported, invalid, and the physical targets touched.
  **A no-op creates no transaction and no backup.**

### 5.8 Revisions

- **LightweightRevision** (identity, size, modification time, attributes): for browsing and caching.
- **VerifiedRevision** (adds a content hash and metadata evidence): computed off the UI thread when a
  file is staged, and **required before a commit**.

### 5.9 One engine

Capabilities are evaluated per **operation × file profile**, for every screen. An unsupported write
fails visibly before any change. The product has no second backend to fall back to.

---

## 6. File structures and preservation

Each format has a read-only inspector: the **JpegInspector**, the **PngInspector** and the
**HeicInspector**. Each is independent of every writer (§10.2). An inspector gives the structure of
the file and the PreservationPolicy for an edit.

### 6.1 The principle: what ExifTool writes, FastTagger writes

FastTagger should tag every kind of photo that ExifTool can tag, including the unusual layouts of
some cameras, where its result is not more harmful than ExifTool's.

- A structure is **no reason to refuse** an edit where the pinned ExifTool writes the file and
  FastTagger's result **keeps at least what ExifTool's result keeps**. ExifTool runs as a black box
  in the tests only. What it does with each structure is measured on generated files and on
  disposable copies of real photos, and recorded in `docs/COMPATIBILITY.md`. The tests hold this
  statement against it: the same edit by ExifTool moves every segment that FastTagger's moves.
- **Every byte outside the edited metadata stays**, as verified in §9.3. A segment, the EXIF block
  and the data after EOI keep their bytes and their order; an edit in front of them moves them.
- **What the edit may make wrong is announced in its review, before Write** (a *risk*). The
  comparison after the write holds what the prepared file really moved against what was announced.
  Anything else is a violation.
- **Unknown decoding-critical structures fail closed.** The policy says which structures must stay
  byte-identical, which may change semantically, and **which can't be verified; then the file is
  not editable**.

### 6.2 JPEG structure

The JpegInspector gives:
- the segment classes, **all entropy-coded scan data and every decoding-critical marker segment**
  (SOF, SOS, DQT, DHT, DRI and the restart structure), and fingerprints of ICC, embedded-thumbnail
  and opaque payloads,
- **the bytes after the actual EOI marker** (motion-photo video, secondary images, unknown
  trailers), and **structures that hold offsets**, such as MPF references, which can break when the
  lengths of metadata change even if their own bytes don't,
- an explicit classification of maker notes, extended XMP, several metadata segments, unusual
  encodings and malformed layouts.

**Placement of a new container:** where ExifTool puts it: behind the last EXIF segment (for XMP
also behind the last Photoshop segment), and further behind the APP0 segments that follow; without
either, behind the APP0 segments at the front. So an edit moves nothing that ExifTool would leave
in its place.

**Announced in the review** (§6.1):
- content credentials (JUMBF, C2PA), which are signed over the file,
- SPIFF, SEAL and SCALADO segments,
- a segment of an unknown kind, or stray bytes between two segments, with a number in them that the
  edit makes wrong, and such a number in the EXIF block that is the place of either (§6.3),
- an EXIF block with a maker note that moves,
- an index of further images (MPF) when the edit changes what lies between it and its images, or
  when it is there more than once, can't be read or does not lead exactly to its images (ExifTool
  does not correct the index, and FastTagger never rewrites it),
- data after EOI that is not recognised (the film of a motion photo, other makers' trailers,
  padding), an image that no index lists in a photo with a maker note or a segment of an unknown
  kind, and data after EOI whose position something holds that the JpegInspector can't follow.

Samsung's trailer, images that the MPF index lists, and unlisted images without such a position
need no announcement.

**Refused, with the reason shown:**
- a file that ExifTool refuses,
- a file that FastTagger can't read to its end: a structure problem, extended XMP that is not
  complete, more than one XMP segment, an IPTC edit of Photoshop segments that do not hold one list
  of image resources together,
- anything where FastTagger's result would keep less than ExifTool's: a photo with an **AFCP
  trailer**, whose absolute positions ExifTool corrects in every file it writes,
- more than one EXIF segment, for an edit that would move only some of them,
- in IPTC text in an 8-bit code page or another declared character set (which stays byte for byte),
  an edit that would write a character whose code in that block is not known (§10.5).

### 6.3 Unrecognised APP segments

**An unrecognised APP segment is not proven safe because its payload is unchanged.** Whether an edit
that moves it is announced follows these rules:

1. **All its bytes are zero:** nothing. It can hold no position.
2. **Samsung's camera block, recognised by its content:** nothing, without a search. Its parts and
   their order are those of Samsung's published camera sources and of real photos.
3. **Any other such segment:** announced when the JpegInspector's search finds a **number in it that
   the edit would make wrong**: the distance from a point in front of the edit (the start of the
   file, the place behind SOI, the EXIF block and its TIFF header, the starts and the contents of
   the other segments there) to a point behind it (the starts, contents and ends of segments, the
   scan data, the end of the image, the parts of the trailer, the end of the file). The search looks
   at 32-bit and 64-bit numbers in either byte order at every byte, in the photo's present layout
   and in the layouts without its XMP, without its Photoshop segment and without both. A file with
   more distances than the search looks for counts as a hit. Lengths, and distances between two
   points on one side of the edit, stay right and are not hits.
4. **SPIFF, SEAL and SCALADO segments**, which hold positions or a signature over the file: always.
5. In each of these cases the **EXIF block, with its maker note, is searched for the segment's own
   place** too (the numbers of rule 3, also counted from the maker note; the type and the count of
   directory entries are skipped). A hit is announced.

**Rules 3 and 5 are a search, not a proof:** a position stored in another form would go out of
date, as it does with FPT and ExifTool. All other verification stays, and the original is retained.

### 6.4 PNG structure

The principle of §6.1 holds for a PNG too.

- **Every chunk outside the edited containers stays byte for byte and in its order:** the header,
  the palette, the image data, an animation, unknown chunks, what lies behind the image data, and
  what lies behind the last chunk. A file with a wrong checksum, without its header, its image data
  or its end, or that ends inside a chunk is not editable.
- **XMP** is in an `iTXt` chunk with the keyword `XML:com.adobe.xmp`, not compressed (the XMP
  specification; ExifTool; FPT). An edited packet that is in another form (compressed, in a `tEXt`
  or `zTXt` chunk, as a raw profile) moves into the standard `iTXt` chunk, at the place of its old
  chunk. More than one packet: not editable.
- **IPTC** is in the raw profiles `iptc` and `8bim` (text chunks with hexadecimal digits), which
  ExifTool and FPT write and no standard names. Keywords through `MWG:Keywords` write both
  `XMP-dc:Subject` and `IPTC:Keywords`, and create either where it is missing, as FPT 4.3 does.
  **No IPTC digest is written:** neither program writes one in a PNG, and none reads it there.
  `MWG:Keywords` shows the XMP tag, and the IPTC tag where there is no XMP tag.
- **Placement of a new container:** in front of the image data, as ExifTool does, the profile in
  front of the packet; but in front of Apple's `iDOT` chunk, which holds the distance to the image
  data.
- **Announced:** content credentials (`caBX`) and other signatures (`dSIG`, SEAL); an `iDOT` whose
  distance changes; a moved EXIF block with a maker note; data after the last chunk.
- **A file whose name gives another format** than the one it has is shown and not editable
  (ExifTool refuses it too).

### 6.5 HEIC structure

The principle of §6.1 holds for a HEIC too. The pinned ExifTool is not the only yardstick here: in
measurements it damaged items in 14 of 1,000 random layouts and reported success. So each
comparison is also with the source.

- **Every byte outside the picture's packet stays, in its order:** boxes, items, entries of the
  tables, references, properties, image data, and zeros behind the last box. A position (in the
  table of places, or in a film) still leads to what it led to. No box, item or entry changes its
  place among the others, and nothing is put at the end of the file, where the film of a motion
  photo must be. The inspector holds **every byte** of a prepared file to account, not only its
  items.
- **XMP** is an item (`mime`, `application/rdf+xml`) that describes the primary picture (`cdsc`), as
  ExifTool and FPT write it. It is replaced where it is, and stays compressed if it was. The packet
  of another picture (a gain map) stays. A packet in which an edit leaves nothing stays, without a
  tag: the item without bytes that ExifTool leaves means "all of the file" in the format.
- **IPTC has no place in a HEIC:** neither program writes it there. `MWG:Keywords` is
  `XMP-dc:Subject` alone.
  - **A field whose tag is `IPTC:Keywords`** (FPT's default field) **reads and writes
    `XMP-dc:Subject` there when the field has no XMP tag; a field with `IPTC:Keywords` and an XMP tag
    reads and writes its XMP tags**, as ExifTool 13.64 writes them. The review and Pending Changes
    say so for each such HEIC: *IPTC cannot be stored in a HEIC; written as XMP keywords.*
  - **A field whose tag is `IPTC:Caption-Abstract`** (FPT's Caption field) **reads and writes
    `XMP-dc:Description`** in the default language (`x-default`; the other languages stay) **when the
    field has no XMP tag, and its XMP tags when it has one.** The review and Pending Changes say
    *IPTC cannot be stored in a HEIC; written as XMP description.*
  - IPTC's limits of length do not hold for what goes to XMP. JPEG and PNG are unchanged by these
    rules. An edit that would write another IPTC tag is refused, with the reason.
- **Placement of a new packet:** first in the first media data, where ExifTool puts it, as a hidden
  item with the next ID that nothing else has (an item, a group, a track, a reference). It describes
  the picture and the tone-mapped pictures made from it. Its entries are the last of their tables.
  It has white space in front of its end mark where an EXIF item follows closely: ExifTool, and FPT
  with it, would otherwise take one for the other in some files and show only one.
- **Announced:** content credentials; a maker note, a box or an item of an unknown kind with a number
  in it that is the position, from the start of the file, of a box, of an item's data, of a film's
  data or of the end of the file, and that the edit moves (the search of §6.3 rule 3).
- **Refused, with the reason shown:** a structure that the inspector does not follow (fragments and
  indexes of films, encrypted films, items made of other items or in other files, more than one
  metadata box or table, data outside the media data, bytes other than zeros behind the last box);
  more than one packet of the picture; a packet that is not one piece of the media data, is
  protected, is in another coding than `deflate`, shares its bytes, or is not said to be the
  picture's (also one in a `uuid` box or a film); tables without room for a new item.
- **Brands:** `heic`, `heix`, `heim`, `heis`, as the file's own or as one it is compatible with.
  Other pictures in the same container (AVIF, VVC, sequences without items) are not editable. A file
  whose name gives another format is shown and not editable.

---

## 7. Keyword compiler

### 7.1 The grammar comes from fixtures

The grammar is defined by versioned fixtures, not invented. Rules backed by fixtures cover:
- indentation and nesting, white space and encodings,
- the placement and expansion of categories and synonyms,
- duplicate names and paths,
- order and case sensitivity,
- special characters and a literal `|` and `;`,
- several active files and conflicting definitions,
- tab-separated lists,
- the select and deselect semantics of the checkboxes.

A rule without evidence is `ASSUMED`. An ambiguity that can't be resolved is reported, not guessed.

### 7.2 Stages

Parse → ordered AST → expand → serialise. **Node identity is the source and the structural
position**, not the text, so two equal names under different parents stay distinct.

### 7.3 Expansion

- It is deterministic and independent of the window.
- Parents, categories and synonyms can each be switched on and off, and **all 8 combinations are
  tested**.
- Partial `|` paths are included as FPT does.
- Flat values are derived from paths. When a path goes, a component of it leaves the flat field
  too, unless a path that stays in the photo holds it. Flat keywords that come from no path stay. It
  is decided photo by photo and is a pending change of its own.
- **Only what the user touches changes.** A newly chosen keyword is written as FPT writes it: as the
  path of the keywords above it whose boxes are ticked and itself, with the categories above it
  when they are included. A keyword below keywords that are not ticked is written alone, in the
  hierarchical and in the flat field. The keywords at the top of a list often only group it, and
  are not keywords of the photo: they are written only when their boxes are ticked, by the user or
  by "Include Parent Keywords". A value that a keyword wrote this way is found again as that
  keyword when the chooser opens.
- Source locations stay available in the AST for diagnostics. Provenance of each expanded output
  (an expansion inspector) is later work.

### 7.4 Diagnostics and source fidelity

- Errors have locations. The chooser **shows them and disables selections whose expansion can't be
  trusted**. There is never silent data loss.
- The supported encodings, BOMs and line endings are parsed correctly. Source locations are kept for
  diagnostics and node identity.
- **Keyword values that a user sees are never silently normalised.** Comparison rules come from the
  fixtures.
- Ambiguous duplicate paths and synonym conflicts are detected.
- **No round-trip writer of keyword files is needed.**

### 7.5 Live files

Keyword files are read in place and loaded again when they change.
- A failed reload keeps the **last valid snapshot**, but only to show edits that are already staged.
- The library is marked `INVALID` or `STALE`, and **new chooser selections from it are disabled**
  until the file is valid again.
- The library revision is checked again before a chooser selection is staged.
- Diagnostics show the file, line, column, keyword and cause.
- Files are never rewritten without an explicit action.

---

## 8. Local state, journal and backups

The module is `store.rs` (§13).

### 8.1 The settings database

- SQLite in **WAL mode with `synchronous=NORMAL`**. That is safe against crashes of the application.
  After a power cut, acknowledged transactions not yet synced from the WAL may roll back, with **no
  fixed number or time window**. Losing recent staged edits or restore records is the accepted risk
  of §4.1. Corruption or loss of image bytes never is.
- Storage errors are shown.
- The database is separate from any search index.

### 8.2 The power-loss invariant

Losing recent SQLite records (accepted, §4.1) must **never make a surviving photo impossible to find
or to recover**. Any step that can leave a destination absent must leave **recovery evidence on disk
that can be found without SQLite**. This does not require durable staging or a durable undo history.

### 8.3 Journal location

- Local application data (`%LOCALAPPDATA%` on Windows, never the roaming `%APPDATA%`;
  `~/Library/Application Support` on macOS).
- Its file system is checked independently of the photos' file system.
- **Never WAL on a network share.** If the journal location is not suitable, staging and writing are
  disabled.

### 8.4 What persists

- immutable StagedOperations, their write plans and footprints,
- the source and staged snapshots needed to resolve conflicts,
- transactions and records of retained backups,
- settings (FastTagger's own versioned schema), recent folders, import reports.

**The record of a per-file transaction:**
- the transaction ID and the file identity,
- the original path and fingerprint, the prepared path and fingerprint, the retained-backup path and
  fingerprint, and the Windows replace-backup path where it applies,
- the expected target attributes and metadata revision,
- the backend, the operation IDs and the footprint version,
- the state transitions and the results of reconciliation.

**Intent and recovery evidence are persisted before the destination is touched.** Before the
replace, the retained original must be **complete, flushed and verified**. Making its *directory
entry* durable is best effort: if a power cut loses it, only the restore of that file is lost (the
row "backup missing" of §8.6), never the photo. The journal never depends on files that a cache
cleanup could delete.

### 8.5 States

- `STAGED`, `PREPARING`, `PREPARED`, `PREPARATION_FAILED`, `COMMITTING`, `COMMITTED`,
- `FAILED`, `CONFLICT`, `NEEDS_RECOVERY`.

**SQLite and the image files are not one atomic transaction.** Recovery reconciles them from what is
actually on disk. Every reserved staging or backup path is recorded **before** any file operation
can create it. Journal state is advisory wherever the disk evidence disagrees.

### 8.6 Recovery decision table

It is one explicit state machine in `commit.rs`, not a framework. It also covers restores.

| Observed destination | Other evidence | Decision |
|---|---|---|
| = prepared revision | valid backup | verify and finalise; don't repeat the replace |
| = original revision | valid backup and staged output | back to pending; no blind replay |
| matches neither | any | conflict; keep all evidence |
| missing | valid backup | `NEEDS_RECOVERY`; offer a safe restore |
| = prepared revision | backup missing or corrupt | `NEEDS_RECOVERY`; restore unavailable |
| original unchanged | preparation failed | keep the intent; safe retry |
| = original revision | staged output missing or corrupt | keep the intent; no automatic replay |
| **any other or ambiguous combination** | any | `NEEDS_RECOVERY`; keep the evidence; needs review |
| missing, **journal record absent** | a self-identifying Windows API backup (§9.4) | `NEEDS_RECOVERY`; offer a reviewed restore to the reconstructed path; never overwrite an existing destination automatically |

### 8.7 One writer per destination

- There is **one active writer per destination**, across FastTagger processes, through a **stable
  lock file in the application's own area, keyed by the destination's resolved location**.
- It is independent of the photo's inode or file ID. **Never lock only the file that is about to be
  replaced:** after a rename the path points to a new inode, which another process could lock.
- The lock is held through the final reconciliation. Lock files are never unlinked while they may be
  in use.
- The lock is an **OS-backed lock on that persistent file** (create and delete are not the locking
  protocol). **Equivalent spellings of a path** (for example another letter case on a
  case-insensitive volume) must resolve to the same lock key.
- If reliable coordination between processes isn't available, or the key can't be established, the
  write is refused.
- **The rule covers the FastTagger processes of one machine.** A FastTagger on another machine that
  opens the same share or the same synchronised folder is an external writer: the full check right
  before the replace (§9.4) catches a change that is complete by then, and the limit "external
  writers can't be excluded universally" (§9.9) applies. A folder is not refused for it.

### 8.8 Retained originals

- They have stable IDs and fingerprints.
- They are in a versioned backup area that FastTagger manages, **on the destination file system**,
  never inside the disposable cache. **If a verified backup can't be created, the write is
  blocked.**
- **A setting decides whether a committed write keeps its copy** ("Keep a copy of each original
  after a write"; **off by default**). With it on, nothing removes a retained original automatically.
  With it off, the copy of a committed write is removed once the commit is durable: the journal
  says `COMMITTED`, the photo was verified, and the photo and its folder were forced to the disk
  (the folder as far as its file system can do it, §9.4). The record of the removal is forced to
  the disk before the file goes.
  - The setting never removes a copy that a failed, interrupted or unsettled transaction holds
    (recovery needs it), nor the copy of a restore (§9.7) or of a write that recovery finishes.
    Copies made while the setting was on stay.
  - A write without its copy can't be restored, and the window says why.
  - Every write still makes and verifies its copy before the replace (§9.4), so the peak-space
    estimate below is unchanged. The Windows API backup keeps its own rules (§9.4).
  - Reason: the copies take as much space as the photos written, and a user who doesn't want them
    would otherwise remove each batch by hand. The safety of the write doesn't depend on keeping
    them after the commit.
  - Reason for the default: each write is verified before the replace (§9.4), and its copy exists
    for as long as an atomic, recoverable update needs it. A copy kept after the commit serves to
    check the writes; it is a debugging aid, not a part of the write's safety.
  - Settings saved by a version whose default was on hold the setting as on, whether the user chose
    it or not. They are read as off, until the settings are saved again; from then on the saved
    value is the user's. The same holds for the settings file of portable use (§15). Copies that
    such a version kept stay until the user removes them in Retained Originals.
  - Other retention policies are later work.
- **The next write of the same revision takes the copy of a failed write.** A write or a restore
  that fails after its copy was made, with the photo as it was, keeps that copy under its batch.
  The next write or restore of that photo, while the photo is still that revision, takes the copy
  over as its own retained original and makes no other copy. It takes the copy only while the copy
  is still what a new copy would be:
  - it is recorded for this photo and this revision, by a transaction that ended failed, and was
    never offered for a restore,
  - its content, read whole again, is the recorded one, and it has the photo's attributes of now,
  - nothing else of the photo is open or waits for a review.

  The copy moves to the new batch. The record of the failed transaction gives the copy up first,
  and that record is forced to the disk before the copy moves, as before a removal. Then a rename
  that never overwrites a file moves the copy to the place that the new transaction recorded
  before. An interruption leaves the copy in one of the two places, and never a record that offers
  a copy which is gone. Where the move fails, the copy stays where it was, and the new transaction
  makes a copy of its own. From then on the copy is the new transaction's copy: with the setting
  off, it goes once that write's commit is durable.
  - Reason: otherwise each failed write leaves one more full-size copy of the same revision. So one
    revision of a photo has one copy, no copy that differs is removed, and the peak-space estimate
    stays true.
  - On a drive where FastTagger leaves its leftovers (below), the copy doesn't move, and each write
    makes a copy of its own. Reason: after a power cut, the entry that the moved copy left can lead
    to the clusters of the copy, and the removal of that entry would free them.
- **FastTagger's own folder next to the photos goes when nothing is left in it**, with its staging
  folder and its folders of retained originals: at the end of a write, and when the user removes
  the last retained originals there. So with the setting off, committed writes leave the photos'
  folder as it was, but for the photos. With it on, the folder holds only the retained originals.
  A transaction that is unfinished or failed keeps what recovery needs.
- Before a batch, FastTagger shows a **conservative estimate of the peak space** (retained backups,
  prepared files in flight and a safety margin) beside the space available, and whether verified
  copy-on-write cloning is available. Backups are full copies unless the file system can clone
  (APFS can, NTFS can't), so 1,000 JPEGs of 20 MB need at least about 20 GB.
- They are tied to their user batch and file identity, and excluded from browsing and indexing.
- Cleanup is explicit and can't remove evidence that an unresolved transaction needs.
- **On a drive that the system marks as one to check, and on FAT and exFAT where the system
  doesn't say, cleanup removes nothing and says why.** Recovery leaves the staging folders there
  too, also those of the transactions that it settles.
  - Reason: these file systems keep no journal. After a power cut, an entry of a moved or removed
    file can lead to clusters that a photo uses now, and its removal would free them. The
    system's repair gives each file clusters of its own.
  - Windows says whether a drive is marked to be checked. macOS and Linux don't say it, so there
    the rule holds on every FAT and exFAT drive, and the user removes the leftovers after the
    system's check of the drive.

### 8.9 On startup

- restore the staged edits,
- take an inventory of the own staging and backup areas for orphans,
- on startup **and when a folder opens**, find self-identifying Windows API backups even without a
  matching journal record; ambiguous evidence is kept and needs review,
- reconcile interrupted transactions (also `COMMITTING` where the replace call never returned) by
  the table of §8.6,
- never discard a version that can be uniquely identified, except through a terminal outcome, an
  explicit cleanup by the user, or the setting of §8.8 after a durable commit,
- **never replay an uncertain commit automatically**,
- show the Recovery view.

### 8.10 Cancel

- Stop scheduling new files, and finish or abort the files in flight safely.
- Report the counts.
- **Never claim a rollback**: atomicity is per file, not per batch.

---

## 9. Per-file transaction

The CommitCoordinator (`commit.rs`) runs this transaction for every write and every restore. Every
backend shares it.

### 9.1 Preflight

- Capture the identity, link count and attributes of the source object through platform APIs.
  Check them again after taking the lock and again just before the replace.
- Take the writer lock of the destination (§8.7), then **check the destination identity and revision
  again**.
- Check the source VerifiedRevision, writability, the space for staging and backup, and that the
  destination folder passes the **folder check** (§9.6).
- Reject links and special files.
- Resolve the WriteFootprint.
- Reject unsupported or ambiguous plans.

### 9.2 Prepare

- Use a private staging directory with a unique name **on the destination file system**.
- The backend creates a **new** file that **keeps the source's extension**. It opens the source for
  reading only, never writes outside the staging directory and never opens an existing file for
  writing. The bytes it works on must hash to the source VerifiedRevision.
- **Give the prepared file its required file-system attributes before verification.** On POSIX,
  `rename` does not carry the original's attributes over, so don't rely on it. A case that can't be
  preserved is refused before any replace.
- Check again that the source is unchanged.
- Finalise, **flush** and fingerprint the prepared file, after all changes of content and
  attributes. *This flush is mandatory*: without it, a power cut right after the replace can leave a
  photo of zero length or a partial one. A failed or unsupported flush **refuses the write**:
  - **macOS:** **`fcntl(F_FULLFSYNC)`**, which does what `fsync` does and then flushes the drive's
    cache; a plain `fsync` can return while the data is still in the drive's cache. One call is
    enough: a separate `fsync` before it adds nothing, and on a share each extra flush is one more
    request to the server,
  - **Windows:** `FlushFileBuffers` (Rust's `File::sync_all`).

  Making the backup's directory entry durable stays best effort.
- Persist the evidence (`PREPARED`).
- A failed or uncertain preparation becomes `PREPARATION_FAILED`: isolate the output and confirm that
  the source is unchanged. It **may be retried automatically at a fresh path**. It never turns into
  an uncertain commit that the user sees.

### 9.3 Verify

FastTagger does not modify the prepared file after this step. The platform replace may still merge
file-system metadata.

- Read the prepared file back semantically **as it is on disk**, parsed from scratch. Nothing that
  the writer holds in memory counts as evidence, and neither does its report of success.
- Every expected physical target and **the complete permitted footprint** match. Anything outside
  the footprint fails unless a fixture-backed rule allows it.
- **Inside the rewritten containers** too: every Photoshop image resource and every IPTC dataset
  outside the footprint is byte-identical and in its order, and the XML tree of the XMP packet
  outside the edited properties is the same node by node (names, namespaces, attributes, text,
  order). These checks don't use the writer's code (§10.2). They hold for the native backend, which
  edits containers in place. The oracle rewrites whole packets and is checked by the footprint alone.
- Conditional MWG behaviour is accounted for.
- The inspector's checks: the **complete decoding-critical JPEG representation is byte-identical**
  (all scans, and SOF, SOS, DQT, DHT and DRI), and ICC, embedded thumbnails and opaque segments are
  preserved by the policy. Metadata containers change only within the footprint.
  - **A moved maker note, a detached MPF index and a moved unknown trailer are accepted only where
    the review announced them** (§6).
  - A rewritten EXIF block keeps its maker note where it was.
  - A restructuring that is not supported rejects the edit.
  - **What ExifTool would correct and FastTagger's writer does not** (AFCP positions) is rejected
    **before** the write; keeping its bytes alone does not make the result as good as ExifTool's.
- Unrelated metadata is compared through a separate **physical** snapshot. A composite or MWG read
  never counts as evidence that an unrelated physical tag is unchanged.
- **A note of a reader that the source did not give is a failure** (something unreadable,
  incomplete or not decoded that was not there before).
- Store the verification evidence.

### 9.4 Commit

- Check the source revision **and the sidecar precondition** again. If either changed: keep the
  intent and report a conflict.
- Create and **flush a verified retained original** (a copy-on-write clone where available), and
  sync its directory where the platform makes that cheap (best effort, §4.1). **If the backup can't
  be created and verified, the replace is blocked.**
- Persist `COMMITTING` with all evidence.
- **Then, immediately before the OS replace call, check again the destination's identity, link
  count, required attributes, complete VerifiedRevision (content hash) and the sidecar
  precondition.** Any mismatch is `CONFLICT`: keep the evidence, don't replace. Earlier checks don't
  take the place of this one. It closes the window while the backup was copied (another application
  that saves the photo during the copy).
- Replace with the platform operation:
  - **Windows:** `ReplaceFileW` with `dwReplaceFlags = 0` and a **unique, unused
    `lpBackupFileName` on the same volume**, reserved and recorded before the call.
    - The name is a **self-identifying sibling** derived reversibly from the original:
      `IMG_1234.jpg` → `IMG_1234.jpg.fasttagger-api-<transaction-id>`, so the original path can be
      reconstructed **without SQLite** after a power cut. Collisions, unsupported names and paths
      too long for the suffix are refused (that file is read-only).
    - With `NULL`, error 1176 can leave the original deleted. With a backup path, the original
      survives under one of the two names.
    - FastTagger's own verified retained original stays the backup that restores use. The API
      backup is extra recovery evidence, not part of the user's version history. **A committed
      write removes it, on every file system**, once the replace is durable: the photo is verified,
      the photo and its folder are forced to the disk, and the verified retained original is still
      there, unchanged, and forced to the disk too. A folder is forced to the disk as far as its
      file system can do it: a share may not sync folders, and there the files are what is forced.
      The journal records the removal before the file goes. A successful return of `ReplaceFileW`
      and a readback of the content alone are not enough. What can't be established keeps it
      (another program holds it, the retained original is missing or differs, a flush fails); the
      user can then remove it in Retained Originals (§8.8), under the same conditions.
    - Reason: in normal use a committed write leaves no file of FastTagger's beside the photos.
      Kept, the API backups pile up, one full copy of the photo for each write. The photo stays
      recoverable at every point by the order of the steps: the copy is verified, the photo is
      replaced, the replace is durable, the API backup goes, and then, with the setting of §8.8
      off, the copy goes.
    - After **every** outcome (success, 1175, 1176, 1177), inspect the destination, the prepared
      file, the retained backup and the API backup before deciding. Never reuse a prepared file that
      may be modified.
    - The Windows tests on the file systems of §4.2's test list (without OneDrive) must show that no
      interruption can leave the destination **and** every usable recovery copy missing,
      **including when the original was moved to the API backup and the recent `COMMITTING` record
      was lost**. The original must stay identifiable from the evidence on disk alone. Where a run
      doesn't show it, the folder check must find what is missing and refuse such folders.
  - **macOS and Linux:** a `rename` on the same file system.
- Flush the destination and its directory where supported.
- Reconcile every partial outcome, **including a missing destination**.
- Verify the committed file's **content** against the prepared content, and its **file-system
  metadata** against the preservation policy. These are two separate invariants. Attributes or NTFS
  streams that the platform merged are not unexplained differences. **A policy mismatch after the
  replace is `NEEDS_RECOVERY`, not success.**
- **Never delete the retained original just because the replace call returned success.** Only the
  setting of §8.8 removes it, and only after the confirmation (§9.5) and a durable commit.

### 9.5 Confirm

- Read and fingerprint the actual destination, and compare it with the prepared file and the
  evidence.
- `COMMITTED` only after reconciliation. Otherwise `NEEDS_RECOVERY`, with all evidence kept.

### 9.6 Folder check

The folder check takes the place of a list of supported file systems (§4.2). It is made for each
destination folder, with files that FastTagger creates there itself (never with a photo) and with
the platform calls that the write uses. It looks at what is then on disk:

- **safe replace:** the replace of §9.4 puts the complete new file in the place of the old one; on
  Windows the complete old file is then under the backup name,
- **flush:** the flush of §9.2 succeeds,
- **preserved attributes:** a new file takes the attributes that §4.4 keeps and gives them back
  unchanged. Whether the attributes of one photo can be kept is decided for that photo (§9.2),
- **no-overwrite publish:** the rename of §9.8 publishes where nothing is, and fails without touching
  the file where one is. **Where the folder has no such rename** (the system says it is not
  supported, as on a NAS over SMB and on exFAT on macOS), **the folder is still written**, and a
  missing-destination recovery there is refused. A publish that overwrote or touched a file that was
  there still refuses the write.

A check that fails **or can't be answered** refuses the write, with its reason. That is a hard
refusal (§1.5). An answer holds for its own folder only and is never taken from a file system's name
or from another folder.

**A passed answer is kept for 10 minutes** for the same folder on the same file system, so
repeated writes there don't pay for the check each time.
A failed or unanswered check is never kept. A refused or uncertain write in that folder drops the
kept answer at once.

The folder check is one more check: it replaces or weakens none of the others in §8 and §9. It
can't prove that a photo survives a power cut (§4.2, §9.9).

### 9.7 Restore

Restoring a retained original is a **new transaction** through the same pipeline. **Restore batch**
(the last user batch) runs independent per-file restore transactions. It never promises atomicity of
the batch, and it reports restored, skipped, conflicted and failed files separately.

- The destination must still match the recorded committed revision. Otherwise it is a reviewed
  conflict.
- The current file is first kept as a recoverable version.
- **A restore is exact to the byte:** the preparation **copies the retained original's bytes** and
  its required file-system metadata into a new staged file. It never calls the metadata backend and
  never builds metadata again from semantic values. The staged restore is verified against the
  retained original's hash before the commit. The restore is complete only when the destination
  matches the retained original **byte for byte**.
- It uses the same journal, lock, order of durable backups, replace operation and recovery table as
  an ordinary write.

### 9.8 Missing-destination recovery

This is the one exception in publication. `ReplaceFileW` needs an existing destination. So, for a
reviewed recovery where the destination is missing:

- Keep the surviving backup untouched.
- Prepare and flush an **independent copy**.
- Check again under the writer lock that the destination is still absent.
- Publish with a platform-qualified **no-overwrite rename** on the same file system, which fails if
  a file has appeared.
- Never create a placeholder just to use `ReplaceFileW`, and never move the only surviving copy.
- Verify the published bytes and attributes. Keep the surviving backup until it is reconciled.
- Any uncertain outcome stays `NEEDS_RECOVERY`.
- **Never use `std::fs::rename` for this publish**, because it overwrites an existing file. Use
  `renamex_np(RENAME_EXCL)` on macOS and `MoveFileExW` **without** `MOVEFILE_REPLACE_EXISTING` on
  Windows. If no qualified atomic no-overwrite primitive is available, the recovery is refused and a
  conflicting destination is left untouched.

This is a branch in `commit.rs`, not a separate framework.

### 9.9 Limits

- Atomicity is per file, where the file system guarantees it.
- External writers can't be excluded universally. The last-moment revision check narrows that window
  but can't close it.
- A folder whose folder check fails or can't be answered is read-only. That a folder passes does not
  prove that a photo in it survives a power cut: no check can prove that.

---

## 10. Native metadata backend

### 10.1 No metadata program

**The product holds its own metadata code.** It reads and writes in-process. It ships no ExifTool,
no Perl and no other metadata program, starts no subprocess for metadata, and downloads nothing at
build time (beyond the locked crates), at install or at first launch.

- The code that ships starts no program for metadata and holds no ExifTool or Perl supervisor,
  launcher or path. A test checks it.
- The whole test suite, with the real photos, passes with the oracle's runtime physically absent;
  only the comparisons with the oracle report `NOT_RUN` then.
- There is no ExifTool fallback and no switch between backends in the application. What the native
  backend can't do is refused visibly.

### 10.2 Rules for all native code

- **In-process and synchronous:** plain functions on FastTagger's own bounded worker threads. No
  subprocess, no thread pool of a crate, no global state.
  - **interactive reads** (the selection, View All Metadata) can be cancelled between files,
  - **verification reads** run in the writing thread, are never queued behind interactive reads and
    never cancelled by navigation,
  - **preparation** is serial per process.
- **Bounded:** code in the process can't be killed, so it must end by itself. File size, and the
  counts of segments, packets, datasets, attributes, occurrences and nesting have fixed limits. The
  worst case within them is measured and short. Over a limit the file is read-only, with the reason.
- **No panic and no guess:** a malformed or unknown structure is a typed error or an explicit
  *present, not decoded* entry. **Unknown is not missing**, and an unreadable container is never
  read as an empty one. Third-party parsers get only input that passed FastTagger's own bounds.
- **Names:** a `TagId` uses ExifTool's *documented* tag names (the family 1 group and the name),
  because FPT settings hold those names. They come from the public documentation and from observing
  the oracle, never from its source. A tag without a name in FastTagger's table is shown by its
  number or by its namespace and local name; a field mapped to it is read-only.
- **Values:** exact, in their stored order, with every occurrence. Presentation formatting stays out
  of snapshots. Reads are **physical**. Composite values (MWG) are computed from the snapshot, with
  their physical sources, and never stand for a physical read.
- **Independence:** the inspectors share no code with the readers and writers below, and the
  comparison inside the rewritten containers (§9.3) shares none with the writers.

### 10.3 Crates

| Container | Crate | Licence | Reads | Writes | FastTagger's own part |
|---|---|---|---|---|---|
| JPEG segments | `img-parts` 0.4 | MIT OR Apache-2.0 | yes | yes: the segment list; from the scan to the end of the file it keeps every byte | the identity check, the choice and place of the segments |
| EXIF | `kamadak-exif` 0.6 | BSD-2-Clause | yes | not used (its writer is marked experimental and writes a new block) | tag names; maker notes stay opaque |
| XMP packet | `roxmltree` 0.21 | MIT OR Apache-2.0 | yes: strict XML, DTDs refused, byte positions of every node | no (it is a reader) | the XMP reading rules and the packet editor |
| IPTC IIM, Photoshop image resources | none: the permissive crate found (`iptc` 0.5) only reads | — | — | — | reader and writer |
| IPTC digest | `md-5` 0.11 | MIT OR Apache-2.0 | — | — | when the digest is renewed (§10.5) |
| PNG and HEIC compression, PNG checksums | `flate2` | MIT OR Apache-2.0 | — | — | — |

- A change that adds one of these crates checks its current version, licence, advisories and
  maintenance again and records the result.
- **Checked and not used:**
  - `xmpkit` 0.1.6 (reads and writes XMP). It needs `quick-xml` 0.40, which had two open security
    advisories (RUSTSEC-2026-0194 and -0195, fixed in 0.41), so `cargo deny check` failed. In a
    trial (one keyword edit on each of 26 constructed packets, read back with the oracle) it also
    lost or changed other content in 9, or accepted a broken packet, without an error: white space
    around a value, CDATA text, a repeated property, `rdf:about`, a rebound prefix, a property named
    `Alt`, a cut-off packet, an entity declaration. §10.6 needs duplicate occurrences and exact
    values. It may be looked at again when both are fixed.
  - `little_exif` 0.6.23, the candidate for EXIF writing. It needed `quick-xml` 0.37 (the same two
    advisories), and in a trial on disposable copies of real photos it lost an EXIF tag and changed
    maker-note values in some of them. EXIF writing checks it again, and takes another way if it
    still does (§10.9).
  - `exif-oxide` (AGPL-3.0) and `exiftool-rs` (GPL-3.0, made from ExifTool's source): never used,
    never read, never downloaded (§1.3).
- **Supply chain:** `Cargo.lock` is committed. `cargo-deny` checks licences, sources and
  **advisories**. An open advisory on a shipped crate blocks a release until it is fixed or a
  documented exception is approved.

### 10.4 JPEG container (`img-parts`)

- **Identity check first:** the parsed file, encoded again without a change, must equal the source
  byte for byte. Otherwise the edit is refused before anything is written.
  - The crate keeps the scans, the end of the image and all data after it. It drops fill bytes,
    stray bytes and parameterless markers between segments. FastTagger keeps these three itself:
    the parsed file is the crate's segments with what lies between them.
  - A new container goes behind stray bytes and in front of parameterless markers, as with
    ExifTool. Only the fill bytes in front of a container that the edit takes out go with it, where
    stray bytes follow.
  - Stray bytes directly behind the start of the file, and a second SOI or a reserved marker in
    front of the image data, keep the file read-only.
- Only the segments of the footprint's containers are replaced, created or removed: XMP (APP1) and
  Photoshop (APP13). An existing one is replaced where it is. A new one goes where ExifTool puts it
  (§6.2). Nothing else is reordered, merged, split or rewritten.
- The multi-picture index (MPF) is never rewritten: the crate's EXIF and ICC setters, which do that,
  are not used. What the JpegInspector refuses (§6), no writer is asked for.
- The length limit of a segment is checked before encoding.

### 10.5 IPTC and Photoshop image resources (`iptc.rs`)

- **A complete parse or a refusal:** every byte of the Photoshop segment belongs to a known resource
  or to its padding, and every byte of the IIM block to a dataset or to trailing zeros. Extended
  datasets are refused.
- **Two IPTC blocks:** a photo with two IPTC blocks is read and written as ExifTool writes it: both
  blocks get the edit, and the digest is the one ExifTool writes.
- **A list split over segments:** a list of image resources split over several Photoshop segments
  directly behind each other (nothing but fill bytes and stray bytes between them) is read and
  edited as one list. An edit that changes it stores it where the first of them was, in one segment,
  or where it does not fit one, in several directly behind each other, each but the last full, as
  ExifTool does.
- An edit replaces, adds or removes only the datasets of the footprint. All other datasets, of every
  record, and all other resources stay byte for byte and in order.
- **Text is UTF-8.** A block that declares UTF-8 (`1:90` = ESC % G) keeps the declaration. A block
  that declares nothing, and whose text is ASCII or valid UTF-8, gets the declaration when its text
  is edited; this is an expected side effect in the footprint. A block that FastTagger creates
  declares UTF-8.
- **Text in another coding.** A block in an unknown character set (undeclared text that is not
  UTF-8) or in another declared one keeps its declaration and all text outside the edit byte for
  byte.
  - An edit of it writes ASCII only, and in a block that declares ISO 8859-1 also what that set
    holds. A value that the tag holds already keeps its bytes. Anything else is refused: it would be
    a guess.
  - Where no text in an unknown character set stays after the edit, the block is edited as one
    without such text, and declares UTF-8.
  - A declaration under which a plain letter may be another character is refused.
  - What is shown of text whose characters are not known is written to no other tag: an edit that
    would do so (`MWG:Keywords` of keywords that only such a block holds) is refused, with the
    reason. Where the XMP tag of the same field holds the same text already, it is no guess.
- A record that FastTagger creates gets its version dataset. A record that exists is not completed.
- **IPTCDigest** (resource `0x0425`, the MD5 of the IIM block): renewed, kept or created by the
  footprint's rule for the file's digest state (§5.4, §5.5). A renewed digest is the digest of the
  block written in the same file.
- An XMP-only edit creates no IPTC block, where FPT 4.3 leaves one that says nothing. An edit of
  `MWG:Keywords` creates one (§5.5).

### 10.6 XMP (`xmp.rs`, on `roxmltree`)

- **Reader:** strict XML in UTF-8, without a DTD or entity declarations. It accounts for every
  element, attribute and text of the packet. Property forms: attribute, element,
  `rdf:Bag`/`Seq`/`Alt`, language alternatives, structures (both RDF forms), qualifiers, several
  `rdf:Description` elements. A form that it doesn't know is `Unsupported`, never dropped.
- **Editor:** it changes the packet's **text at the positions of the edited properties** and leaves
  every other byte as it is: other properties and namespaces, qualifiers, white space, comments,
  padding and the toolkit note of the program that wrote the packet. It never serialises a packet
  from a model. A photo without XMP gets a new, minimal packet with FastTagger's own toolkit note.
- New lists have the container that the XMP specification gives the property (`dc:subject` and
  `lr:hierarchicalSubject`: `rdf:Bag`; `dc:creator`: `rdf:Seq`). An existing container keeps its
  kind. Language alternatives: the edited language changes, the others stay (§5.1).
- Values are escaped for where they stand. Characters that XML can't hold are refused when the value
  is staged.
- **Refused:** a property that is there more than once or in two forms, a packet in another encoding
  or not well-formed, a packet that would not fit its segment (it is never split).
- **Extended XMP:** read when its parts are complete, agree in GUID and length, and match their MD5.
  An edit changes the standard packet only: the extended segments and the property that names them
  stay byte for byte. An edit of a property that is in the extended part is refused. A photo whose
  extended part can't be read completely is read-only.

### 10.7 PNG container (`native_png.rs`)

Inflating, deflating and the checksum: `flate2`.
- **Identity check first,** as for JPEG: the chunks and what is behind them are the source, byte for
  byte, and every checksum is right. Otherwise the edit is refused before anything is written.
- Only the chunks of the footprint's containers are replaced, created or removed, at the places of
  §6.4. The packet and the IPTC block are read and edited by the code of §10.5 and §10.6, with its
  rules.
- A raw profile that exists keeps its chunk, its keyword, its name and its content (a list of image
  resources or a bare IPTC block). A new one is a list in a `zTXt` chunk. Where the same block is in
  both profiles (as ImageMagick writes it), both are edited alike. Two blocks that differ are
  refused.
- **Bounds:** 200,000 chunks; inflated data 16 MiB for a packet and 2 MiB for a profile; 5,000 values
  of an edited tag, because a packet here has no limit as small as a JPEG segment's, and the editor's
  time grows with the product of the old and the new values.
- EXIF (`eXIf`) is read and never written. Texts are read for View All Metadata. Every other chunk is
  listed with its size.

### 10.8 HEIC container (`native_heic.rs`)

Inflating and deflating: `flate2`.
- **The new file is the old file with a few stretches replaced:** the packet, the entries of a new
  one, the lengths of the boxes around them, and each number that is a position. Nothing is
  serialised from what was read. Every position goes through one function that says where an old
  byte is in the new file. What may hold a position and is not followed refuses the file (§6.5). The
  packet is read and edited by the code of §10.6, without the limits of a JPEG segment.
- **Bounds:** tables and films of 16 MiB; 4,096 boxes in a box, 16,384 items, 65,536 pieces and
  positions, 262,144 referenced items; 16 MiB for a packet (also inflated) and for an EXIF block;
  5,000 values of an edited tag, as for PNG.
- EXIF is read and never written. A place that it gives is shown as a position in the file. Every
  other item and box is listed with its size.
- **No HEVC decoder in the product.** Pictures come from the system's decoder where there is one.
  Reading, tagging, searching and restoring need none.

### 10.9 EXIF (`kamadak-exif`)

- Read: IFD0, IFD1, Exif, GPS and Interoperability tags. A **maker note is opaque**: listed with its
  size, *not decoded*, and kept byte for byte.
- **Not written yet.** EXIF writing comes when a required field needs it, as its own capability rows
  with the same evidence (§10.10). Its writer (`little_exif`, or own code that changes values in
  place) must keep every other EXIF tag and the maker note. A maker note that would have to move is
  refused (§9.3).

### 10.10 Coverage and the capability matrix

**What the native backend writes** in a JPEG:
- **IPTC:** Keywords, Caption-Abstract, ObjectName and the other IPTC tags that have a writable row
  in the capability matrix (below); `CodedCharacterSet` UTF-8; the IPTCDigest of the Photoshop
  resources kept consistent.
- **XMP:** `dc:subject`, `lr:hierarchicalSubject`, `dc:title`, `dc:description`, `xmp:Rating` and the
  other XMP tags that have a writable row in the capability matrix; extended XMP (§10.6).
- `MWG:Keywords` and every field built on these tags.
- **Every other segment, the picture data and all data after the end of the image: byte for byte.**
- **Photos that FPT edited earlier:** every profile that the JpegInspector accepts (§6). The backend
  adds no exception to the inspector's rule.
- Reading for the panel, the chooser and View All Metadata (§3.3).

PNG and HEIC are written by the rules of §6.4, §6.5, §10.7 and §10.8.

**Not supported yet, and visible as such:** decoding maker notes (§3.3), EXIF writing (§10.9), named
operations beyond those built (§3.4), editable formats other than JPEG, PNG and HEIC (§2). Video and
audio are excluded. No silent degradation: an unsupported structure is reported, never shown as
empty.

**The capability matrix** (`docs/CAPABILITIES.md`) lists all user-visible behaviour that depends on
the backend: configured reads and writes, composite effects, **View All Metadata coverage**, imports
and exports, preservation, diagnostics and errors.
- Each row records the operation, the file profile, the native support, the fixture evidence, the
  comparison policy and whether a release requires it.
- Capabilities are split into **physical read, semantic read, each specific edit, preparation and
  preservation guarantees, View All Metadata coverage, and diagnostics and error classes**.
- They are evaluated per file profile: supporting a tag doesn't mean supporting every file that
  holds it.
- A test checks that every writable tag and every refusal of the code has its row.
- A new write is added one narrow operation at a time, with the same WriteFootprint and
  PreservationPolicy, and compared with the oracle (§17.2) before it is enabled. Every mismatch is a
  regression until a fixture-backed rule explains it. Unusual structures are refused, not guessed.

### 10.11 The ExifTool oracle

ExifTool is an **oracle for development and tests only**. It implements `MetadataBackend` over the
pinned ExifTool, so that every test of the pipeline can run with either backend. It is test support
code (`crates/fasttagger-core/tests/oracle/`), compiled into test programs only, in neither the
library nor the application, and never in a package.

**Its runtime:**
- pinned and verified by hash per operating system (`runtime/manifest.json`), fetched by
  `tools/fetch_runtime.sh`; never found through `PATH`,
- **launch hygiene:** a trusted absolute path, a fixed working directory, a sanitised environment
  (no user `PERL5LIB`, `PERL5OPT` or ExifTool configuration files), a fixed ExifTool configuration,
- the pin is upgraded on purpose, and the comparisons run again. A comparison names the version it
  was made with,
- a test that needs it and doesn't find it reports `NOT_RUN`, and a release check that needs that
  comparison can't pass.

**Protocol:** `-stay_open True -@ -` with a unique `-executeN`, and one outstanding command per
process. `{readyN}` is a **framing marker only, not proof of success**. The structure of the
response, the status of each command (`-echo3`/`-echo4` with `${status}`), warnings and output files
are validated. Standard output and standard error are drained separately. There are deadlines and
size limits. **After any desynchronisation or uncertain response, the process is killed and
started again, never reused.**

**Arguments:** no shell. UTF-8 file names (on Windows `-charset filename=utf8` before the `-@`
source). **CR, LF and NUL are rejected in every argument of the control stream.** Tag names are
validated. Text goes through private UTF-8 value files (`-TAG<=file`). `FileName`, `Directory` and
the other file-system pseudo-tags are never used.

**Reads** are physical (every occurrence, with group, list type and structure). Composite (MWG)
reads are only compared, never the source for checking physical preservation.

**Writes** create a new file with `-o` in a staging or scratch directory and never use
`-overwrite_original*`. Neither its exit status nor `{readyN}` counts as success. On a timeout the
process is killed and confirmed dead before a retry at a fresh path.

---

## 11. Image browser

### 11.1 Directory indexer

- incremental enumeration with LightweightRevisions,
- **it never hashes every file while browsing**,
- file-system notifications are **hints only**; writes always do authoritative checks,
- a deterministic sort,
- defined handling of files that can't be accessed, duplicate paths and renamed files.

### 11.2 Thumbnails

- bounded workers, visible items first, obsolete requests cancelled,
- embedded EXIF thumbnails where safe,
- **EXIF orientation honoured**, and consistent colour handling,
- a cache keyed by identity, revision and decoder version, with memory and disk budgets.

### 11.3 Metadata loader

The selection is read at interactive priority. The grid never needs full metadata.

### 11.4 The window and its threads

- virtualized cells,
- **no I/O or decoding on the UI thread**,
- a selection independent of the rendered cells,
- stable positions while loading,
- pending edits survive a refresh,
- **UI callbacks never wait synchronously** on SQLite, metadata reads, files or workers. Results come
  back through a channel that the window empties before each frame, and results that depend on the
  selection carry a **generation ID**, so stale ones are dropped,
- SQLite writes go through one connection that a worker owns,
- long tasks report progress, a cancel where it is safe, and a terminal result,
- the keyword chooser is a **virtualized flat list of visible rows** (`node_id, depth, expanded,
  checked/partial, label`) projected from the compiled taxonomy, not a recursive tree of components,
- the Pending Changes table keeps its model in Rust and edits by **operation ID, never by row
  index**. Sorting, filtering and virtualization never change the selection or the edit targets.

---

## 12. The window

### 12.1 Toolkit and renderers

- **egui** 0.37, an immediate-mode toolkit under permissive licences, in a native window (eframe,
  winit), drawn with OpenGL (glow). The versions and the patched repositories are in §18.4.
- **Without usable OpenGL** (where OpenGL 2.0 can't be used): on Windows the window is drawn with DirectX 12 (wgpu) instead, in
  software where there is no graphics driver. macOS and Linux builds hold none of it: there the
  window does not open, and a message says why.
- About FastTagger says which renderer draws the window. What happens on a remote desktop and in a
  virtual machine is measured and recorded in `docs/COMPATIBILITY.md`.

### 12.2 What the window must have

- the **virtualized grid of 10,000 items, the chooser of about 2,000 keywords** (a flat projection,
  tri-state, a search that keeps the ancestors as context) and the **editable Pending Changes
  table**,
- a native file dialog,
- on macOS, the **system menu bar** with every command of the window's own menus (the "Menu" button,
  the folder button's menu, the menu of the order, the options of the keyword lists, the menu of a
  photo), at the usual places (the application menu, File, Edit, View, Photo, Metadata, Window, Help),
  with the system's own items and Mac key equivalents. An item whose keys the window has gives the
  window that key press, so the window's own rules (§3.8) decide what it does, and no key does two
  things. Enabled and checked states follow the window. The window then has no "Menu" button; the
  buttons of the work (the folder button, Sort, the pending changes) stay. Other systems keep the
  window's own menus. Reason: Mac users look for commands in the menu bar, and macOS gives its own
  items, key equivalents and accessibility there.
- worker results delivered without blocking (§11.4),
- light and dark themes with readable contrast (a test checks every pair of text and ground),
- names and states for a screen reader on everything that can be used.

### 12.3 Design

The design is FastTagger's own. Photos large, a quiet selection, the keyword panel with its tree and
search always there, the other fields readable and out of the way, and what is staged and what is
written always visible. FPT's keys and wording stay (§3.8).

### 12.4 GUI testing

- `egui_kittest` drives the real window without a display, with keys and clicks at elements found by
  their accessible names, so the tests also hold what a screen reader finds.
- Screenshots are taken of the real window.
- A test build (`ui-test`, off in every release) has an **MCP server for the window**, so that a test
  can use the window as a person does. Its guards keep it out of releases.
- **Acceptance by a person on real Windows and macOS desktops is still required.**

---

## 13. Architecture and code layout

```
┌───────────────────────────── fasttagger (egui app) ─────────────────────────────┐
│ MainWindow · ThumbnailGrid · MetadataPanel · Fast Tagger view · KeywordChooser  │
│ PendingChanges (batch impact + per-file preview) · ViewAllMetadata · Recovery/  │
│ Restore · ImportWizard · Diagnostics/About · Settings                           │
└──────────────────────────────────────┬──────────────────────────────────────────┘
                     (the window calls core functions directly; no view-model layer)
┌──────────────────────────────────────┴──────────────────────────────────────────┐
│ fasttagger-core (flat modules)                                                  │
│  KeywordCompiler · FieldDefinitions · MetadataSnapshot · StagedOperation ·      │
│  ChangeSet · PatchPlanner (+WriteFootprint) · BatchImpact · Validation ·        │
│  JpegInspector (read-only) · CommitCoordinator · FsOps (per platform)           │
├───────────────────────────┬─────────────────────────────────────────────────────┤
│ store.rs (SQLite)         │ thumbs.rs                                           │
│ staged ops, transactions, │  DirectoryIndexer · ThumbnailService · cache        │
│ backups, settings, import │                                                     │
└───────────────────────────┴─────────────────────────────────────────────────────┘
                trait MetadataBackend: read · prepare(patch → new file) ·
                     capabilities(file profile) · diagnostics
            ┌──────────────────────┴───────────────────────┐
  native.rs + xmp.rs + iptc.rs                  the ExifTool oracle
  the product's backend: in-process,            test support code only, never in the
  per operation × file profile                  library or the application (§10.11)
```

The diagram shows *responsibilities*, not layers. The main modules are:

```
crates/
  fasttagger-core/      # library, no GUI dependencies
    model.rs            # TagId, Value, FieldDef, Snapshot, StagedOp, Plan (patch + footprint)
    keywords.rs         # parse → expand → serialise
    plan.rs             # plan_for(file, ops) -> Plan; impact(&[Plan]) -> counts
    jpeg.rs             # read-only segment walker + fingerprints (JpegInspector)
    png.rs, heic.rs     # the PngInspector and the HeicInspector
    commit.rs           # the §9 transaction; #[cfg] functions for ReplaceFileW / rename
    store.rs            # rusqlite: staged ops, transactions, backups, settings
    native.rs           # impl MetadataBackend: the JPEG container, EXIF read, putting it together
    native_png.rs, native_heic.rs   # the PNG and HEIC containers
    xmp.rs              # XMP packet: reader and text editor
    iptc.rs             # IPTC IIM + Photoshop image resources: reader and writer, the digest
    import.rs           # FPT migration
    thumbs.rs           # indexer + thumbnail cache
  fasttagger-core/tests/oracle/   # test support: the ExifTool supervisor and its runtime (§10.11)
  fasttagger/           # binary: the egui window, and the command line and MCP server as subcommands
```

- The native metadata code stays in modules of `fasttagger-core`. **It never becomes a third
  crate.**
- Material that only the development process needs is not part of the source tree. Everything that
  builds, tests, packages and releases FastTagger works without it. A test that reads such material
  reports `NOT_RUN` where it is absent.

---

## 14. Untrusted input, privacy and diagnostics

### 14.1 Untrusted input

Images, metadata, settings XML, keyword lists and imported commands are untrusted.

- No shell, ever. **XML is parsed with external entities disabled** and with bounded resources.
- Decoder memory and dimensions, queues and concurrency, and the sizes, counts and nesting that the
  metadata readers accept are bounded (§10.2). In the tests, the oracle's subprocess time and output
  are bounded.
- **No metadata input may panic the application** (a release build aborts on a panic). What can't be
  read is a typed error and a read-only file.
- Folder scans don't follow links. Writes go only to the selected targets.
- Temporary, staging and backup directories are protected. **Where the file system has no
  permissions, the staged file and the retained original are no more readable than the photo
  itself.** The store and the journal stay in the local application data folder, with permissions.
- Imported paths are validated. **File-system-changing pseudo-tags** (`FileName`, `Directory` and
  the like) and arbitrary options are rejected in field mappings and patches.
- A file name or a metadata value is never treated as an option, as markup or as a dataset boundary.

### 14.2 Privacy

- local only, no telemetry by default,
- routine logs leave out file names, keywords, captions and GPS,
- the store, the journal and the retained originals are protected with file-system permissions,
- **private user files (photos, keyword lists, settings exports, sidecars) never appear in public
  CI, screenshots or reports.** Public tests use only
  **synthetic images generated by test code** (§17.8).

### 14.3 Diagnostics

The Diagnostics screen (About) shows the versions (the application, the metadata backend, the
footprint rules), the validity of the configuration, the storage that retained backups use, and a
sanitised report that the user confirms before it is exported. No photo's file name and no metadata
value is part of it.

---

## 15. Text for users and other points

- **Text for users follows ASD-STE100 Simplified Technical English, to about 80 %:** the window's
  labels, help, tooltips and messages (also the refusal reasons and errors from the core that a user
  sees), the README, the user documents in `docs/`, and the package descriptions.
  - Its writing rules apply: short sentences (an instruction at most 20 words, a description at most
    25), one instruction per sentence, the imperative for instructions, the active voice, no phrasal
    verbs, one word for one meaning, and the same name for the same thing everywhere.
  - The approved words of its dictionary are used where practical. The names of FastTagger's own
    things and of metadata fields (keyword, caption, title, folder, metadata, EXIF, XMP) are allowed
    as technical names.
  - Comments, tests and development documents are not in scope. It is not a certified STE text.
- Localization, printing and automatic updates are later work.
- A search database is a separate SQLite index, built by indexing again.
- **Portable use** means that the settings travel with the program, as a settings file next to it.
  The store, the journal and the retained originals stay in the computer's local data folder
  (§14.1), so nothing about a write depends on a removable drive being present. A portable Windows
  build is not made: the signed installer meets the zero-config goal.

---

## 16. Access for agents and scripts

FastTagger can be used by a script or an AI agent: a **command line** (subcommands of the same
binary, JSON output) and an **MCP server** over the same core functions.

- Both use the normal pipeline: staging, preview, write, verify. There is no separate write path.
- An agent may stage, write what is pending (also what a person staged, as the Write button does),
  restore, and take the recovery decisions that the window offers. It may also change settings,
  import FPT settings and update the search index.
- **Removing retained originals is refused to an agent.** So is turning off the setting of §8.8,
  because each later write would then remove its copy.
- Every rule of §1.5 holds: hard refusals stay refusals, and conflicts need a new plan.

---

## 17. Testing

### 17.1 Pure domain

- keyword grammar fixtures and all 8 expansion combinations, malformed input and recovery,
  duplicates and order across files, conflicting definitions, Unicode and literal separators,
- mixed-value, list and scalar operations, fields with several targets, footprint resolution,
  BatchImpact counts,
- **overlap cases**: direct/direct, direct/composite and composite/composite, each with equal,
  compatible and conflicting effects,
- MWG effects with IPTC absent, present with a matching digest, present with a mismatched digest,
  and present with no digest,
- **the container code as pure functions** (bytes in, bytes out): the reader and writer of IIM and
  image resources, the XMP packet reader and editor, the EXIF reader, the segment list. For each: an
  edit and its inverse give the first bytes back where the format allows it, an edit that changes
  nothing changes no byte, and the bytes outside the edit are the same,
- keyword files edited while the chooser is open, invalid reloads, a restart with a stale library,
  operations staged before an edit.

**Property tests:**
- staging the same operation ID again is idempotent,
- two separate user actions with the same value follow the field's semantics,
- staged results don't change when keyword files change,
- changing a field definition invalidates plans without losing the intent,
- an external change produces a conflict,
- expansion is deterministic.

### 17.2 Metadata integration

- real photos (with and without IPTC), canonical readback, **footprint verification with the MWG
  side effects**,
- **the shadow comparison with the ExifTool oracle** (§10.11), on synthetic profiles and on
  disposable copies of real photos, FPT-edited ones among them:
  - **reads:** the native snapshot against the oracle's physical read of the same file, for every
    standard EXIF, IPTC and XMP tag, with duplicates, order and structure,
  - **writes:** the same plan prepared by the native backend and by the oracle. The **oracle reads
    both** prepared files, and both reads are compared with each other and with the footprint. The
    native file also passes the inspector and the comparison inside the containers,
  - **refusals:** every profile that only one of the two accepts is listed,
  - an allowed difference (the toolkit note, the order or place of a new segment, a record version
    that only ExifTool adds, formatting inside the packet) is a **named rule with a fixture**, kept in
    one list that the capability matrix cites. Any other mismatch fails,
  - each run records the oracle's version, and its counts are reported without file names or values,
- **compressed image data byte-identical**, progressive and multi-scan JPEGs, opaque APP segments,
  ICC, embedded thumbnails, extended XMP,
- **metamorphic tests** (changing keywords leaves everything else unchanged),
- rejection of structures that can't be verified,
- **decode comparisons** before and after for every supported structural profile; ICC split across
  segments,
- standard and non-standard metadata locations, several physical occurrences; **an MWG read must not
  be able to hide an unrelated physical change**,
- associated XMP sidecars (the edit is blocked), **including a sidecar that appears between staging
  and commit**,
- synthetic JPEGs with secondary JPEGs, MPF offsets and a Samsung trailer: **the data after EOI
  survives a write byte for byte, and every MPF entry still leads to its image, unless the review
  announced that it would not** (§6.2). With video after EOI, an unknown trailer or an MPF index that
  does not lead to its images: **the edit is written with those bytes kept, and the review says so
  before Write.** With an AFCP trailer: **the edit is refused and the source is untouched.** For
  every structure that §6.1 lets FastTagger write where a stricter rule would refuse it, the same
  edit by ExifTool moves everything that FastTagger's moves,
- language alternatives, Unicode, values with newlines and delimiters, orientation.

### 17.3 Failure injection

- every documented partial-failure state of `ReplaceFileW`,
- a backend that fails during preparation, leaves a partial or damaged file, or reports success
  wrongly (expected: `PREPARATION_FAILED` and an automatic retry, or a failed verification; never a
  commit). For the oracle also a crash, a timeout and garbage output,
- read-only files, a full disk, **two FastTagger processes on the same image** (window and window,
  and window and a headless test process that uses the core directly; with competing writers before,
  during and after the replace), external changes during preparation **and while the retained backup
  is copied** (a change completed before the final check before the replace must give `CONFLICT`
  and is never overwritten), cancel and then restart, a failed backup,
- recovery keeps **every uniquely identifiable** original or committed version,
- kill **before and after each** journal commit, file sync, directory sync, backup creation and
  replace, with **real process termination** as well as simulated failures. Assert the recovery
  classification and **the bytes that survive**, not only the journal state,
- **Windows, recovery without SQLite:** interrupt after the original moved to the API backup and
  before the replacement is in place. Start again with a **fresh SQLite database with no
  transaction, staging or backup records**, open the folder, and verify that a scan independent of
  the browser's extension filter finds the self-identifying API backup, reconstructs the original
  path without SQLite and offers a reviewed recovery. Run that recovery into the missing destination:
  exact bytes, no overwrite, the surviving backup kept on failure. Repeat with a conflicting file
  created at the destination before the publish. The interruption inside `ReplaceFileW` is
  reproduced as a **deterministic on-disk state fixture** on disposable files; a process kill can't
  be assumed to hit an internal step of the API,
- the Windows power-loss qualification covers the boundary **before and after the cleanup of the API
  backup**. The cleanup doesn't depend on a qualification of each file system: it removes the API
  backup only while a verified retained original, forced to the disk, holds the replaced photo
  (§9.4). Where the photo or that copy can't be forced to the disk, the cleanup doesn't happen,
- **process termination is not a power-cut test.** Claims of safety against power loss rest on the
  documented flush semantics of the platforms (`F_FULLFSYNC`, `FlushFileBuffers`), checked in the runs
  on the file systems of §4.2's test list and in the package qualification (§19), and never inferred
  from a folder check. A missing qualification is reported honestly,
- **folder checks** (§9.6): each of them failing, and each of them not answerable, refuses the write
  with its reason and leaves the photo untouched. The file systems of §4.2's test list are run, or
  recorded as `NOT_RUN`,
- changes of file identity, hard links, symlink swaps, renamed destinations, NTFS alternate streams,
  ACL failures, macOS extended attributes.

### 17.4 End to end

- multi-select and keyboard, the Metadata panel, Pending Changes (**batch impact against actual
  results**; mixed batches of no-ops, conflicts and successes), Fast Tagger, the chooser, migration,
- **restore after a wrong but valid batch**, a restore conflict, repeated restores and restarts, a
  backup missing or corrupt,
- **Restore batch** after a wrong edit of 500 files (the restored files match the originals **byte
  for byte**), and the warning of the space estimate,
- closing the window, a shutdown request of the system, and a new launch while edits are pending or a
  transaction is in progress,
- the clean-machine self-test (§18).

### 17.5 Security

- malformed and hostile JPEG, XML (entity expansion) and keyword lists,
- **hostile metadata containers:** damaged, truncated and oversized segments, IIM blocks, image
  resources, XMP packets (DTD, entities, deep nesting, many attributes, foreign encodings), extended
  XMP parts and TIFF directories (loops, offsets outside the block). For each native reader,
  thousands of generated variants, with a fixed seed and a bound: **no panic, no unbounded work, no
  write of a file that the reader could not account for**,
- values that look like markup, dataset headers, packet ends or segment markers: they come back as
  values and change no structure,
- unsafe imported mappings and commands,
- for the oracle: a hostile subprocess environment, values with protocol delimiters, file names and
  tag names with CR or LF (**no injected argument or `-execute` reaches ExifTool**),
- symlinks and path traversal,
- **public artifacts are checked to contain no private user files, and no file name or metadata
  value of one**; a package is checked to contain no oracle.

### 17.6 Performance

- **Browsing:** 10,000 synthetic JPEGs; browsing responsiveness, **bytes read on open** (no full
  hashing), latency of the first thumbnail, peak memory, no blocking of the UI thread, measured on
  named hardware.
- **Safety under load:** bounded queues; verification keeps progressing during continuous browsing.
- **For a release:** latency percentiles, cache and worker metrics, the speed of a cancel, and the
  throughput of verified transactions for batches of 1, 100 and 1,000, with the time of each
  component.

Baselines are recorded on named hardware, with versioned data and reproducible methods. No target is
invented before it is measured. **The performance budget** has limits for batch writes and restores,
a single write, cancel, selection, thumbnails and the worker. It is a development target that
`tests/perf.rs` checks, not a promise to users. A later run more than 25 % worse than the baseline on
the same hardware is recorded as an issue to look into.

**Reads during a write:** for now, the Metadata panel may show the fields of a newly selected photo
only when a running write ends. The window never waits, and it shows the progress. Reading during a
write is later work.

### 17.7 Interoperability

The applications of §3.5 see the keywords correctly.

### 17.8 Fixture policy

- **Real photos are always tested; they are never committed.** Leaving them out of git does not
  reduce testing.
- **No image files or XMP sidecars are committed** to this repository, also no screenshots and no
  generated fixtures. `.gitignore` and a check of the tracked files enforce it. **The one exception**
  is the showcase screenshots: PNG files directly in `docs/showcase/`, not in a folder below it. They
  show the real window with photos that their author published for this purpose. They are
  illustrations, never test fixtures, and no test reads them. The checks allow these files and no
  other image file.
- **Text-only fixtures written for tests** (keyword-grammar goldens with invented keywords, settings
  samples) are committed. Goldens made from real keyword lists are private like the photos.
- Public tests use **synthetic images generated by test code at test time**: a **minimal** generator
  of valid JPEGs, and byte-level construction of special segments, trailers, MPF and malformed cases.
  There is no general JPEG encoder for tests. Complex valid profiles come from the private photos or
  from targeted generators, and profiles without enough verification evidence stay read-only. The
  generator is code, so it is committed; its output is not.
- **Real photos are in a separate private repository** with a manifest (per file: an ID, the path,
  SHA-256, size, provenance, ownership and redistribution status, the FPT build, the user action,
  the expected results) and FPT's reference outputs. Each reference output records its source and
  expected-output SHA-256, the FPT build, the ExifTool version, the platform and the exact user
  action. FastTagger finds a clone of it through the environment variable
  `FASTTAGGER_CORPUS`, **never through a git submodule**: a submodule would expose the private
  repository and break public clones. This repository commits only **`tests/corpus.lock`**: the
  expected commit of the corpus and the SHA-256 of its manifest. Private file names stay private.
- **The private photos are read-only input.** Every test that writes metadata uses a **disposable
  copy outside both repositories**. Originals are never write destinations. Their hashes are checked
  again after the suite.
- **Before use, tests verify** the corpus commit against the lock and every file's hash against the
  manifest. A missing, wrong or stale corpus is reported as such, never silently tested. Updating
  the corpus means updating `corpus.lock` in the same change. Files kept only locally are declared
  in an untracked local manifest and verified by their own hashes where present. **A check that
  needs a missing local file can't pass.**
- **CI** may clone the corpus with a **read-only deploy key** stored as a secret, but **only on
  the repository's own branches, never for pull requests from forks**. Corpus contents never appear in logs, uploaded artifacts or reports;
  evidence cites fixture IDs and hashes.
- The tests with real photos are a **required part of the suite**, and the development machine
  always runs them. Where the files are absent they
  report `NOT_RUN`, never a pass, and **no check that depends on them can pass.**
- Every expected result records its provenance and comparison rules.
- `--selftest` is separate from the fixture tests: it checks the *installed* application and its
  state (with one complete write on a generated picture) and never touches photos.

### 17.9 Format suites

Each editable format has its own suite:
- **JPEG:** §17.1 to §17.5.
- **PNG:** the shadow comparison (§17.2) on generated profiles, the hostile files of §17.5, the whole
  recovery suite (§17.3) with PNGs, and a mixed folder in the window.
- **HEIC:** the shadow comparison on generated profiles **with the source as well as with the
  oracle**, random layouts (at least 1,000 a run), planted changes of which none is missed, the
  hostile files of §17.5, the whole recovery suite with HEICs, and a mixed folder in the window.
  What has not run on macOS stays `NOT_RUN`.

---

## 18. Distribution, signing and licence

### 18.1 Deliverables

| OS | Deliverable |
|---|---|
| macOS | A signed and notarized arm64 `.app` in a DMG |
| Windows | A signed per-user installer |
| Linux | An AppImage, best effort, after its clean install is verified |

The goal is one download and zero configuration. The package holds FastTagger's own executable and
its resources, and no other program. The installed application reports its own version, the version
of its metadata backend and the result of its self-test. **A release whose self-test fails on a
clean machine fails, even if the application launches.**

### 18.2 Package managers

FastTagger is a GUI application and is found like one (Spotlight and Launchpad, the Start menu, a
Linux launcher), not started from a terminal.
- **macOS:** a Homebrew cask that puts `FastTagger.app` in /Applications.
- **Windows:** Scoop and winget, with a Start-menu entry. Until the signed installer exists, they
  install the release's zip of `fasttagger.exe` (with LICENSE and THIRD_PARTY_LICENSES), then the
  installer. That zip is not a portable build: its settings stay in the usual place (§15).
- **Linux and macOS:** a Nix flake with a desktop entry and the `.app`.

They install the deliverables of §18.1 (Homebrew and Nix may build from the locked crates). They do
not replace the package checks of §19. `docs/PUBLISH.md` has the steps to enable them.

### 18.3 Signing and releases

- **macOS:** a Developer ID Application certificate of an individual Apple Developer Program
  membership. The `.app` is signed and notarized.
- **Windows:** the installer and the executable are signed through the SignPath Foundation's
  programme for open-source projects (the signer shown is the SignPath Foundation). It signs builds
  that CI makes from the public repository.
- **Credentials** live only in the CI secrets of the repository that builds the releases. Never in a
  repository, an issue, a log, a script or the hands of an AI agent.
- There are no nested executables of third parties to sign.
- The release build is a tag-triggered workflow (macOS arm64, Windows x64). Because nothing may be
  expected on the machine (§1.1), the Windows build links the C runtime statically, and a release
  refuses a `fasttagger.exe` that imports the Visual C++ runtime.
- **Each release has a manifest:** component versions, artifact hashes, signature checks and
  self-test results. Clean-machine tests cover install, an **offline** first launch, a second launch
  and uninstall. What the operating system's own checks say (Gatekeeper, SmartScreen) is recorded as
  observed, never assumed.

### 18.4 Licence

- **FastTagger is under the MIT licence.**
- **ExifTool and Perl are not redistributed.** They are used on development and test machines only
  (§10.11), so no release carries them or their licence texts. The product's metadata code is
  FastTagger's own, under MIT.
- **The window toolkit and its font:** egui is under MIT OR Apache-2.0. Two repositories outside
  crates.io are allowed, by exact URL in `deny.toml` and at an exact revision in
  `[patch.crates-io]`: https://github.com/storytold/egui (egui 0.37.0 with fixes for text input,
  scripts and the clipboard) and https://github.com/storytold/winit. The code uses nothing that
  plain egui 0.37 does not have, so the patch can be removed. egui's own fonts are not built in,
  because their licences (OFL-1.1, Ubuntu-font-1.0) are not of the policy. The font in the binary is
  Roboto, under Apache-2.0. The icons are drawn by FastTagger's code. There is no exception to the
  crate policy.
- **Rust crates:** `cargo-deny` allows MIT, Apache-2.0, BSD, ISC and Zlib. MPL-2.0 (weak copyleft)
  and anything else need a documented review. No GPL, LGPL or AGPL. `THIRD_PARTY_LICENSES` holds the
  notices of every crate in the binary (and of SQLite, which is built in), generated again for every
  release.
- **FPT** is under the GPL. FastTagger takes no code from it (§1.3).
- **Name:** FastTagger states that it is independent of FastPhotoTagger.

---

## 19. Release checks

A release passes six checks. Each check has a result: `PASS`, `FAIL`, `BLOCKED` (a prerequisite is
missing) or `NOT_RUN`. `NOT_RUN` and `BLOCKED` are never a pass. A result records the command, the
platform, the evidence and the limitations, and **names the metadata backend that it ran with**. A
result is `PASS` only when the test really ran on the named platform.

| Check | Establishes |
|---|---|
| **A. Browsing** | Browsing, selection and thumbnails work with 10,000 files; no I/O on the UI thread; responsiveness and memory **measured and recorded** on named hardware |
| **B. Reading** | Metadata reads (the canonical model), field definitions and the keyword compiler: the fixture and property tests pass, and the native reads pass the shadow comparison (§17.2) |
| **C. Staging** | Classic editing on one ChangeSet; immutable staging **persisted to SQLite before it is shown as staged**; Ctrl-S and Fast Tagger **never modify image files**; staged edits survive the end and restart of the application (the loss of the last edits in a power cut is accepted, §4.1); a correct batch impact |
| **D. Writing** | Transactions, verification, conflicts, recovery and **restore** pass the failure-injection suite (§17.3); the native writes pass the shadow comparison (§17.2); the whole suite passes with the oracle runtime physically absent (only the comparisons report `NOT_RUN` then) |
| **E. Compatibility** | Every required FPT behaviour of the approved feature inventory (§3.2) has a named fixture, provenance, a comparison policy and a passing test. The report lists the required fields and JPEG profiles still read-only or unsupported, with **the share of real-user JPEGs that can be edited safely**. An unapproved loss of required functionality is **FAIL** |
| **P. Packaging** | A clean install and launch on macOS arm64 and Windows x64; signature and notarization of the application and the installer; **the package contains no ExifTool, no Perl and no other metadata program**, and the application neither needs nor uses a preinstalled Java, Perl or ExifTool; the licence inventory of the crates in the binary, with no open advisory; a second launch and its self-test |

A release also needs the performance budget of §17.6, and acceptance by people on real desktops.
Per-OS checks that can't run on the machine at hand are `BLOCKED` or `NOT_RUN`, never `PASS`.
