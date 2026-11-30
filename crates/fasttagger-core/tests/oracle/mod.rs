//! The ExifTool oracle (SPEC.md §10.11): the pinned, unmodified ExifTool as a black box, which
//! FastTagger's own metadata code is held against. It is test support code: it is compiled into test
//! programs only, and nothing of it is in the library or in the application.
//!
//! - [`runtime`]: what is pinned, where the runtime is on a development machine, and whether it is
//!   the pinned one. `tools/fetch_runtime.sh` puts it there. No test does: a test that needs the
//!   oracle and does not find it reports `NOT_RUN`, which is no pass (SPEC.md §10.11).
//! - [`exiftool`]: the supervisor of the processes, and the [`MetadataBackend`] on top of it.
//!
//! [`MetadataBackend`]: fasttagger_core::commit::MetadataBackend

pub mod exiftool;
pub mod runtime;

// No test program uses all of them.
#[allow(unused_imports)]
pub use exiftool::{ExifToolBackend, Lane, Limits, Priority, Supervisor};
pub use runtime::RuntimeLayout;

use serde::Serialize;
use std::fmt;
use std::path::Path;

/// The pinned ExifTool, as far as this machine has it.
pub enum Oracle {
    /// The comparison reports `NOT_RUN`: that is not a pass of anything that needs it.
    NotRun(String),
    Ready(ExifToolBackend),
}

/// The oracle of this machine.
pub fn find() -> Oracle {
    match runtime::dev_dir() {
        Ok(dir) => find_in(&dir),
        Err(e) => Oracle::NotRun(format!("the oracle runtime cannot be located ({:?})", e.kind)),
    }
}

/// The oracle whose runtime is in `dir`. A runtime that is there and incomplete is a failure.
pub fn find_in(dir: &Path) -> Oracle {
    if !dir.is_dir() {
        return Oracle::NotRun("the oracle runtime is not on this machine".to_string());
    }
    let layout = RuntimeLayout::at(dir).expect("the oracle runtime is complete");
    let backend = ExifToolBackend::start(&layout, &Limits::default()).expect("the oracle starts");
    backend
        .supervisor()
        .version()
        .expect("the oracle reports its pinned version");
    Oracle::Ready(backend)
}

// ---------------------------------------------------------------------------------------------
// What can go wrong with a program of its own: more than the core's errors know.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum ErrorKind {
    /// A file or directory operation failed.
    Io,
    /// The runtime is missing, incomplete or not the pinned one.
    Runtime,
    /// ExifTool answered, and the answer says the operation failed.
    Backend,
    /// The conversation with ExifTool broke (end of file, a malformed or oversized response).
    Protocol,
    /// A deadline passed.
    Timeout,
    /// An argument that the argument stream would change (for example one with a line break).
    InvalidInput,
    /// Too many commands are waiting.
    Busy,
    /// A state that the code rules out.
    Internal,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub kind: ErrorKind,
    pub message: String,
    pub path: Option<String>,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Error {
        Error {
            kind,
            message: message.into(),
            path: None,
        }
    }

    pub fn at(mut self, path: &Path) -> Error {
        self.path = Some(path.to_string_lossy().into_owned());
        self
    }

    pub fn io(what: &str, path: &Path, source: &std::io::Error) -> Error {
        Error::new(ErrorKind::Io, format!("{what}: {source}")).at(path)
    }

    pub fn runtime(message: impl Into<String>) -> Error {
        Error::new(ErrorKind::Runtime, message)
    }

    pub fn protocol(message: impl Into<String>) -> Error {
        Error::new(ErrorKind::Protocol, message)
    }

    pub fn invalid(message: impl Into<String>) -> Error {
        Error::new(ErrorKind::InvalidInput, message)
    }

    pub fn internal(message: impl Into<String>) -> Error {
        Error::new(ErrorKind::Internal, message)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.path {
            Some(path) => write!(f, "{} ({path})", self.message),
            None => f.write_str(&self.message),
        }
    }
}

impl std::error::Error for Error {}

impl From<fasttagger_core::Error> for Error {
    fn from(e: fasttagger_core::Error) -> Error {
        let kind = match e.kind {
            fasttagger_core::ErrorKind::Io => ErrorKind::Io,
            fasttagger_core::ErrorKind::InvalidInput => ErrorKind::InvalidInput,
            fasttagger_core::ErrorKind::Busy => ErrorKind::Busy,
            _ => ErrorKind::Internal,
        };
        Error {
            kind,
            message: e.message,
            path: e.path,
        }
    }
}

/// What the pipeline is told by a backend: that it could not do it.
impl From<Error> for fasttagger_core::Error {
    fn from(e: Error) -> fasttagger_core::Error {
        let kind = match e.kind {
            ErrorKind::Io => fasttagger_core::ErrorKind::Io,
            ErrorKind::InvalidInput => fasttagger_core::ErrorKind::InvalidInput,
            ErrorKind::Busy => fasttagger_core::ErrorKind::Busy,
            ErrorKind::Internal => fasttagger_core::ErrorKind::Internal,
            ErrorKind::Runtime | ErrorKind::Backend | ErrorKind::Protocol | ErrorKind::Timeout => {
                fasttagger_core::ErrorKind::Backend
            }
        };
        fasttagger_core::Error {
            path: e.path,
            ..fasttagger_core::Error::new(kind, e.message)
        }
    }
}
