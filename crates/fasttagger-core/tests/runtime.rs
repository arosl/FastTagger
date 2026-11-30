//! The oracle itself (SPEC.md §10.11): its runtime and its ExifTool supervisor, against the real
//! pinned runtime and against stand-in programs that break the protocol on purpose. What needs the
//! runtime reports `NOT_RUN` where it is not.

mod common;

use common::oracle::exiftool::{
    check_arg, find_line, has_copy_number_code, parse_key, parse_read, split_status, value_of,
};
use common::oracle::runtime::{self, RuntimeLayout};
use common::oracle::{ErrorKind, Lane, Limits, Priority, Supervisor};
use fasttagger_core::commit::{MetadataBackend, PrepareRequest};
use fasttagger_core::model::MetadataValue;
use fasttagger_core::plan::Footprint;
use std::path::Path;
use std::time::Duration;

fn args(list: &[&str]) -> Vec<String> {
    list.iter().map(|a| a.to_string()).collect()
}

/// The pinned runtime of this machine, if it is there.
fn installed() -> Option<RuntimeLayout> {
    let dir = runtime::dev_dir().expect("the place of the runtime is known");
    if dir.is_dir() {
        return Some(RuntimeLayout::at(&dir).expect("the pinned runtime is complete"));
    }
    common::report("ORACLE NOT_RUN: a test of the oracle itself: the oracle runtime is not on this machine");
    None
}

fn supervisor() -> Option<Supervisor> {
    Some(Supervisor::start(&installed()?, &Limits::default()).expect("the supervisor starts"))
}

// ---------------------------------------------------------------------------------------------
// The parts that need no runtime

#[test]
fn every_platform_of_the_manifest_is_pinned_completely() {
    for platform in ["linux-x86_64", "macos-arm64", "windows-x64"] {
        let pin = runtime::pin_for(platform).unwrap();
        assert_eq!(pin.tree_sha256.len(), 64, "{platform}");
        assert!(!pin.artifacts.is_empty(), "{platform}");
        for artifact in &pin.artifacts {
            assert_eq!(artifact.sha256.len(), 64, "{platform} {}", artifact.file);
            assert!(artifact.size > 0);
            assert!(
                artifact.urls.iter().all(|u| u.starts_with("https://")),
                "{platform} {}",
                artifact.file
            );
        }
    }
    assert!(runtime::pin_for("plan9-mips").is_err());
}

#[test]
fn a_relative_runtime_directory_is_refused() {
    let e = RuntimeLayout::at(Path::new("runtime")).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Runtime);
}

