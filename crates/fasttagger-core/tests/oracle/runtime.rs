//! The oracle's ExifTool + Perl runtime (SPEC.md §10.11): what is pinned, where the files are, and
//! whether they are the pinned ones.
//!
//! The pin is `runtime/manifest.json`, compiled into the test programs. `tools/fetch_runtime.sh` builds
//! a runtime directory from it and writes `runtime-files.sha256`, one line per file. The SHA-256
//! of that list is the tree digest that the manifest pins, so a runtime with a changed, added or
//! missing file is found without trusting anything inside the directory.
//!
//! Nothing here looks at `PATH`. The runtime is launched by absolute path only (`exiftool.rs`).

use super::{Error, Result};
use fasttagger_core::engine::platform_id;
use fasttagger_core::fsops::sha256_file;
use fasttagger_core::model::hex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};

const MANIFEST_JSON: &str = include_str!("../../../../runtime/manifest.json");
const FILE_LIST: &str = "runtime-files.sha256";
/// Written next to the list by the fetch script; it repeats the digest, so it is not in the list.
const BUILD_RECORD: &str = "RUNTIME.json";
const CONFIG_FILE: &str = "exiftool.config";

#[derive(Debug, Deserialize)]
struct Manifest {
    exiftool: Component,
    perl: Component,
    platforms: BTreeMap<String, PlatformPin>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Component {
    pub version: String,
    pub license: String,
    pub homepage: String,
    #[serde(default)]
    pub distribution: String,
}

#[derive(Debug, Deserialize)]
struct PlatformPin {
    tree_sha256: String,
    /// The Perl of this platform, where it is not the manifest's general one: ExifTool's package
    /// for Windows brings its own.
    #[serde(default)]
    perl: Option<Component>,
    launcher: String,
    script: String,
    artifacts: Vec<ArtifactPin>,
}

/// One downloaded archive of the runtime: its supply-chain record.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ArtifactPin {
    pub role: String,
    pub file: String,
    pub sha256: String,
    pub size: u64,
    pub urls: Vec<String>,
}

/// What the tests expect of the runtime.
#[derive(Debug, Clone, Serialize)]
pub struct RuntimePin {
    pub platform: String,
    pub exiftool: Component,
    pub perl: Component,
    pub tree_sha256: String,
    pub artifacts: Vec<ArtifactPin>,
    launcher: String,
    script: String,
}

/// The pin of this build's platform.
pub fn pin() -> Result<RuntimePin> {
    let platform = platform_id().ok_or_else(|| Error::runtime("no runtime is pinned for this platform"))?;
    pin_for(platform)
}

/// The pin of any platform of the manifest.
pub fn pin_for(platform: &str) -> Result<RuntimePin> {
    let manifest: Manifest = serde_json::from_str(MANIFEST_JSON)
        .map_err(|e| Error::runtime(format!("the embedded runtime manifest is not valid: {e}")))?;
    let p = manifest
        .platforms
        .get(platform)
        .ok_or_else(|| Error::runtime(format!("the runtime manifest has no platform {platform}")))?;
    if p.tree_sha256.len() != 64 || !p.tree_sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::runtime(format!(
            "the runtime of {platform} has no tree digest pinned"
        )));
    }
    Ok(RuntimePin {
        platform: platform.to_string(),
        exiftool: manifest.exiftool,
        perl: p.perl.clone().unwrap_or(manifest.perl),
        tree_sha256: p.tree_sha256.clone(),
        artifacts: p.artifacts.clone(),
        launcher: p.launcher.clone(),
        script: p.script.clone(),
    })
}

/// The files of one runtime directory that a launch needs. All paths are absolute.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RuntimeLayout {
    pub root: PathBuf,
    /// The executable that is started: Perl. On Windows it is the Perl of ExifTool's own
    /// package, started directly: the package's `exiftool.exe` does not start below a folder
    /// whose name is not in the system's code page (observed), and Perl with a script named
    /// from the runtime's folder does.
    pub launcher: PathBuf,
    /// The ExifTool script that Perl runs. `None` for a runtime whose launcher is ExifTool.
    pub script: Option<PathBuf>,
    /// FastTagger's fixed ExifTool configuration.
    pub config: PathBuf,
    /// The version that `-ver` must print.
    pub exiftool_version: String,
}

