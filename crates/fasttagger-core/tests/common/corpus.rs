//! The loader of the private corpus (SPEC.md §17.8).
//!
//! The corpus is read-only input. This loader never writes into it, and it gives a test only
//! disposable copies outside both repositories. Messages name fixture IDs and hashes, never a
//! file name or a metadata value.

use super::repository_root;
use fasttagger_core::fsops::sha256_file;
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Deserialize)]
struct Lock {
    commit: String,
    manifest_sha256: String,
}

#[derive(Debug, Deserialize)]
struct Manifest {
    fixture: Vec<Fixture>,
}

/// One file of the corpus, as its manifest describes it.
#[derive(Debug, Clone, Deserialize)]
pub struct Fixture {
    pub id: String,
    path: String,
    pub sha256: String,
    pub size: u64,
    #[serde(default)]
    pub derived_from: Option<String>,
    #[serde(default)]
    pub image_data_sha256: Option<String>,
}

/// A corpus that passed the lock check.
#[derive(Debug)]
pub struct Corpus {
    root: PathBuf,
    pub commit: String,
    pub manifest_sha256: String,
    pub fixtures: Vec<Fixture>,
}

pub enum Availability {
    /// The corpus is not configured on this machine. The test reports `NOT_RUN`; a gate that
    /// depends on it cannot pass.
    NotRun(String),
    Ready(Corpus),
}

/// Finds the corpus and checks it against `tests/corpus.lock`. A corpus that is configured but
/// missing, wrong or stale is a failure, never a silent skip.
pub fn open() -> Availability {
    open_at(std::env::var_os("FASTTAGGER_CORPUS").map(PathBuf::from))
}

/// The same for a corpus at a given place, or at none.
pub fn open_at(root: Option<PathBuf>) -> Availability {
    let Some(root) = root.filter(|root| !root.as_os_str().is_empty()) else {
        return Availability::NotRun("FASTTAGGER_CORPUS is not set".to_string());
    };
    assert!(
        root.is_dir(),
        "FASTTAGGER_CORPUS points to a directory that does not exist"
    );

    let lock_path = repository_root().join("tests").join("corpus.lock");
    let lock: Lock = toml::from_str(&std::fs::read_to_string(&lock_path).expect("tests/corpus.lock is readable"))
        .expect("tests/corpus.lock is valid");

    let commit = match Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["rev-parse", "HEAD"])
        .output()
    {
        Ok(head) => {
            assert!(head.status.success(), "FASTTAGGER_CORPUS is not a git clone");
            String::from_utf8_lossy(&head.stdout).trim().to_string()
        }
        // A test machine without git (the Windows run) gets a copy of the corpus that says its
        // commit where git itself keeps the commit of a checkout that is on no branch. Whatever
        // that file says, every file is still checked against the manifest below.
        Err(_) => std::fs::read_to_string(root.join(".git").join("HEAD"))
            .expect("the corpus says its commit in .git/HEAD")
            .trim()
            .to_string(),
    };
    assert_eq!(
        commit, lock.commit,
        "the corpus is stale: its commit is not the one tests/corpus.lock pins"
    );

    let manifest_path = root.join("manifest.toml");
    let (manifest_sha256, _) = sha256_file(&manifest_path).expect("the corpus manifest is readable");
    assert_eq!(
        manifest_sha256, lock.manifest_sha256,
        "the corpus is stale: its manifest is not the one tests/corpus.lock pins"
    );
    let manifest: Manifest =
        toml::from_str(&std::fs::read_to_string(&manifest_path).expect("the corpus manifest is readable"))
            .expect("the corpus manifest is valid TOML");

    let corpus = Corpus {
        root,
        commit,
        manifest_sha256,
        fixtures: manifest.fixture,
    };
    corpus
        .verify_files("before use")
        .expect("every corpus file is the file of the manifest");
    Availability::Ready(corpus)
}

