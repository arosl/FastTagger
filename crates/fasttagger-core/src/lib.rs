//! FastTagger core: everything except the GUI (SPEC.md §13).
//!
//! The GUI calls these functions directly. Every function takes and returns plain data that
//! serialises to JSON, and every safety decision is a returned result, so the commands and the MCP
//! server use the same core without a window (SPEC.md §1.5).
//!
//! The modules are flat on purpose (SPEC.md §1.4, "Keep it small"):
//!
//! - [`engine`]: what the GUI calls; the self-test.
//! - [`model`]: errors and the plain data of the API.
//! - [`plan`]: fields, write footprints and per-file plans.
//! - [`keywords`]: the keyword compiler and the chooser's state.
//! - [`multitag`]: the MultiTagger's lists, their file and their boxes.
//! - [`named`]: the named operations of FPT's Command Builder: CSV export and import, keywords of a
//!   reference photo, names from the date taken, the check of photos.
//! - [`inspect`]: the structure of a photo, whichever format it is.
//! - [`jpeg`]: the read-only JPEG inspector.
//! - [`png`]: the read-only PNG inspector.
//! - [`heic`]: the read-only HEIC inspector.
//! - [`commit`]: the per-file transaction, recovery and restore; the one trait.
//! - [`files`]: rename, copy, move and trash of photos, with what is kept of them.
//! - [`fsops`]: the file operations of the transaction, per platform.
//! - [`native`]: the native metadata backend: the JPEG container, the EXIF reader, and all of the
//!   native code put together.
//! - [`native_png`]: the PNG container of the native backend: its reader and its writer.
//! - [`native_heic`]: the HEIC container of the native backend: its reader and its writer.
//! - `exif_tags`: the documented names of EXIF tags, as data for `native`.
//! - [`meanings`]: what the values of a few tags mean, for View All Metadata and Compare only.
//! - [`iptc`]: the native reader and writer of the Photoshop resources and the IPTC block.
//! - [`xmp`]: XMP packets: the reader and the editor.
//! - [`search`]: the search index and FPT's search.
//! - [`store`]: SQLite settings, staged operations and the journal.
//! - [`import`]: the import of FastPhotoTagger settings.
//! - [`table`]: the tables of Inspect and Compare.
//! - [`suggest`]: the keywords that are suggested while one is typed.
//! - [`thumbs`]: the folder listing and the thumbnails of the browser.
//! - [`system_decoders`]: the decoders of the operating system, for the picture of a HEIC.
//! - [`sort`]: the arrangement of the browser: labels, sorting, terms that promote.
//! - [`synth`]: synthetic JPEGs, PNGs and HEICs for tests, the demo and the self-test.
//! - [`encode`]: the JPEG encoder of the pictures that FastTagger makes itself (exported slides).
//! - [`facts`]: what the Information box of the window shows of a photo besides its fields.

pub mod commit;
pub mod encode;
pub mod engine;
mod exif_tags;
pub mod facts;
pub mod files;
pub mod fsops;
pub mod heic;
pub mod import;
pub mod inspect;
pub mod iptc;
pub mod jpeg;
pub mod keywords;
pub mod meanings;
pub mod model;
pub mod multitag;
pub mod named;
pub mod native;
pub mod native_heic;
pub mod native_png;
pub mod plan;
pub mod png;
pub mod portable;
pub mod search;
pub mod sort;
pub mod store;
pub mod suggest;
pub mod synth;
pub mod system_decoders;
pub mod table;
pub mod thumbs;
pub mod xmp;

pub use model::{Error, ErrorKind, Result};