impl RuntimeLayout {
    /// The layout of the pinned runtime in `root`. It checks that `root` is absolute and that the
    /// launch files exist; it does not hash anything (see [`verify_tree`]).
    pub fn at(root: &Path) -> Result<RuntimeLayout> {
        let pin = pin()?;
        if !root.is_absolute() {
            return Err(Error::runtime("the runtime directory must be an absolute path").at(root));
        }
        let layout = RuntimeLayout {
            root: root.to_path_buf(),
            launcher: join_relative(root, &pin.launcher),
            script: (!pin.script.is_empty()).then(|| join_relative(root, &pin.script)),
            config: root.join(CONFIG_FILE),
            exiftool_version: pin.exiftool.version,
        };
        let needed = [Some(&layout.launcher), layout.script.as_ref(), Some(&layout.config)];
        for file in needed.into_iter().flatten() {
            if !file.is_file() {
                return Err(Error::runtime("the runtime is incomplete: a launch file is missing").at(file));
            }
        }
        Ok(layout)
    }
}

fn join_relative(root: &Path, relative: &str) -> PathBuf {
    relative.split('/').fold(root.to_path_buf(), |p, part| p.join(part))
}

/// Where `tools/fetch_runtime.sh` puts the runtime on a development machine, and where the tests
/// look for it. `FASTTAGGER_DEV_RUNTIME_BASE` names another place; a run without the oracle names
/// one where nothing is.
pub fn dev_dir() -> Result<PathBuf> {
    let pin = pin()?;
    let base = match std::env::var_os("FASTTAGGER_DEV_RUNTIME_BASE") {
        Some(base) if !base.is_empty() => PathBuf::from(base),
        _ => {
            let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                .filter(|h| !h.is_empty())
                .ok_or_else(|| {
                    Error::runtime("no home directory is set, so the development runtime cannot be found")
                })?;
            PathBuf::from(home).join(".cache").join("fasttagger").join("runtime")
        }
    };
    let short = pin.tree_sha256.get(..16).unwrap_or(&pin.tree_sha256);
    Ok(base.join(format!("{}-{short}", pin.platform)))
}

/// The result of comparing a runtime directory with the pin.
#[derive(Debug, Clone, Serialize)]
pub struct TreeReport {
    pub root: String,
    pub pinned_tree_sha256: String,
    pub found_tree_sha256: String,
    pub files: u64,
    pub symlinks: u64,
    /// The installed size: the sum of the sizes of the regular files.
    pub bytes: u64,
    /// `true` when every file was hashed, `false` when only presence and kind were checked.
    pub deep: bool,
    /// Empty when the directory is exactly the pinned runtime.
    pub problems: Vec<String>,
}

impl TreeReport {
    pub fn is_ok(&self) -> bool {
        self.problems.is_empty()
    }
}

const MAX_PROBLEMS: usize = 20;

/// Compares the runtime in `root` with the pin: the file list must have the pinned digest, every
/// listed file must be there and be what the list says, and nothing else may be there. With
/// `deep` every file is hashed; without it only presence and kind are checked (fast enough for
/// every start).
pub fn verify_tree(root: &Path, deep: bool) -> Result<TreeReport> {
    let pin = pin()?;
    let list_path = root.join(FILE_LIST);
    let list = std::fs::read(&list_path).map_err(|e| Error::io("reading the runtime file list", &list_path, &e))?;
    let mut report = TreeReport {
        root: root.display().to_string(),
        pinned_tree_sha256: pin.tree_sha256.clone(),
        found_tree_sha256: hex(&Sha256::digest(&list)),
        files: 0,
        symlinks: 0,
        bytes: 0,
        deep,
        problems: Vec::new(),
    };
    if report.found_tree_sha256 != pin.tree_sha256 {
        report
            .problems
            .push("the file list of the runtime is not the pinned one".to_string());
        return Ok(report);
    }
    let list =
        String::from_utf8(list).map_err(|_| Error::runtime("the runtime file list is not UTF-8").at(&list_path))?;

    let mut expected = BTreeSet::new();
    for line in list.lines() {
        let Some((what, relative)) = line.split_once("  ") else {
            report
                .problems
                .push("the runtime file list has a malformed line".to_string());
            return Ok(report);
        };
        expected.insert(relative.to_string());
        let path = join_relative(root, relative);
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(_) => {
                push_problem(&mut report, format!("missing: {relative}"));
                continue;
            }
        };
        if let Some(target) = what.strip_prefix("symlink:") {
            report.symlinks += 1;
            let found = std::fs::read_link(&path).ok();
            if found.as_deref() != Some(Path::new(target)) {
                push_problem(&mut report, format!("not the pinned link: {relative}"));
            }
            continue;
        }
        if !meta.is_file() {
            push_problem(&mut report, format!("not a regular file: {relative}"));
            continue;
        }
        report.files += 1;
        report.bytes += meta.len();
        if deep {
            let (found, _) = sha256_file(&path)?;
            if found != what {
                push_problem(&mut report, format!("changed: {relative}"));
            }
        }
    }

    let mut found = Vec::new();
    walk(root, "", &mut found)?;
    for relative in found {
        if relative != FILE_LIST && relative != BUILD_RECORD && !expected.contains(&relative) {
            push_problem(&mut report, format!("not part of the pinned runtime: {relative}"));
        }
    }
    Ok(report)
}

