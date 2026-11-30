//! The tests of the pipeline once more, with the ExifTool oracle in the place of the product's
//! backend (SPEC.md §10.11: "so that every test of the pipeline can run with either backend"). Where
//! the two differ on purpose, a test says so with `common::NATIVE`.
//!
//! Without the oracle this program reports `NOT_RUN` and ends (`common::backend`): all of its tests
//! are comparisons of the pipeline with the oracle's metadata code, and each runs in a program of
//! its own file on the native backend.

// Each of the files is a program of its own too, with its own copy of the test support.
#![allow(clippy::duplicate_mod)]

#[path = "classic.rs"]
mod classic;
#[path = "fields.rs"]
mod fields;
#[path = "headless.rs"]
mod headless;
#[path = "pipeline.rs"]
mod pipeline;
#[path = "properties.rs"]
mod properties;
#[path = "recovery.rs"]
mod recovery;