#[test]
fn architecture_is_read_from_executable_headers() {
    let dir = tempfile::tempdir().unwrap();
    let mut elf = vec![0u8; 64];
    elf[..4].copy_from_slice(b"\x7fELF");
    elf[18..20].copy_from_slice(&62u16.to_le_bytes());
    let path = dir.path().join("elf");
    std::fs::write(&path, &elf).unwrap();
    assert_eq!(runtime::executable_arch(&path).unwrap(), "x86_64");

    let mut macho = vec![0u8; 32];
    macho[..4].copy_from_slice(&0xfeed_facfu32.to_le_bytes());
    macho[4..8].copy_from_slice(&0x0100_000cu32.to_le_bytes());
    std::fs::write(&path, &macho).unwrap();
    assert_eq!(runtime::executable_arch(&path).unwrap(), "arm64");

    let mut pe = vec![0u8; 256];
    pe[..2].copy_from_slice(b"MZ");
    pe[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
    pe[0x80..0x84].copy_from_slice(b"PE\0\0");
    pe[0x84..0x86].copy_from_slice(&0x8664u16.to_le_bytes());
    std::fs::write(&path, &pe).unwrap();
    assert_eq!(runtime::executable_arch(&path).unwrap(), "x86_64");

    std::fs::write(&path, b"#!/bin/sh\n").unwrap();
    assert!(runtime::executable_arch(&path).is_err());
}

#[test]
fn keys_of_a_physical_read_are_split_into_place_and_name() {
    let key = |k| parse_key(k).map(|(f, g, c, p, n)| format!("{f}|{g}|{c}|{p}|{n}"));
    assert_eq!(
        key("XMP:XMP-dc:JPEG-APP1-XMP:Subject").as_deref(),
        Some("XMP|XMP-dc|0|JPEG-APP1-XMP|Subject")
    );
    assert_eq!(
        key("IPTC:JPEG-APP13-Photoshop-IPTC:Keywords").as_deref(),
        Some("IPTC|IPTC|0|JPEG-APP13-Photoshop-IPTC|Keywords")
    );
    assert_eq!(
        key("IPTC:Copy1:JPEG-APP13-Photoshop-IPTC:City").as_deref(),
        Some("IPTC|IPTC|1|JPEG-APP13-Photoshop-IPTC|City")
    );
    assert_eq!(
        key("EXIF:IFD0:Copy2:JPEG-APP1-IFD0:XResolution").as_deref(),
        Some("EXIF|IFD0|2|JPEG-APP1-IFD0|XResolution")
    );
    assert_eq!(
        key("File:System:FileName").as_deref(),
        Some("File|System|0|System|FileName")
    );
    assert_eq!(key("File:JPEG:FileType").as_deref(), Some("File|File|0|JPEG|FileType"));
    assert_eq!(
        key("File:JPEG-APP13-Photoshop-IPTC:CurrentIPTCDigest").as_deref(),
        Some("File|File|0|JPEG-APP13-Photoshop-IPTC|CurrentIPTCDigest")
    );
    assert_eq!(
        key("Photoshop:JPEG-APP13-Photoshop:IPTCDigest").as_deref(),
        Some("Photoshop|Photoshop|0|JPEG-APP13-Photoshop|IPTCDigest")
    );
    assert_eq!(key("ExifTool:Warning").as_deref(), Some("ExifTool|ExifTool|0||Warning"));
    assert_eq!(
        key("Composite:ImageSize").as_deref(),
        Some("Composite|Composite|0||ImageSize")
    );
    assert_eq!(key("SourceFile"), None);
}

#[test]
fn values_keep_their_shape() {
    let read = |json: &str| value_of(&serde_json::from_str(json).unwrap());
    assert_eq!(read(r#""2024""#), MetadataValue::Scalar("2024".into()));
    assert_eq!(
        read(r#"["a","true"]"#),
        MetadataValue::OrderedList(vec!["a".into(), "true".into()])
    );
    assert_eq!(read(r#"[]"#), MetadataValue::OrderedList(vec![]));
    assert_eq!(
        read(r#"[{"City":"Oslo"}]"#),
        MetadataValue::Structured(r#"[{"City":"Oslo"}]"#.into())
    );
    assert_eq!(
        read(r#""(Binary data 4321 bytes, use -b option to extract)""#),
        MetadataValue::Unsupported("binary data, 4321 bytes".into())
    );
    assert_eq!(
        read(r#""(Binary data of mine)""#),
        MetadataValue::Scalar("(Binary data of mine)".into())
    );
}

#[test]
fn a_read_answer_must_be_one_file() {
    assert!(parse_read(b"[{\"SourceFile\":\"/a.jpg\",\"XMP:XMP-dc:JPEG-APP1-XMP:Subject\":[\"a\"]}]").is_ok());
    for bad in [&b"not json"[..], b"{}", b"[]", b"[{},{}]", b"[1]"] {
        assert_eq!(parse_read(bad).unwrap_err().kind, ErrorKind::Protocol);
    }
}

#[test]
fn arguments_that_the_argument_stream_would_change_are_refused() {
    for bad in [
        "",
        "a\nb",
        "a\rb",
        "a\0b",
        "#comment",
        " leading",
        "\tleading",
        "-execute\n-all=",
    ] {
        let e = check_arg(bad).unwrap_err();
        assert_eq!(e.kind, ErrorKind::InvalidInput, "{bad:?}");
    }
    for good in [
        "-ver",
        "/photos/a b.jpg",
        "-XMP-dc:Subject<=/tmp/v1",
        "/photos/#1.jpg",
        "trailing ",
    ] {
        check_arg(good).unwrap();
    }
}

#[test]
fn copy_number_codes_in_a_folder_name_are_found() {
    for bad in ["/p/50%cotton", "/p/a%-cb", "/p/x%3Cy", "/p/%.2c", "/p/a%lc"] {
        assert!(has_copy_number_code(bad), "{bad}");
    }
    for good in [
        "/p/100% done",
        "/p/a%db",
        "/p/%f%e",
        "/p/50%",
        "/p/plain",
        "/p/a%%b",
        "/p/a%x c",
    ] {
        assert!(!has_copy_number_code(good), "{good}");
    }
}

#[test]
fn the_ready_marker_must_be_a_whole_line() {
    assert_eq!(find_line(b"{ready5}\n", "{ready5}"), Some((0, 9)));
    assert_eq!(find_line(b"abc\n{ready5}\r\n", "{ready5}"), Some((4, 14)));
    // Text after the marker is reported by position, so the caller can refuse it.
    assert_eq!(find_line(b"abc\n{ready5}\nlate\n", "{ready5}"), Some((4, 13)));
    assert_eq!(find_line(b"abc{ready5}\n", "{ready5}"), None);
    assert_eq!(find_line(b"abc\n{ready5}", "{ready5}"), None);
    assert_eq!(find_line(b"abc\n{ready55}\n", "{ready5}"), None);
    assert_eq!(find_line(b"x{ready5}\n{ready5}\n", "{ready5}"), Some((10, 19)));
}

#[test]
fn the_status_marker_is_found_only_at_the_end() {
    let mark = "{ft-out 42 status=";
    assert_eq!(split_status(b"{ft-out 42 status=0}\n", mark), Some((0, 0)));
    assert_eq!(split_status(b"payload{ft-out 42 status=1}\r\n", mark), Some((7, 1)));
    // A payload that imitates the marker of another command is payload.
    assert_eq!(
        split_status(b"{ft-out 7 status=0}\n{ft-out 42 status=2}\n", mark),
        Some((20, 2))
    );
    assert_eq!(split_status(b"{ft-out 42 status=x}\n", mark), None);
    assert_eq!(split_status(b"{ft-out 42 status=0}\nmore\n", mark), None);
    assert_eq!(split_status(b"{ft-out 42 status=}\n", mark), None);
}

// ---------------------------------------------------------------------------------------------
// With the runtime

/// What the oracle's argument handling cannot do safely, its backend refuses: a folder name that
/// ExifTool's file name format would rewrite, and one with a line break.
#[test]
fn the_backend_refuses_a_folder_that_its_arguments_would_change() {
    let Some(oracle) = common::oracle_for("a folder that its arguments would change") else {
        return;
    };
    let mut names = vec!["50%cotton", "%2-.3c"];
    if cfg!(unix) {
        names.push("two\nlines");
    }
    for name in names {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join(name);
        std::fs::create_dir_all(folder.join("staging")).unwrap();
        let photo = folder.join("a.jpg");
        std::fs::write(&photo, fasttagger_core::synth::jpeg(&Default::default()).unwrap()).unwrap();
        let request = PrepareRequest {
            source: &photo,
            source_sha256: "",
            source_bytes: None,
            staging: "staging",
            output_name: "out.jpg",
            footprint: &Footprint::nothing(),
        };
        let e = oracle.prepare(&request).unwrap_err();
        assert_eq!(e.kind, fasttagger_core::ErrorKind::InvalidInput, "{name:?}: {e}");
        assert!(!request.output().exists(), "{name:?}");
    }
}

#[test]
fn the_development_runtime_is_exactly_the_pinned_one() {
    let Some(layout) = installed() else { return };
    let report = runtime::verify_tree(&layout.root, true).unwrap();
    assert!(report.is_ok(), "{:?}", report.problems);
    assert_eq!(report.found_tree_sha256, runtime::pin().unwrap().tree_sha256);
    assert!(report.files > 500 && report.bytes > 10_000_000, "{report:?}");
    assert_eq!(runtime::check_launcher(&layout), Vec::<String>::new());
}

#[test]
fn a_changed_added_or_missing_runtime_file_is_found() {
    let Some(layout) = installed() else { return };
    let dir = tempfile::tempdir().unwrap();
    let copy = dir.path().join("runtime");
    copy_tree(&layout.root, &copy);
    assert!(runtime::verify_tree(&copy, true).unwrap().is_ok());

    // Changed: one byte appended to the fixed configuration.
    let config = copy.join("exiftool.config");
    let mut bytes = std::fs::read(&config).unwrap();
    bytes.push(b'\n');
    std::fs::write(&config, &bytes).unwrap();
    let report = runtime::verify_tree(&copy, true).unwrap();
    assert_eq!(report.problems, ["changed: exiftool.config"]);
    // The quick check does not hash, so it cannot see a changed byte; the deep check must.
    assert!(runtime::verify_tree(&copy, false).unwrap().is_ok());
    bytes.pop();
    std::fs::write(&config, &bytes).unwrap();

    // Added.
    std::fs::write(copy.join("exiftool").join("extra.pm"), b"1;").unwrap();
    let report = runtime::verify_tree(&copy, false).unwrap();
    assert_eq!(report.problems, ["not part of the pinned runtime: exiftool/extra.pm"]);
    std::fs::remove_file(copy.join("exiftool").join("extra.pm")).unwrap();

    // Missing. (ExifTool's package for Windows names its notes differently.)
    let notes = if cfg!(windows) { "README.txt" } else { "README" };
    std::fs::remove_file(copy.join("exiftool").join(notes)).unwrap();
    let report = runtime::verify_tree(&copy, false).unwrap();
    assert_eq!(report.problems, [format!("missing: exiftool/{notes}")]);

    // A file list that is not the pinned one is refused before any file is looked at.
    std::fs::write(copy.join("runtime-files.sha256"), b"").unwrap();
    let report = runtime::verify_tree(&copy, true).unwrap();
    assert_eq!(report.problems, ["the file list of the runtime is not the pinned one"]);
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        let kind = entry.file_type().unwrap();
        if kind.is_dir() {
            copy_tree(&entry.path(), &target);
        } else if kind.is_symlink() {
            #[cfg(unix)]
            std::os::unix::fs::symlink(std::fs::read_link(entry.path()).unwrap(), &target).unwrap();
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
}

#[test]
fn the_runtime_runs_from_another_location() {
    // Relocation: the same files, copied elsewhere, start and report the pinned version. Every
    // development machine has its runtime below the folder of its user, whose name need not be in
    // any one code page.
    let Some(layout) = installed() else { return };
    let dir = tempfile::tempdir().unwrap();
    let moved = dir
        .path()
        .join("a folder with spaces, \u{fc}ml\u{e4}uts and \u{5199}\u{771f}")
        .join("runtime");
    copy_tree(&layout.root, &moved);
    let moved_layout = RuntimeLayout::at(&moved).unwrap();
    let supervisor = Supervisor::start(&moved_layout, &Limits::default()).unwrap();
    assert_eq!(supervisor.version().unwrap(), runtime::pin().unwrap().exiftool.version);
    // More than its version: it reads a picture next to it, by a name of the same kind.
    let photo = moved.with_file_name("\u{5199}\u{771f} \u{fc}.jpg");
    std::fs::write(&photo, fasttagger_core::synth::jpeg(&Default::default()).unwrap()).unwrap();
    let read = supervisor
        .run(
            Lane::Read,
            Priority::Interactive,
            args(&["-j", "-FileType", photo.to_str().unwrap()]),
        )
        .unwrap();
    assert_eq!((read.status, read.stderr.as_str()), (0, ""));
    assert!(String::from_utf8_lossy(&read.stdout).contains("JPEG"), "{read:?}");
}

#[test]
fn exiftool_starts_once_per_lane_and_reports_the_pinned_version() {
    let Some(supervisor) = supervisor() else { return };
    let pinned = runtime::pin().unwrap().exiftool.version;
    assert_eq!(supervisor.version().unwrap(), pinned);
    assert_eq!(supervisor.version().unwrap(), pinned);
    let prepare = supervisor
        .run(Lane::Prepare, Priority::Verification, args(&["-ver"]))
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&prepare.stdout).trim(), pinned);
    let stats = supervisor.stats();
    assert_eq!((stats.read.starts, stats.read.kills, stats.read.commands), (1, 0, 2));
    assert_eq!(
        (stats.prepare.starts, stats.prepare.kills, stats.prepare.commands),
        (1, 0, 1)
    );
    assert_ne!(stats.read.pid, stats.prepare.pid);
}

#[test]
fn a_failed_command_is_an_answer_not_a_broken_conversation() {
    let Some(supervisor) = supervisor() else { return };
    let response = supervisor
        .run(
            Lane::Read,
            Priority::Interactive,
            args(&["-j", "/nonexistent/fasttagger/missing.jpg"]),
        )
        .unwrap();
    assert_eq!(response.status, 1);
    assert!(response.stderr.contains("File not found"), "{}", response.stderr);
    assert!(response.stdout.is_empty());
    // The same process answers the next command.
    supervisor.version().unwrap();
    assert_eq!(supervisor.stats().read.starts, 1);
}

#[test]
fn an_argument_with_a_line_break_never_reaches_exiftool() {
    let Some(supervisor) = supervisor() else { return };
    let e = supervisor
        .run(
            Lane::Read,
            Priority::Interactive,
            args(&["-j", "/photos/a.jpg\n-execute\n-ver"]),
        )
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::InvalidInput);
    // Nothing was started for it.
    assert_eq!(supervisor.stats().read.starts, 0);
}

#[test]
fn the_killed_process_is_replaced_and_reads_are_retried() {
    let Some(supervisor) = supervisor() else { return };
    supervisor.version().unwrap();
    let pid = supervisor.stats().read.pid.unwrap();
    // The read process dies behind the supervisor's back (as after a crash of ExifTool).
    common::kill_process(pid);
    // A killed child stays in the process table until its parent takes notice; the supervisor
    // does that when it next touches the lane. Until then the end has at least been delivered.
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(supervisor.version().unwrap(), runtime::pin().unwrap().exiftool.version);
    let stats = supervisor.stats();
    assert_eq!((stats.read.starts, stats.read.kills), (2, 1));
    assert_ne!(stats.read.pid, Some(pid));
}

/// A stand-in for ExifTool: a Perl script that speaks the framing protocol, answers the version
/// check of a new process, and then runs `behaviour` for every later command. It is run by the
/// Perl of the pinned runtime, which is there on every platform. In `behaviour`, `$n` is the
/// command number, `$begin` the begin marker, `$om`/`$em` the status markers, `$last` the last
/// argument that is not an option, and `ok($payload)` gives a well-formed answer.
fn stub(perl: &RuntimeLayout, dir: &Path, version: &str, behaviour: &str) -> RuntimeLayout {
    let text = r#"use strict;
use warnings;
# Bytes as they are: no translation of line ends on any platform.
binmode(STDIN); binmode(STDOUT); binmode(STDERR);
select(STDERR); $| = 1; select(STDOUT); $| = 1;
open(my $pid_file, '>', 'pid') or die "pid: $!";
print $pid_file "$$\n";
close($pid_file);
my ($count, $next, $begin, $om, $em, $n, $last) = (0, '', '', '', '', '', '');
sub ok {
    my ($payload) = @_;
    print STDERR "$begin\n";
    print STDOUT "$begin\n$payload$om\n{ready$n}\n";
    print STDERR "$em\n";
}
while (my $line = <STDIN>) {
    $line =~ s/\r?\n\z//;
    if ($next eq 'begin') { $begin = $line; $next = ''; next; }
    if ($next eq 'out') { ($om = $line) =~ s/\$\{status\}\}\z/0}/; $next = ''; next; }
    if ($next eq 'err') { ($em = $line) =~ s/\$\{status\}\}\z/0}/; $next = ''; next; }
    if ($next eq 'skip') { $next = ''; next; }
    if ($line eq '-echo') { $next = 'begin'; }
    elsif ($line eq '-echo2') { $next = 'skip'; }
    elsif ($line eq '-echo3') { $next = 'out'; }
    elsif ($line eq '-echo4') { $next = 'err'; }
    elsif ($line =~ /\A-execute(.*)\z/) {
        $n = $1;
        $count++;
        if ($count == 1) { ok("@VERSION@\n"); } else { @BEHAVIOUR@ }
    }
    elsif ($line !~ /\A-/) { $last = $line; }
}
"#
    .replace("@VERSION@", version)
    .replace("@BEHAVIOUR@", behaviour);
    let script = dir.join("stub.pl");
    std::fs::write(&script, text).unwrap();
    let config = dir.join("config");
    std::fs::write(&config, "1;\n").unwrap();
    RuntimeLayout {
        root: dir.to_path_buf(),
        launcher: perl.launcher.clone(),
        script: Some(script),
        config,
        exiftool_version: "13.64".to_string(),
    }
}

/// A pause inside the stand-in, in seconds.
fn pause(seconds: &str) -> String {
    format!("select(undef, undef, undef, {seconds});")
}

fn fast_limits() -> Limits {
    Limits {
        read_timeout: Duration::from_millis(1500),
        prepare_timeout: Duration::from_millis(1500),
        ..Limits::default()
    }
}

fn stub_pid(dir: &Path) -> u32 {
    std::fs::read_to_string(dir.join("pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

#[test]
fn a_well_behaved_stand_in_is_understood() {
    let Some(perl) = installed() else { return };
    // The stand-in itself must be right, or the failure tests below would prove nothing.
    let dir = tempfile::tempdir().unwrap();
    let layout = stub(&perl, dir.path(), "13.64", r#"ok("payload line\n");"#);
    let supervisor = Supervisor::start(&layout, &fast_limits()).unwrap();
    let response = supervisor
        .run(Lane::Read, Priority::Interactive, args(&["-j", "/x.jpg"]))
        .unwrap();
    assert_eq!(response.stdout, b"payload line\n");
    assert_eq!((response.stderr.as_str(), response.status), ("", 0));
    assert_eq!(supervisor.stats().read.kills, 0);
}

#[test]
fn a_runtime_that_reports_another_version_is_refused() {
    let Some(perl) = installed() else { return };
    let dir = tempfile::tempdir().unwrap();
    let layout = stub(&perl, dir.path(), "12.00", "ok('');");
    let supervisor = Supervisor::start(&layout, &fast_limits()).unwrap();
    let e = supervisor
        .run(Lane::Read, Priority::Interactive, args(&["-ver"]))
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::Runtime);
    assert!(
        e.message.contains("12.00") && e.message.contains("13.64"),
        "{}",
        e.message
    );
}

#[test]
fn end_of_file_in_the_middle_of_a_command_is_a_protocol_failure() {
    let Some(perl) = installed() else { return };
    let dir = tempfile::tempdir().unwrap();
    let layout = stub(&perl, dir.path(), "13.64", "exit 0;");
    let supervisor = Supervisor::start(&layout, &fast_limits()).unwrap();
    // A read is tried once more on a new process, which ends the same way.
    let e = supervisor
        .run(Lane::Read, Priority::Interactive, args(&["-j", "/x.jpg"]))
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::Protocol);
    let stats = supervisor.stats();
    assert_eq!((stats.read.starts, stats.read.kills, stats.read.failures), (2, 2, 1));
    // A preparation is never repeated by the supervisor.
    let e = supervisor
        .run(
            Lane::Prepare,
            Priority::Verification,
            args(&["-o", "/out.jpg", "/x.jpg"]),
        )
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::Protocol);
    let stats = supervisor.stats();
    assert_eq!((stats.prepare.starts, stats.prepare.kills), (1, 1));
}

#[test]
fn a_command_without_an_answer_times_out_and_its_process_is_gone() {
    let Some(perl) = installed() else { return };
    let dir = tempfile::tempdir().unwrap();
    let layout = stub(&perl, dir.path(), "13.64", r#"print "no markers here\n";"#);
    let supervisor = Supervisor::start(&layout, &fast_limits()).unwrap();
    let e = supervisor
        .run(
            Lane::Prepare,
            Priority::Verification,
            args(&["-o", "/out.jpg", "/x.jpg"]),
        )
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::Timeout);
    // The supervisor confirmed the end of the process before it returned (SPEC.md §10.11).
    let pid = stub_pid(dir.path());
    assert!(!common::process_is_there(pid), "the timed-out process {pid} still runs");
    assert_eq!(supervisor.stats().prepare.kills, 1);
}

#[test]
fn a_ready_marker_without_a_status_marker_is_malformed() {
    let Some(perl) = installed() else { return };
    let dir = tempfile::tempdir().unwrap();
    let layout = stub(&perl, dir.path(), "13.64", r#"print "$begin\npayload\n{ready$n}\n";"#);
    let supervisor = Supervisor::start(&layout, &fast_limits()).unwrap();
    let e = supervisor
        .run(
            Lane::Prepare,
            Priority::Verification,
            args(&["-o", "/out.jpg", "/x.jpg"]),
        )
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::Protocol);
    assert!(e.message.contains("no status marker"), "{}", e.message);
}

#[test]
fn status_markers_that_disagree_are_malformed() {
    let Some(perl) = installed() else { return };
    let dir = tempfile::tempdir().unwrap();
    // The status on standard error is 1 where the one on standard output is 0.
    let behaviour = r#"print STDERR "$begin\n";
        print "$begin\n$om\n{ready$n}\n";
        (my $other = $em) =~ s/0\}\z/1}/;
        print STDERR "$other\n";"#;
    let layout = stub(&perl, dir.path(), "13.64", behaviour);
    let supervisor = Supervisor::start(&layout, &fast_limits()).unwrap();
    let e = supervisor
        .run(
            Lane::Prepare,
            Priority::Verification,
            args(&["-o", "/out.jpg", "/x.jpg"]),
        )
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::Protocol);
    assert!(e.message.contains("disagree"), "{}", e.message);
}

#[test]
fn output_beyond_the_limit_is_refused() {
    let Some(perl) = installed() else { return };
    let dir = tempfile::tempdir().unwrap();
    let behaviour = r#"print "$begin\n";
        print "0123456789012345678901234567890123456789012345678901234567890123\n" for 1 .. 4000;
        ok('');"#;
    let layout = stub(&perl, dir.path(), "13.64", behaviour);
    let limits = Limits {
        max_stdout_bytes: 64 << 10,
        read_timeout: Duration::from_secs(20),
        ..Limits::default()
    };
    let supervisor = Supervisor::start(&layout, &limits).unwrap();
    let e = supervisor
        .run(
            Lane::Prepare,
            Priority::Verification,
            args(&["-o", "/out.jpg", "/x.jpg"]),
        )
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::Protocol);
    assert!(e.message.contains("larger than the limit"), "{}", e.message);
}

#[test]
fn payload_that_looks_like_protocol_markers_stays_payload() {
    let Some(perl) = installed() else { return };
    let dir = tempfile::tempdir().unwrap();
    let behaviour = r#"ok("{ready1}\n{ft-out 1 status=7}\n{ready}\n{ft-begin 1}\n");"#;
    let layout = stub(&perl, dir.path(), "13.64", behaviour);
    let supervisor = Supervisor::start(&layout, &fast_limits()).unwrap();
    let response = supervisor
        .run(Lane::Read, Priority::Interactive, args(&["-j", "/x.jpg"]))
        .unwrap();
    assert_eq!(
        response.stdout,
        b"{ready1}\n{ft-out 1 status=7}\n{ready}\n{ft-begin 1}\n"
    );
    assert_eq!(response.status, 0);
    assert_eq!(supervisor.stats().read.kills, 0);
}

#[test]
fn output_after_an_answer_is_never_taken_for_the_next_answer() {
    let Some(perl) = installed() else { return };
    // Every answer is followed, a moment later, by output that belongs to no command.
    let dir = tempfile::tempdir().unwrap();
    let behaviour = format!(r#"ok("answer\n"); {} print "late output\n";"#, pause("0.2"));
    let layout = stub(&perl, dir.path(), "13.64", &behaviour);
    let supervisor = Supervisor::start(&layout, &fast_limits()).unwrap();
    let first = supervisor
        .run(Lane::Read, Priority::Interactive, args(&["-j", "/a.jpg"]))
        .unwrap();
    assert_eq!(first.stdout, b"answer\n");
    std::thread::sleep(Duration::from_millis(500));
    // The second command finds the late output: the process is killed and the read runs on a
    // new one. Its answer does not contain the late output.
    let second = supervisor
        .run(Lane::Read, Priority::Interactive, args(&["-j", "/b.jpg"]))
        .unwrap();
    assert_eq!(second.stdout, b"answer\n");
    let stats = supervisor.stats();
    assert_eq!((stats.read.starts, stats.read.kills), (2, 1));

    // The same without the pause: the late output may arrive together with the answer or after
    // it. Either the command fails as a broken conversation or it gives the clean answer; in no
    // case does late output become part of an answer.
    let dir = tempfile::tempdir().unwrap();
    let behaviour = r#"ok("answer\n"); print "late output\n";"#;
    let layout = stub(&perl, dir.path(), "13.64", behaviour);
    let supervisor = Supervisor::start(&layout, &fast_limits()).unwrap();
    for _ in 0..20 {
        match supervisor.run(Lane::Read, Priority::Interactive, args(&["-j", "/a.jpg"])) {
            Ok(response) => assert_eq!(response.stdout, b"answer\n"),
            Err(e) => assert_eq!(e.kind, ErrorKind::Protocol, "{e}"),
        }
    }
    assert!(supervisor.stats().read.kills >= 1);
}

#[test]
fn verification_reads_overtake_interactive_reads_but_do_not_starve_them() {
    let Some(perl) = installed() else { return };
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("order");
    // Each command records the file it was given (its last argument), in a file of the folder
    // that the stand-in runs in. The first one is slow, so that everything else is queued while
    // it runs.
    let behaviour = format!(
        r#"open(my $order, '>>', 'order') or die "order: $!";
        print $order "$last\n";
        close($order);
        if ($last eq '/blocker') {{ {} }} else {{ {} }}
        ok('');"#,
        pause("0.8"),
        pause("0.02")
    );
    let layout = stub(&perl, dir.path(), "13.64", &behaviour);

    let limits = Limits {
        verification_burst: 2,
        ..Limits::default()
    };
    let supervisor = Supervisor::start(&layout, &limits).unwrap();
    // Occupy the lane, then queue: five interactive reads first, six verification reads after.
    let blocker = supervisor
        .submit(Lane::Read, Priority::Interactive, args(&["-j", "/blocker"]))
        .unwrap();
    std::thread::sleep(Duration::from_millis(150));
    let mut tickets = Vec::new();
    for i in 0..5 {
        tickets.push(
            supervisor
                .submit(Lane::Read, Priority::Interactive, args(&["-j", &format!("/i{i}")]))
                .unwrap(),
        );
    }
    for v in 0..6 {
        tickets.push(
            supervisor
                .submit(Lane::Read, Priority::Verification, args(&["-j", &format!("/v{v}")]))
                .unwrap(),
        );
    }
    // A waiting interactive read can be cancelled; a verification read cannot.
    let cancelled = tickets.remove(4);
    assert!(supervisor.cancel(&cancelled));
    assert!(!supervisor.cancel(&tickets[4]));
    blocker.wait().unwrap();
    for ticket in tickets {
        ticket.wait().unwrap();
    }
    let order: Vec<String> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    // Verification first, and after every two of them one waiting interactive read.
    assert_eq!(
        order,
        [
            "/blocker", "/v0", "/v1", "/i0", "/v2", "/v3", "/i1", "/v4", "/v5", "/i2", "/i3"
        ]
    );
}

#[test]
fn a_hostile_environment_does_not_reach_the_runtime() {
    // SPEC.md §10.11 "launch hygiene", §17.5 "for the oracle: a hostile subprocess
    // environment". The check runs in a child process, because the environment of this test
    // process is shared by all tests.
    let Some(layout) = installed() else { return };
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("hostile-program-ran");
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    // Programs with the runtime's names that leave a mark when they are started: found through
    // PATH by anything that looks there.
    #[cfg(unix)]
    for name in ["perl", "exiftool"] {
        use std::os::unix::fs::PermissionsExt;
        let path = bin.join(name);
        std::fs::write(
            &path,
            format!("#!/bin/sh\necho ran > '{}'\necho 99.99\n", marker.display()),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    #[cfg(windows)]
    for name in ["perl.bat", "perl.cmd", "exiftool.bat", "exiftool.cmd"] {
        std::fs::write(
            bin.join(name),
            format!("@echo ran > \"{}\"\r\n@echo 99.99\r\n", marker.display()),
        )
        .unwrap();
    }
    // A user configuration that would make ExifTool fail if it were loaded, where ExifTool
    // looks for one: the home directory and EXIFTOOL_HOME.
    let home = dir.path().join("home");
    std::fs::create_dir(&home).unwrap();
    std::fs::write(
        home.join(".ExifTool_config"),
        "die 'a user configuration was loaded';\n",
    )
    .unwrap();

    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "hostile_environment_child", "--ignored", "--nocapture"])
        .env("PATH", &bin)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("EXIFTOOL_HOME", &home)
        .env("PERL5LIB", dir.path().join("no-such-lib"))
        .env("PERL5OPT", "-Mfasttagger_no_such_module")
        .env("PERLLIB", dir.path().join("no-such-lib"))
        .env("PERL5DB", "BEGIN { die 'PERL5DB was used' }")
        // The child must find the same runtime as this process, whatever HOME says.
        .env("FASTTAGGER_DEV_RUNTIME_BASE", layout.root.parent().unwrap())
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&child.stdout);
    assert!(
        child.status.success(),
        "{out}\n{}",
        String::from_utf8_lossy(&child.stderr)
    );
    assert!(out.contains("1 passed"), "{out}");
    assert!(!marker.exists(), "a perl or exiftool from PATH was started");
}

#[test]
#[ignore = "run by a_hostile_environment_does_not_reach_the_runtime with a hostile environment"]
fn hostile_environment_child() {
    assert!(
        std::env::var("PERL5OPT").is_ok(),
        "this test only means something in the hostile environment"
    );
    let supervisor = supervisor().expect("the process that started this one has the runtime");
    assert_eq!(supervisor.version().unwrap(), runtime::pin().unwrap().exiftool.version);
    // A real read works too: no user module, option or configuration got in the way.
    let response = supervisor
        .run(Lane::Read, Priority::Interactive, args(&["-j", "/nonexistent/x.jpg"]))
        .unwrap();
    assert_eq!(response.status, 1);
    assert!(!response.stderr.contains("configuration"), "{}", response.stderr);
}
