//! What is left of an end of FastTagger that was not the closing of its window (SPEC.md §14.3): the
//! application as a process of its own, at a display that goes away, and the panics of a thread. That a
//! window which is killed keeps its pending changes is in window_mcp.rs, which can stage some.

use fasttagger::ends::{self, Running};

/// The panic hook is one for the process: no other test runs in it beside this one that panics.
#[test]
fn a_panic_leaves_its_place_and_nothing_of_its_words() {
    let place = tempfile::tempdir().unwrap();
    let (running, _) = Running::begin(place.path());
    running.watch_panics();
    let thread = std::thread::Builder::new().name("thread-of-a-test".to_string());
    let panicking = thread
        .spawn(|| std::panic::panic_any("holiday.jpg has the keyword secret".to_string()))
        .unwrap();
    assert!(panicking.join().is_err());
    let lines = ends::lines(place.path());
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].contains("panic in the thread thread-of-a-test at ") && lines[0].contains("ends.rs:"),
        "{lines:?}"
    );
    assert!(
        !lines[0].contains("holiday") && !lines[0].contains("secret"),
        "{lines:?}"
    );
    running.closed();
}

#[cfg(target_os = "linux")]
mod at_a_display {
    use fasttagger::ends;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    const WAIT: Duration = Duration::from_secs(60);

    /// Starts the window at a display of ours. Its exit status, and what it said.
    fn start(data: &Path, display: &TcpListener, serve: impl Fn(TcpStream)) -> (Option<i32>, String) {
        display.set_nonblocking(true).unwrap();
        // A display has its number, and the port is 6000 more.
        let number = display.local_addr().unwrap().port() - 6000;
        let mut child = Command::new(env!("CARGO_BIN_EXE_fasttagger"))
            .arg("--data-dir")
            .arg(data)
            .env("DISPLAY", format!("127.0.0.1:{number}"))
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("WAYLAND_SOCKET")
            .env_remove("XAUTHORITY")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + WAIT;
        let status = loop {
            if let Ok((client, _)) = display.accept() {
                client.set_nonblocking(false).unwrap();
                client.set_read_timeout(Some(WAIT)).unwrap();
                serve(client);
            }
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() > deadline {
                child.kill().unwrap();
                unreachable!("the window runs on without its display");
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let mut said = String::new();
        child.stderr.take().unwrap().read_to_string(&mut said).unwrap();
        (status.code(), said)
    }

    /// The answer of an X server to a new client: one screen with one way to show colours. Then it goes
    /// away. Xlib ends the process for it, and nothing of ours runs after that.
    fn answers_and_goes_away(mut client: TcpStream) {
        let mut hello = [0; 12];
        client.read_exact(&mut hello).unwrap();
        let long = |n: u32| n.to_le_bytes();
        let short = |n: u16| n.to_le_bytes();
        let mut body = Vec::new();
        // Release, the IDs that the client may use, the motion buffer.
        for n in [1, 0x40_0000, 0x1f_ffff, 256] {
            body.extend(long(n));
        }
        // The length of the vendor, the longest request, one screen, one format, the byte orders, the keys.
        body.extend(short(4));
        body.extend(short(65_535));
        body.extend([1, 1, 0, 0, 32, 32, 8, 255, 0, 0, 0, 0]);
        body.extend(b"test");
        body.extend([24, 32, 32, 0, 0, 0, 0, 0]);
        // The screen: its root window, colour map, white, black and events, its size, its visual.
        for n in [1, 2, 0xff_ffff, 0, 0] {
            body.extend(long(n));
        }
        for n in [100, 100, 10, 10, 1, 1] {
            body.extend(short(n));
        }
        body.extend(long(3));
        body.extend([0, 0, 24, 1]);
        // Its depth, with that visual.
        body.extend([24, 0, 1, 0, 0, 0, 0, 0]);
        body.extend(long(3));
        body.extend([4, 8, 0, 1]);
        for n in [0xff_0000, 0xff00, 0xff, 0] {
            body.extend(long(n));
        }
        let mut answer = vec![1, 0, 11, 0, 0, 0];
        answer.extend(short(u16::try_from(body.len() / 4).unwrap()));
        answer.extend(body);
        let _ = client.write_all(&answer);
    }

    /// An X server that resets drops the client that has just connected. The window said it on
    /// the standard error stream, which nobody read.
    #[test]
    fn a_display_that_drops_the_window_at_its_start_leaves_a_line() {
        let place = tempfile::tempdir().unwrap();
        let data = place.path().join("data");
        let display = TcpListener::bind("127.0.0.1:0").unwrap();
        let (status, said) = start(&data, &display, drop);
        assert_eq!(status, Some(1), "{said}");
        assert!(said.contains("The window could not be opened"), "{said}");
        let lines = ends::lines(&data);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains("The window could not be opened"), "{lines:?}");
        assert!(!lines[0].contains("OpenGL"), "{lines:?}");
    }

    #[test]
    fn a_display_that_is_lost_is_written_down_by_the_next_start() {
        let place = tempfile::tempdir().unwrap();
        let display = TcpListener::bind("127.0.0.1:0").unwrap();
        let (status, said) = start(place.path(), &display, answers_and_goes_away);
        assert_ne!(status, Some(0), "{said}");
        assert!(!said.is_empty(), "an end without a word");
        // Not ours to write: Xlib ended the process. Where Xlib is not installed, it is ours.
        let by_xlib = ends::lines(place.path()).is_empty();
        println!("ended by Xlib: {by_xlib}; {said}");
        let (_, next) = start(place.path(), &display, drop);
        let lines = ends::lines(place.path());
        assert_eq!(lines.len(), 2, "each of the two starts: {lines:?}");
        if by_xlib {
            assert!(lines[0].contains("ended without being closed"), "{lines:?}");
            assert!(next.contains("ended without being closed"), "{next}");
        }
        assert!(lines[1].contains("The window could not be opened"), "{lines:?}");
    }
}
