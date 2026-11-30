//! The recovery suite, the tests of a use without a window and the property tests once more, with HEICs in the
//! place of the JPEGs (SPEC.md §9, §17.3, §17.9): the transaction and its recovery are the same for each
//! format that is edited.

// Each of the files is a program of its own too, with its own copy of the test support.
#![allow(clippy::duplicate_mod)]

#[path = "headless.rs"]
mod headless;
#[path = "properties.rs"]
mod properties;
#[path = "recovery.rs"]
mod recovery;