fn push_problem(report: &mut TreeReport, problem: String) {
    if report.problems.len() < MAX_PROBLEMS {
        report.problems.push(problem);
    } else if report.problems.len() == MAX_PROBLEMS {
        report.problems.push("(more problems are not listed)".to_string());
    }
}

/// Lists every non-directory entry below `dir` as a `/`-separated relative path. Links are
/// listed, never followed.
fn walk(dir: &Path, prefix: &str, out: &mut Vec<String>) -> Result<()> {
    let entries = std::fs::read_dir(dir).map_err(|e| Error::io("listing the runtime", dir, &e))?;
    for entry in entries {
        let entry = entry.map_err(|e| Error::io("listing the runtime", dir, &e))?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            return Err(Error::runtime("the runtime holds a file name that is not Unicode").at(dir));
        };
        let relative = if prefix.is_empty() {
            name.to_string()
        } else {
            format!("{prefix}/{name}")
        };
        let kind = entry
            .file_type()
            .map_err(|e| Error::io("listing the runtime", &entry.path(), &e))?;
        if kind.is_dir() {
            walk(&entry.path(), &relative, out)?;
        } else {
            out.push(relative);
        }
    }
    Ok(())
}

/// The processor architecture a native executable was built for, read from its header: `x86_64`
/// or `arm64`. Used to check that the launcher fits this build (SPEC.md §10.11: pinned and verified
/// per operating system).
pub fn executable_arch(path: &Path) -> Result<String> {
    let mut head = [0u8; 4096];
    let mut file = std::fs::File::open(path).map_err(|e| Error::io("opening the launcher", path, &e))?;
    let n = file
        .read(&mut head)
        .map_err(|e| Error::io("reading the launcher", path, &e))?;
    let head = head.get(..n).unwrap_or(&[]);
    let u16_at = |at: usize| head.get(at..at + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let u32_at = |at: usize| {
        head.get(at..at + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    let arch = if head.starts_with(b"\x7fELF") {
        match u16_at(18) {
            Some(62) => Some("x86_64"),
            Some(183) => Some("arm64"),
            _ => None,
        }
    } else if u32_at(0) == Some(0xfeed_facf) {
        match u32_at(4) {
            Some(0x0100_0007) => Some("x86_64"),
            Some(0x0100_000c) => Some("arm64"),
            _ => None,
        }
    } else if head.starts_with(b"MZ") {
        let pe = u32_at(0x3c).map(|o| o as usize);
        match pe.and_then(|o| (head.get(o..o + 4) == Some(b"PE\0\0")).then(|| u16_at(o + 4)).flatten()) {
            Some(0x8664) => Some("x86_64"),
            Some(0xaa64) => Some("arm64"),
            _ => None,
        }
    } else {
        None
    };
    arch.map(str::to_string)
        .ok_or_else(|| Error::runtime("the launcher is not an executable for a known architecture").at(path))
}

/// Checks of the launcher that the tree digest does not cover: it is executable, and it is built
/// for this processor. Returns the problems found.
pub fn check_launcher(layout: &RuntimeLayout) -> Vec<String> {
    let mut problems = Vec::new();
    let wanted = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x86_64"
    };
    match executable_arch(&layout.launcher) {
        Ok(arch) if arch == wanted => {}
        Ok(arch) => problems.push(format!("the launcher is built for {arch}, this build needs {wanted}")),
        Err(e) => problems.push(e.message),
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        match std::fs::metadata(&layout.launcher) {
            Ok(meta) if meta.permissions().mode() & 0o111 != 0 => {}
            Ok(_) => problems.push("the launcher has no execute permission".to_string()),
            Err(e) => problems.push(format!("the launcher cannot be examined: {e}")),
        }
    }
    problems
}