impl Corpus {
    /// Checks every file against the manifest. Called before use and again after the suite.
    /// The error names the first fixture that differs, by its ID.
    pub fn verify_files(&self, when: &str) -> Result<(), String> {
        for fixture in &self.fixtures {
            let (sha256, size) = sha256_file(&self.root.join(&fixture.path))
                .map_err(|e| format!("corpus fixture {} cannot be read {when}: {:?}", fixture.id, e.kind))?;
            if size != fixture.size || sha256 != fixture.sha256 {
                return Err(format!(
                    "corpus fixture {} is not the file of the manifest {when}",
                    fixture.id
                ));
            }
        }
        Ok(())
    }

    /// The fixtures whose path is directly in `folder` (for example `user/photos`).
    pub fn in_folder(&self, folder: &str) -> Vec<&Fixture> {
        self.fixtures
            .iter()
            .filter(|f| f.path.rsplit_once('/').map(|(dir, _)| dir) == Some(folder))
            .collect()
    }

    /// Every JPEG of the corpus: the users' photos, and those before and after each step of the
    /// reference runs with FPT.
    pub fn photos(&self) -> Vec<&Fixture> {
        let is_jpeg = |f: &&Fixture| {
            let extension = f.path.rsplit_once('.').map(|(_, e)| e.to_lowercase());
            matches!(extension.as_deref(), Some("jpg" | "jpeg"))
        };
        self.fixtures.iter().filter(is_jpeg).collect()
    }

    pub fn by_id(&self, id: &str) -> Option<&Fixture> {
        self.fixtures.iter().find(|f| f.id == id)
    }

    /// The content of a text fixture (a keyword list). For the eyes of the test only.
    pub fn read(&self, fixture: &Fixture) -> Result<Vec<u8>, String> {
        std::fs::read(self.root.join(&fixture.path))
            .map_err(|e| format!("corpus fixture {} cannot be read: {}", fixture.id, e.kind()))
    }

    /// The content of a text file of the FPT reference runs that the manifest does not list (a
    /// settings export, the description of the runs), found by its SHA-256. The corpus commit of
    /// `tests/corpus.lock` holds it. For the eyes of the test only.
    pub fn run_file(&self, sha256: &str) -> Result<Vec<u8>, String> {
        let mut folders = vec![self.root.join("fpt")];
        while let Some(folder) = folders.pop() {
            let listed = std::fs::read_dir(&folder).map_err(|e| format!("the reference runs: {}", e.kind()))?;
            for item in listed {
                let path = item.map_err(|e| format!("the reference runs: {}", e.kind()))?.path();
                let is_text = matches!(path.extension().and_then(|e| e.to_str()), Some("xml" | "toml"));
                if path.is_dir() {
                    folders.push(path);
                } else if is_text && sha256_file(&path).is_ok_and(|(found, _)| found == sha256) {
                    return std::fs::read(&path).map_err(|e| format!("the reference runs: {}", e.kind()));
                }
            }
        }
        Err(format!("the reference runs hold no file with the SHA-256 {sha256}"))
    }

    /// Copies a fixture into `dir` under a neutral name (`<fixture id>.<extension>`) and returns
    /// the copy's path. `dir` must be outside both repositories.
    pub fn disposable_copy(&self, fixture: &Fixture, dir: &Path) -> Result<PathBuf, String> {
        let dir = dir
            .canonicalize()
            .map_err(|e| format!("the disposable directory: {}", e.kind()))?;
        for forbidden in [self.root.canonicalize(), repository_root().canonicalize()] {
            let forbidden = forbidden.map_err(|e| format!("a repository root: {}", e.kind()))?;
            if dir.starts_with(&forbidden) {
                return Err("a disposable copy must be outside both repositories".to_string());
            }
        }
        let extension = fixture.path.rsplit_once('.').map(|(_, e)| e).unwrap_or("bin");
        let target = dir.join(format!("{}.{extension}", fixture.id));
        let failed = |e: std::io::Error| format!("corpus fixture {} cannot be copied: {}", fixture.id, e.kind());
        std::fs::copy(self.root.join(&fixture.path), &target).map_err(failed)?;
        // The copy must be writable whatever the original's permissions are.
        let mut permissions = std::fs::metadata(&target).map_err(failed)?.permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        std::fs::set_permissions(&target, permissions).map_err(failed)?;
        Ok(target)
    }
}
