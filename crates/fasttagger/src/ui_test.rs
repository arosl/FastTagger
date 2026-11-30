//! What keeps a `ui-test` build on disposable photos (SPEC.md §12.4). The window's MCP server
//! asks nobody for a login, so whoever reaches its port can use the window: such a build
//! serves this computer only, and it opens nothing outside the folder that the command names.

use crate::agent::is_inside;
use crate::app::{Seen, Watch};
use crate::cli::Args;
use fasttagger_core::store;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// The variables that ask for the MCP server, and where.
pub const PORT: &str = "FASTTAGGER_WINDOW_MCP_PORT";
pub const HOST: &str = "FASTTAGGER_WINDOW_MCP_HOST";
/// The variable that makes each answer of the worker come so many milliseconds late, as from a slow
/// store (a network share), so that a test sees what an agent sees there.
pub const SLOW_ANSWERS: &str = "FASTTAGGER_UI_TEST_SLOW_ANSWERS_MS";

/// The watch that holds each answer of the worker back by the milliseconds of [`SLOW_ANSWERS`]; none
/// without the variable.
pub fn slow_answers(value: Option<&OsStr>) -> Result<Option<Watch>, String> {
    let Some(value) = value else {
        return Ok(None);
    };
    let late = value
        .to_str()
        .and_then(|text| text.parse::<u64>().ok())
        .filter(|ms| (1..=10_000).contains(ms))
        .ok_or_else(|| format!("{SLOW_ANSWERS} must be a number of milliseconds from 1 to 10000"))?;
    let late = Duration::from_millis(late);
    Ok(Some(Arc::new(move |seen| {
        if matches!(seen, Seen::Worker(_)) {
            std::thread::sleep(late);
        }
    })))
}

/// What a start may do.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Allowed {
    /// The folder that every folder must be in; none for an ordinary start without a server.
    pub photo_root: Option<PathBuf>,
    /// The port that the server has; none without one.
    pub port: Option<u16>,
}

/// Checks a start that has the MCP server's port or a photo root set, or no display. `port` and `host`
/// are the values of [`PORT`] and [`HOST`].
pub fn guard(args: &Args, port: Option<&OsStr>, host: Option<&OsStr>) -> Result<Allowed, String> {
    if port.is_none() && args.photo_root.is_none() && !args.headless {
        return Ok(Allowed::default());
    }
    let port = match port {
        None => None,
        Some(port) => {
            let number = port
                .to_str()
                .and_then(|text| text.parse::<u16>().ok())
                .filter(|n| *n != 0);
            Some(number.ok_or_else(|| format!("{PORT} must be a port number from 1 to 65535"))?)
        }
    };
    // One spelling only: a name could mean another address.
    if host.is_some_and(|host| host != "127.0.0.1") {
        return Err(format!(
            "{HOST} must be 127.0.0.1 or not be set: the MCP server has no login"
        ));
    }
    // A window that nobody sees is for disposable photos too.
    let named = args
        .photo_root
        .as_deref()
        .ok_or("the MCP server and --headless need --photo-root DIR, the folder of disposable photos")?;
    let data_dir = args
        .data_dir
        .as_deref()
        .ok_or("the MCP server, --headless and --photo-root need --data-dir DIR, inside --photo-root")?;
    let root = named
        .canonicalize()
        .ok()
        .filter(|root| root.is_dir())
        .ok_or_else(|| format!("--photo-root {} is not a folder", named.display()))?;
    // A root such as / or the user's own folder names no disposable photos.
    let own = store::default_data_dir().map_err(|e| e.message)?;
    if is_inside(&root, &own) {
        return Err(format!(
            "--photo-root {} holds the user's own FastTagger data, so its photos are not disposable",
            named.display()
        ));
    }
    // A data folder from elsewhere can hold staged edits and unfinished writes of real photos. A new
    // one holds none: outside the root, the start makes it. So disposable photos on a network share
    // can have their data on this computer, which FastTagger asks of a user's (SPEC.md §8.3, §14.1).
    if !is_inside(&root, data_dir) && !is_new_folder(data_dir) {
        return Err(format!(
            "{}, and it is not a new folder",
            outside("--data-dir", data_dir, &root)
        ));
    }
    if let Some(folder) = &args.folder
        && !is_inside(&root, folder)
    {
        return Err(outside("the folder", folder, &root));
    }
    Ok(Allowed {
        photo_root: Some(root),
        port,
    })
}

/// Nothing is at `path`, not even a link, and it is named plainly in a folder that exists.
fn is_new_folder(path: &Path) -> bool {
    use std::path::Component;
    let plain = path
        .components()
        .all(|part| !matches!(part, Component::ParentDir | Component::CurDir));
    plain && path.file_name().is_some() && path.symlink_metadata().is_err() && path.parent().is_some_and(Path::is_dir)
}

fn outside(what: &str, path: &Path, root: &Path) -> String {
    format!(
        "{what} {} is not inside --photo-root {}",
        path.display(),
        root.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Place {
        _dir: tempfile::TempDir,
        root: PathBuf,
        outside: PathBuf,
    }

    fn place() -> Place {
        let dir = tempfile::tempdir().unwrap();
        let (root, outside) = (dir.path().join("root"), dir.path().join("outside"));
        std::fs::create_dir_all(root.join("photos")).unwrap();
        std::fs::create_dir(&outside).unwrap();
        Place {
            _dir: dir,
            root,
            outside,
        }
    }

    fn args(place: &Place) -> Args {
        Args {
            photo_root: Some(place.root.clone()),
            data_dir: Some(place.root.join("state")),
            folder: Some(place.root.join("photos")),
            ..Args::default()
        }
    }

    fn port() -> Option<&'static OsStr> {
        Some(OsStr::new("8765"))
    }

    #[test]
    fn a_start_on_disposable_photos_is_allowed() {
        let place = place();
        let root = place.root.canonicalize().unwrap();
        let allowed = |port| {
            Ok(Allowed {
                photo_root: Some(root.clone()),
                port,
            })
        };
        assert_eq!(guard(&args(&place), port(), None), allowed(Some(8765)));
        let host = Some(OsStr::new("127.0.0.1"));
        assert_eq!(guard(&args(&place), port(), host), allowed(Some(8765)));
        // A root alone opens no port.
        assert_eq!(guard(&args(&place), None, None), allowed(None));
        // Without the port and without a root there is no server, and nothing to check.
        assert_eq!(guard(&Args::default(), None, None), Ok(Allowed::default()));
    }

    #[test]
    fn a_server_without_a_data_folder_or_a_photo_root_is_refused() {
        let place = place();
        let mut without = args(&place);
        without.data_dir = None;
        assert!(guard(&without, port(), None).unwrap_err().contains("--data-dir"));
        let mut without = args(&place);
        without.photo_root = None;
        assert!(guard(&without, port(), None).unwrap_err().contains("--photo-root"));
        // Nor is a window that nobody sees opened on the user's own data.
        let unseen = Args {
            headless: true,
            ..Args::default()
        };
        assert!(guard(&unseen, None, None).unwrap_err().contains("--photo-root"));
        let mut missing = args(&place);
        missing.photo_root = Some(place.root.join("missing"));
        assert!(guard(&missing, port(), None).unwrap_err().contains("is not a folder"));
    }

    #[test]
    fn only_the_loopback_address_and_a_real_port_are_served() {
        let place = place();
        for host in ["0.0.0.0", "::", "192.0.2.5", "example.org", "localhost", "::1", ""] {
            let refused = guard(&args(&place), port(), Some(OsStr::new(host)));
            assert!(refused.unwrap_err().contains(HOST), "{host:?}");
        }
        for bad in ["", "0", "65536", "http"] {
            let refused = guard(&args(&place), Some(OsStr::new(bad)), None);
            assert!(refused.unwrap_err().contains(PORT), "{bad:?}");
        }
    }

    #[test]
    fn slow_answers_are_milliseconds_of_the_worker() {
        assert!(slow_answers(None).unwrap().is_none());
        for bad in ["", "0", "-5", "10001", "fast", "1.5"] {
            let refused = slow_answers(Some(OsStr::new(bad)));
            assert!(refused.err().unwrap().contains(SLOW_ANSWERS), "{bad:?}");
        }
        let watch = slow_answers(Some(OsStr::new("30"))).unwrap().unwrap();
        let started = std::time::Instant::now();
        watch(Seen::Worker(&crate::worker::Evt::KeywordsCollected));
        assert!(started.elapsed() >= Duration::from_millis(30));
    }

    #[test]
    fn a_folder_or_a_data_folder_outside_the_root_is_refused() {
        let place = place();
        for folder in [
            place.outside.clone(),
            place.outside.join("new"),
            place.root.join("photos/../../outside"),
            place.root.join("new/../../outside"),
            // A name that only starts with the root's name is another folder.
            place.root.with_file_name("root2"),
        ] {
            let mut wrong = args(&place);
            wrong.folder = Some(folder.clone());
            let refused = guard(&wrong, port(), None);
            assert!(refused.unwrap_err().contains("is not inside"), "{}", folder.display());
            if is_new_folder(&folder) {
                // A new data folder is allowed: a_new_data_folder_outside_the_root_is_allowed.
                continue;
            }
            let mut wrong = args(&place);
            wrong.data_dir = Some(folder.clone());
            let refused = guard(&wrong, port(), None);
            assert!(refused.unwrap_err().contains("--data-dir"), "{}", folder.display());
        }
        // Without the port, a root that is named still holds.
        let mut wrong = args(&place);
        wrong.folder = Some(place.outside.clone());
        assert!(guard(&wrong, None, None).is_err());
    }

    /// Photos on a network share keep their data on this computer: a data folder outside the
    /// root holds no staged edits of other photos when the start makes it. One that is there already
    /// may hold them, empty or not, and so may one named with `..` or in a folder that is not there.
    #[test]
    fn a_new_data_folder_outside_the_root_is_allowed() {
        let place = place();
        let root = place.root.canonicalize().unwrap();
        let mut new = args(&place);
        new.data_dir = Some(place.outside.join("state"));
        let allowed = Allowed {
            photo_root: Some(root),
            port: Some(8765),
        };
        assert_eq!(guard(&new, port(), None), Ok(allowed));
        std::fs::write(place.outside.join("file"), b"").unwrap();
        for wrong in [
            place.outside.clone(),
            place.outside.join("file"),
            place.outside.join("gone/state"),
            place.outside.join("../outside/state"),
        ] {
            let mut named = args(&place);
            named.data_dir = Some(wrong.clone());
            let refused = guard(&named, port(), None).unwrap_err();
            assert!(refused.contains("not a new folder"), "{}: {refused}", wrong.display());
        }
    }

    #[test]
    fn a_root_that_holds_the_users_own_data_is_refused() {
        let place = place();
        let own = store::default_data_dir().unwrap();
        let mut wide = args(&place);
        wide.photo_root = own.ancestors().last().map(Path::to_path_buf);
        assert!(guard(&wide, port(), None).unwrap_err().contains("not disposable"));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_root_is_followed() {
        let place = place();
        std::os::unix::fs::symlink(&place.outside, place.root.join("link")).unwrap();
        std::os::unix::fs::symlink(place.outside.join("gone"), place.root.join("broken")).unwrap();
        for name in ["link", "broken", "broken/new"] {
            let mut wrong = args(&place);
            wrong.data_dir = Some(place.root.join(name));
            assert!(guard(&wrong, port(), None).is_err(), "{name}");
        }
        // A new folder through a link is made outside, and holds nothing.
        let mut new = args(&place);
        new.data_dir = Some(place.root.join("link/new"));
        assert!(guard(&new, port(), None).is_ok());
    }
}
