//! Repository rules that a test can check (SPEC.md §17.8):
//! no image file and no XMP sidecar is tracked, anywhere. And the code that ships starts no program
//! and holds nothing of the oracle (SPEC.md §10.1), the record of third-party software
//! says so (§18.4), and the JpegInspector is independent of the code that it judges (§10.2).

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::process::Command;

/// The gate record (`acceptance/gates.json` of the development folder), whose evidence paths are
/// from the root of the repository; `None` (the test reports NOT_RUN) without the development folder.
fn gate_record(test: &str) -> Option<serde_json::Value> {
    let dev = common::dev_folder(test)?;
    Some(serde_json::from_slice(&std::fs::read(dev.join("acceptance").join("gates.json")).unwrap()).unwrap())
}

/// The gate record (SPEC.md §19): the six gates, each with a result of its four words
/// for each platform. A `PASS` names the revision, the system, its commands with
/// their exit status, and its evidence; who is not `PASS` says why. Every evidence file and
/// every report that the file names is in the repository. A gate passes as a whole only when it
/// passes on every platform.
#[test]
fn the_gate_file_is_well_formed_and_its_evidence_is_there() {
    let Some(gates) = gate_record("the_gate_file_is_well_formed_and_its_evidence_is_there") else {
        return;
    };
    let words = ["PASS", "FAIL", "BLOCKED", "NOT_RUN"];
    let is_there = |file: &serde_json::Value| file.as_str().is_some_and(|file| common::record_path(file).is_file());
    let revision = gates["source_revision"].as_str().expect("the source revision");
    assert!(revision.len() == 40 && revision.bytes().all(|b| b.is_ascii_hexdigit()));

    let commands = gates["commands"].as_object().expect("the commands");
    for (name, command) in commands {
        assert!(command["command"].is_string(), "{name} has no command");
        assert!(command["exit_status"].is_i64(), "{name} has no exit status");
        assert!(is_there(&command["evidence"]), "the evidence of {name} is not there");
    }
    let all = gates["gates"].as_object().expect("the gates");
    let names: Vec<&str> = all.keys().map(String::as_str).collect();
    assert_eq!(names, ["A", "B", "C", "D", "E", "P"]);
    for (gate, record) in all {
        let overall = record["result"].as_str().unwrap_or_default();
        assert!(words.contains(&overall), "gate {gate}: {overall:?}");
        assert!(record["establishes"].is_string(), "gate {gate}");
        let platforms = record["platforms"].as_object().expect("the platforms");
        let listed: Vec<&str> = platforms.keys().map(String::as_str).collect();
        assert_eq!(listed, ["linux-x86_64", "macos-arm64", "windows-x64"], "gate {gate}");
        let mut passes_everywhere = true;
        for (platform, result) in platforms {
            let word = result["result"].as_str().unwrap_or_default();
            assert!(words.contains(&word), "gate {gate} on {platform}: {word:?}");
            if word != "PASS" {
                passes_everywhere = false;
                assert!(
                    result["reason"].is_string() || result["blocked_by"].is_array(),
                    "gate {gate} on {platform} does not say why it is {word}"
                );
                continue;
            }
            assert_eq!(result["revision"], revision, "gate {gate} on {platform}: the revision");
            assert!(result["os"].as_str().is_some_and(|os| !os.is_empty()));
            assert_eq!(result["exit_status"], 0, "gate {gate} on {platform}");
            let ran = result["commands"].as_array().expect("the commands of a PASS");
            assert!(!ran.is_empty(), "gate {gate} on {platform} names no command");
            for name in ran {
                let command = &commands[name.as_str().unwrap_or_default()];
                assert_eq!(
                    command["exit_status"], 0,
                    "gate {gate} on {platform}: the command {name}"
                );
            }
            let evidence = result["evidence"].as_array().expect("the evidence of a PASS");
            assert!(
                !evidence.is_empty() && evidence.iter().all(is_there),
                "gate {gate} on {platform}"
            );
            assert!(result["tests"].as_array().is_some_and(|tests| !tests.is_empty()));
        }
        assert_eq!(
            overall == "PASS",
            passes_everywhere,
            "gate {gate} passes as a whole only when it passes on every platform"
        );
    }
    for report in ["compatibility_report", "assumptions", "screenshots"] {
        assert!(is_there(&gates[report]), "{report} is not there");
    }
}

/// What the gate record says of the folder check on the file systems of the test list
/// (SPEC.md §4.2): each has a result of the four words of §19. A `PASS` names where it ran and its evidence,
/// and every other result says why.
#[test]
fn every_file_system_of_the_test_list_has_its_result() {
    let Some(gates) = gate_record("every_file_system_of_the_test_list_has_its_result") else {
        return;
    };
    let record = &gates["folder_checks"];
    let revision = record["revision"].as_str().expect("the revision of the runs");
    assert!(revision.len() == 40 && revision.bytes().all(|b| b.is_ascii_hexdigit()));
    assert!(record["power_loss"].is_string(), "what no check can show is said");
    let is_there = |file: &serde_json::Value| file.as_str().is_some_and(|file| common::record_path(file).is_file());
    let systems = record["file_systems"].as_object().expect("the file systems");
    for name in ["ext4", "NTFS", "APFS", "exFAT", "SMB share", "cloud folder", "OneDrive"] {
        assert!(systems.contains_key(name), "{name} has no result");
    }
    for (name, system) in systems {
        let word = system["result"].as_str().unwrap_or_default();
        match word {
            "PASS" => {
                let platform = system["platform"].as_str().unwrap_or_default();
                assert!(
                    gates["gates"]["D"]["platforms"].get(platform).is_some(),
                    "{name}: {platform:?}"
                );
                assert!(system["command"].is_string(), "{name} names no command");
                assert_eq!(system["exit_status"], 0, "{name}");
            }
            "FAIL" | "BLOCKED" | "NOT_RUN" => {
                assert!(system["reason"].is_string(), "{name} does not say why it is {word}");
            }
            other => unreachable!("{name}: {other:?}"),
        }
        // What ran has its evidence, whatever the result is: of the revision that is named, and, for
        // a run whose photos were not on the tests' own file system, with the line that says so.
        let evidence = system["evidence"].as_array();
        assert!(evidence.is_some() || word == "NOT_RUN" || word == "BLOCKED", "{name}");
        assert!(evidence.into_iter().flatten().all(is_there), "{name}: its evidence");
        // A run that was made later names its own revision.
        let revision = system["revision"].as_str().unwrap_or(revision);
        assert!(revision.len() == 40 && revision.bytes().all(|b| b.is_ascii_hexdigit()));
        for file in evidence.into_iter().flatten().filter_map(|file| file.as_str()) {
            let said = std::fs::read_to_string(common::record_path(file)).unwrap();
            assert!(
                said.lines().any(|line| line == format!("revision: {revision}")),
                "{name}: {file} is of another revision, or of uncommitted changes"
            );
            if let Some(place) = system["photos_on"].as_str() {
                assert!(
                    said.contains(place),
                    "{name}: {file} does not say where the photos were"
                );
            }
        }
    }
}

/// What the gate record says of the power cuts is what their record says: every cut of the
/// evidence file is counted, with the version of the photo that it left, and a place of a cut passes
/// only when each of its cuts did. The claims that the removal of the replaced photo rests on are
/// taken from that file, not from the text. So for the cuts with the photos on NTFS, and so for those
/// with the photos on exFAT, whose file also names the photo's file system and what chkdsk found on
/// its volume at each cut. And so for the cuts after the change that removes the staging folder
/// right after the replace (on exFAT and on FAT32), whose file also says what the clean-up of
/// leftovers did at each cut, with its control and the run of the recovery suite.
#[test]
fn the_power_cuts_are_reported_as_they_were_recorded() {
    let Some(gates) = gate_record("the_power_cuts_are_reported_as_they_were_recorded") else {
        return;
    };
    let record = &gates["power_cuts"];
    let removal_tested = |record: &serde_json::Value| {
        let tests = &record["tests_of_the_removal"];
        assert!(common::record_path(tests["evidence"][0].as_str().unwrap()).is_file());
    };
    cuts_as_recorded(record);
    removal_tested(record);
    let exfat = &record["exfat"];
    removal_tested(exfat);
    let (heading, cuts) = cuts_as_recorded(exfat);
    let column = |name: &str| heading.iter().position(|known| known == name).expect("the column");
    let (filesystem, volume) = (column("filesystem"), column("volume"));
    assert_eq!(exfat["photos_on"], "exFAT");
    assert!(cuts.iter().all(|cut| cut[filesystem] == "exFAT"), "{cuts:?}");
    let mut found: BTreeMap<&str, u64> = BTreeMap::new();
    for cut in &cuts {
        *found.entry(cut[volume].as_str()).or_default() += 1;
    }
    let reported: BTreeMap<&str, u64> = exfat["volume_checks"]
        .as_object()
        .expect("what chkdsk found")
        .iter()
        .map(|(word, count)| (word.as_str(), count.as_u64().expect("a count")))
        .collect();
    assert_eq!(reported, found);

    // After the change: what chkdsk found and what the clean-up did, counted over the cuts that were
    // made. Each of them has both words of the clean-up, which the table has only where the photo
    // was unchanged after the fill.
    let staging = &record["exfat_staging"];
    for (run, file_system) in [(staging, "exFAT"), (&staging["fat32"], "FAT32")] {
        let (heading, cuts) = cuts_as_recorded(run);
        assert_eq!(run["photos_on"], file_system);
        let column = |name: &str| heading.iter().position(|known| known == name).expect("the column");
        let made: Vec<&Vec<String>> = cuts.iter().filter(|cut| cut[column("result")] != "NOT_RUN").collect();
        assert!(
            made.iter().all(|cut| cut[column("filesystem")] == file_system),
            "{made:?}"
        );
        for (said, name) in [
            ("volume_checks", "volume"),
            ("clean_ups", "cleanup"),
            ("clean_ups_after_the_repair", "cleanup_repaired"),
        ] {
            let mut found: BTreeMap<&str, u64> = BTreeMap::new();
            for cut in &made {
                assert!(!cut[column(name)].is_empty(), "{name}: {cut:?}");
                *found.entry(cut[column(name)].as_str()).or_default() += 1;
            }
            let reported: BTreeMap<&str, u64> = run[said]
                .as_object()
                .expect(said)
                .iter()
                .map(|(word, count)| (word.as_str(), count.as_u64().expect("a count")))
                .collect();
            assert_eq!(reported, found, "{said}");
        }
    }
    // The control: the check fails where a clean-up frees the photo's clusters.
    let control = &staging["control"];
    let evidence = control["evidence"].as_array().expect("the evidence of the control");
    let said = std::fs::read_to_string(common::record_path(evidence[1].as_str().unwrap())).unwrap();
    let revision = control["revision"].as_str().expect("the revision of the control");
    assert!(said.contains(&format!("revision: {revision}\n")), "{said}");
    assert!(said.contains("the photo changed when its volume was filled after the clean-up"));
    let table = std::fs::read_to_string(common::record_path(evidence[0].as_str().unwrap())).unwrap();
    let results: BTreeMap<&str, &str> = table
        .lines()
        .skip(1)
        .map(|line| line.split('\t').collect::<Vec<&str>>())
        .map(|cut| (cut[0], cut[9]))
        .collect();
    let reported: BTreeMap<&str, &str> = control["cuts"]
        .as_object()
        .expect("the cuts of the control")
        .iter()
        .map(|(step, report)| (step.as_str(), report["result"].as_str().expect("a result")))
        .collect();
    assert_eq!(reported, results);
    assert_eq!(results["CommittedRecorded"], "FAIL");
    // The recovery suite: every program passed but the one on the share, where only the three tests
    // that fail there without this change failed.
    let tests = &staging["tests_of_the_change"];
    let summary = std::fs::read_to_string(common::record_path(tests["evidence"][1].as_str().unwrap())).unwrap();
    let failed: Vec<&str> = summary
        .lines()
        .skip(1)
        .filter(|line| line.split('\t').nth(1) != Some("0"))
        .collect();
    assert_eq!(failed.len(), 1, "{summary}");
    assert!(
        failed[0].starts_with("fasttagger-core.test.recovery-on-share") && failed[0].split('\t').nth(4) == Some("3")
    );
    let log = std::fs::read_to_string(common::record_path(tests["evidence"][0].as_str().unwrap())).unwrap();
    let failures: BTreeSet<&str> = log
        .lines()
        .filter_map(|line| line.strip_prefix("test ")?.strip_suffix(" ... FAILED"))
        .collect();
    assert_eq!(
        failures,
        BTreeSet::from([
            "a_committed_write_keeps_its_copy_of_the_original_only_where_the_setting_says_so",
            "a_write_that_fails_after_its_copy_keeps_the_copy_with_the_setting_off",
            "a_write_without_a_kept_copy_that_is_interrupted_after_its_replace_recovers_as_with_one",
        ])
    );
    assert_eq!(
        log.lines()
            .filter(|line| line
                .contains("a_prepared_file_still_in_its_staging_folder_after_the_replace_stays_there ... ok"))
            .count(),
        5
    );
}

/// Checks a record of power cuts against its evidence (the table of the cuts and the run's account
/// of itself), and returns the table: its heading and its cuts.
fn cuts_as_recorded(record: &serde_json::Value) -> (Vec<String>, Vec<Vec<String>>) {
    let revision = record["revision"].as_str().expect("the revision of the cuts");
    assert!(revision.len() == 40 && revision.bytes().all(|b| b.is_ascii_hexdigit()));
    let evidence = record["evidence"].as_array().expect("the evidence");
    assert!(
        evidence
            .iter()
            .all(|file| common::record_path(file.as_str().unwrap()).is_file())
    );
    let said = std::fs::read_to_string(common::record_path(evidence[1].as_str().unwrap())).unwrap();
    assert!(
        said.contains(&format!("revision: {revision}\n")),
        "another revision, or with uncommitted changes: {said}"
    );

    let table = std::fs::read_to_string(common::record_path(evidence[0].as_str().unwrap())).unwrap();
    let mut lines = table
        .lines()
        .map(|line| line.split('\t').map(str::to_string).collect::<Vec<String>>());
    let heading = lines.next().expect("the heading");
    let column = |name: &str| heading.iter().position(|known| known == name).expect("the column");
    let (step, photo, aside, retained, result) = (
        column("step"),
        column("photo"),
        column("aside"),
        column("retained_is_old"),
        column("result"),
    );
    let cuts: Vec<Vec<String>> = lines.collect();
    let places = record["cuts"].as_object().expect("the places of the cuts");
    let recorded: BTreeSet<&str> = cuts.iter().map(|cut| cut[step].as_str()).collect();
    let reported: BTreeSet<&str> = places.keys().map(String::as_str).collect();
    assert_eq!(reported, recorded);
    for (place, report) in places {
        let of_it: Vec<&Vec<String>> = cuts.iter().filter(|cut| cut[step] == *place).collect();
        assert_eq!(report["cuts"], of_it.len(), "{place}");
        // A step that no cut reached says so, and nothing of a photo.
        if of_it.iter().all(|cut| cut[result] == "NOT_RUN") {
            assert_eq!(report["result"], "NOT_RUN", "{place}");
            assert!(report.get("photo").is_none(), "{place}");
            continue;
        }
        assert!(of_it.iter().all(|cut| report["photo"] == cut[photo]), "{place}");
        let passed = of_it.iter().all(|cut| cut[result] == "PASS");
        assert_eq!(report["result"] == "PASS", passed, "{place}");
        // The claim: from the flush of the photo and its folder on, the new photo is there.
        let before_the_flush = matches!(
            place.as_str(),
            "BeforeReplace" | "Replaced" | "StagingRemoved" | "PhotoFlushed"
        );
        assert!(before_the_flush || report["photo"] == "New", "{place}");
    }
    // The control: without a flush the replace was lost. And the state that the removal leaves.
    assert_eq!(places["Replaced"]["photo"], "Old");
    let later = cuts
        .iter()
        .filter(|cut| cut[step] == "ReplacedRemovedLater" && cut[result] != "NOT_RUN");
    assert!(
        later
            .into_iter()
            .all(|cut| cut[aside] == "0" && cut[retained] == "true")
    );
    for other in record["not_shown"].as_array().expect("what the cuts do not show") {
        assert_eq!(other["result"], "NOT_RUN");
        assert!(other["reason"].is_string() && other["what"].is_string());
    }
    (heading, cuts)
}

/// What the gate record says of photos that other programs hold open, of access control lists
/// beyond the two of gate D, and of the virus scanner (SPEC.md §17.3) is what its evidence
/// says: a run of the named revision that ended with exit status 0 in every program, in which each
/// case that the record names ran with the result that it names, in each place where the record says
/// it ran, and in which the virus scanner that it names watched.
#[test]
fn the_runs_of_photos_held_open_and_access_lists_are_reported_as_they_ran() {
    let Some(gates) = gate_record("the_runs_of_photos_held_open_and_access_lists_are_reported_as_they_ran") else {
        return;
    };
    let record = &gates["file_access"];
    let revision = record["revision"].as_str().expect("the revision of the run");
    assert!(revision.len() == 40 && revision.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(record["platform"], "windows-x64");
    assert_eq!(record["exit_status"], 0);
    let evidence = record["evidence"].as_str().expect("the evidence");
    let said = std::fs::read_to_string(common::record_path(evidence)).unwrap();
    assert!(
        said.lines().any(|line| line == format!("revision: {revision}")),
        "{evidence} is of another revision, or of uncommitted changes"
    );
    // Every program of the run: one "Running" line each, all with exit status 0.
    let programs: Vec<&str> = said
        .lines()
        .filter(|line| line.trim_start().starts_with("Running "))
        .collect();
    assert!(!programs.is_empty());
    assert!(programs.iter().all(|line| line.contains("(exit 0,")), "{programs:?}");
    let scanner = record["virus_scanner"].as_str().expect("the virus scanner");
    assert!(said.lines().any(|line| line == format!("virus scanner: {scanner}")));
    // The runs of the recovery suite, by their names in the run (tools/wintest.sh).
    let runs: Vec<&str> = said.split("     Running ").skip(1).collect();
    let places = record["places"].as_object().expect("the places");
    for (place, name) in places {
        let name = name.as_str().unwrap();
        let of_it: Vec<&&str> = runs.iter().filter(|run| run.starts_with(name)).collect();
        assert_eq!(of_it.len(), 1, "{place}: one run is {name:?}");
        // A case runs everywhere with its result, but where the record names another result for that
        // place, or says that the case does not run there (with the line that the run prints instead).
        for (case, result) in record["cases"].as_object().expect("the cases") {
            let result = record["results_by_place"][place.as_str()][case.as_str()]
                .as_str()
                .unwrap_or_else(|| result.as_str().unwrap());
            let line = format!("RECOVERY RUN: {case}: {result}");
            let not_run = &record["not_run"][place.as_str()];
            let skipped = not_run["cases"]
                .as_array()
                .is_some_and(|cases| cases.iter().any(|skipped| skipped == case));
            assert_eq!(of_it[0].lines().any(|ran| ran == line), !skipped, "{place}: {line}");
            if skipped {
                let says = not_run["says"].as_str().expect("what the run says instead");
                assert!(of_it[0].lines().any(|ran| ran == says), "{place}: {says}");
            }
        }
    }
}

/// What the gate record says of the performance before the migration release (SPEC.md
/// §17.6) is what its runs measured: each platform was measured by the full program in a
/// release build at the named revision with exit status 0, or says why not; the figures of the writes
/// that the record names are those of its report; and without an approved budget the result is no
/// `PASS` (SPEC.md §19: "A release also needs the performance budget of §17.6").
#[test]
fn the_performance_record_is_what_its_runs_measured() {
    let Some(gates) = gate_record("the_performance_record_is_what_its_runs_measured") else {
        return;
    };
    let record = &gates["performance"];
    let result = record["result"].as_str().unwrap_or_default();
    assert!(["PASS", "FAIL", "BLOCKED", "NOT_RUN"].contains(&result), "{result:?}");
    if result == "PASS" {
        assert!(record["budget"].is_object(), "a PASS needs the approved budget");
    } else {
        assert!(record["reason"].is_string() || record["blocked_by"].is_array());
    }
    let revision = record["revision"].as_str().expect("the revision of the runs");
    assert!(revision.len() == 40 && revision.bytes().all(|b| b.is_ascii_hexdigit()));
    let platforms = record["platforms"].as_object().expect("the platforms");
    let listed: Vec<&str> = platforms.keys().map(String::as_str).collect();
    assert_eq!(listed, ["linux-x86_64", "macos-arm64", "windows-x64"]);
    let mut measured = 0;
    for (platform, run) in platforms {
        if run["measured"] != true {
            assert_eq!(run["result"], "NOT_RUN", "{platform}");
            assert!(run["reason"].is_string(), "{platform}");
            continue;
        }
        measured += 1;
        assert_eq!(run["exit_status"], 0, "{platform}");
        let evidence: Vec<&str> = run["evidence"]
            .as_array()
            .expect("the evidence")
            .iter()
            .map(|file| file.as_str().unwrap())
            .collect();
        assert!(
            evidence.iter().all(|file| common::record_path(file).is_file()),
            "{platform}"
        );
        let report: serde_json::Value =
            serde_json::from_slice(&std::fs::read(common::record_path(evidence[0])).unwrap()).unwrap();
        let log = std::fs::read_to_string(common::record_path(evidence[1])).unwrap();
        assert!(
            log.contains(&format!("revision: {revision}\n")),
            "{platform}: another revision, or with uncommitted changes"
        );
        // The run of the program itself exited with 0: the log says so, or the summary of the runs.
        let exited = match evidence.get(2) {
            Some(summary) => std::fs::read_to_string(common::record_path(summary))
                .unwrap()
                .lines()
                .any(|line| line.starts_with("perf-full\t0\t")),
            None => log.contains("\nexit status: 0\n"),
        };
        assert!(exited, "{platform}: the program did not exit with 0");
        assert!(log.contains("perf result: ok (full)"), "{platform}");
        assert_eq!(report["size"], "full", "{platform}");
        assert_eq!(report["build"], "release", "{platform}");
        for batch in ["1", "100", "1000"] {
            let measured = &report["writes"]["batches"][batch];
            let said = &run["writes"][batch];
            for kind in ["write", "restore"] {
                let of = &measured[kind];
                assert_eq!(of["committed"], of["photos"], "{platform} {batch} {kind}");
                assert_eq!(of["photos"].as_u64(), batch.parse().ok(), "{platform} {batch} {kind}");
                let figures = [
                    ("photos_per_second", &of["photos_per_second"]),
                    ("p50_ms", &of["per_photo"]["p50_ms"]),
                    ("p95_ms", &of["per_photo"]["p95_ms"]),
                    ("p99_ms", &of["per_photo"]["p99_ms"]),
                ];
                for (name, value) in figures {
                    assert_eq!(&said[kind][name], value, "{platform} {batch} {kind} {name}");
                }
            }
        }
    }
    assert!(measured > 0, "no platform was measured");
}

/// The performance budget (SPEC.md §17.6), a development target: the limits that the gate record holds
/// are those that `tests/perf.rs` reads from `perf_budget.json`, and the runs that the record names
/// are runs of that program against them: each report's own verdict is what the record says, its
/// limits are the budget's, and its log shows that the program ended well. A platform without a
/// run says why.
#[test]
fn the_performance_budget_is_the_one_that_perf_rs_checks_and_its_runs_are_recorded() {
    let root = common::repository_root();
    let read = |path: &std::path::Path| -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    };
    let Some(gates) = gate_record("the_performance_budget_is_the_one_that_perf_rs_checks_and_its_runs_are_recorded")
    else {
        return;
    };
    let recorded = &gates["performance"]["budget"];
    let program = read(&root.join("crates/fasttagger/tests/perf_budget.json"));
    assert_eq!(
        recorded["limits"], program["limits"],
        "gates.json and perf_budget.json differ"
    );
    assert_eq!(recorded["regression_percent"], program["regression_percent"]);
    assert!(
        recorded["status"]
            .as_str()
            .is_some_and(|status| status.starts_with("approved "))
    );
    let limits = recorded["limits"].as_array().expect("the limits");
    assert!(limits.len() >= 9, "each item of the approval has a limit");
    for limit in limits {
        let id = limit["id"].as_str().expect("an id");
        assert!(
            limit["item"].is_u64() && limit["what"].is_string() && limit["unit"].is_string(),
            "{id}"
        );
        assert!(limit["limit"].is_number() && limit["kind"].as_str().is_some_and(|k| k == "max" || k == "min"));
        for platform in ["linux-x86_64", "windows-x64"] {
            assert!(
                limit["baseline"][platform].is_number(),
                "{id}: the baseline of {platform}"
            );
        }
    }
    let runs = recorded["runs"].as_object().expect("the runs");
    for platform in ["linux-x86_64", "windows-x64", "macos-arm64"] {
        let run = &runs[platform];
        let result = run["result"].as_str().unwrap_or_default();
        if result == "NOT_RUN" {
            assert!(run["reason"].is_string(), "{platform}");
            continue;
        }
        assert_eq!(result, "PASS", "{platform}: a run that did not pass is no result");
        assert_eq!(run["exit_status"], 0, "{platform}");
        let evidence: Vec<&str> = run["evidence"]
            .as_array()
            .expect("the evidence")
            .iter()
            .map(|file| file.as_str().unwrap())
            .collect();
        assert!(
            evidence.iter().all(|file| common::record_path(file).is_file()),
            "{platform}"
        );
        let report = read(&common::record_path(evidence[0]));
        assert_eq!(report["size"], "full", "{platform}");
        assert_eq!(report["build"], "release", "{platform}");
        let verdict = &report["budget"];
        assert_eq!(verdict["platform"], platform);
        assert_eq!(verdict["result"], "PASS", "{platform}");
        assert_eq!(verdict["limits_failed"], 0, "{platform}");
        assert_eq!(verdict["limits_failed"], run["limits_failed"], "{platform}");
        assert_eq!(verdict["regressions"], run["regressions"], "{platform}");
        let judged = verdict["limits"].as_array().expect("the judged limits");
        assert_eq!(judged.len(), limits.len(), "{platform}");
        for (judged, limit) in judged.iter().zip(limits) {
            for key in ["id", "kind", "limit", "unit"] {
                assert_eq!(
                    judged[key], limit[key],
                    "{platform} {key}: the run is of another budget"
                );
            }
            assert_eq!(
                judged["baseline"], limit["baseline"][platform],
                "{platform} {}",
                limit["id"]
            );
            assert_eq!(judged["result"], "PASS", "{platform} {}", limit["id"]);
            assert!(judged["measured"].is_number(), "{platform} {}", limit["id"]);
        }
        // The program ended well: the log says so, or the summary of the runs.
        let log = std::fs::read_to_string(common::record_path(evidence[1])).unwrap();
        assert!(log.contains("perf result: ok (full)"), "{platform}");
        let exited = match evidence.get(2) {
            Some(summary) => std::fs::read_to_string(common::record_path(summary))
                .unwrap()
                .lines()
                .any(|line| line.starts_with("perf-full\t0\t")),
            None => log.contains("\nexit status: 0\n"),
        };
        assert!(exited, "{platform}: the program did not exit with 0");
    }
}

/// What the gate record says of the cut-over (SPEC.md §10.1, §19 D, P): each of its conditions
/// has a result of the four words of §19, its command and its evidence, and all of them name the
/// backend that they ran with. It is no gate: a gate that passed with the prototype says nothing of the
/// native backend.
#[test]
fn the_conditions_of_the_cut_over_are_recorded_with_their_evidence() {
    let Some(gates) = gate_record("the_conditions_of_the_cut_over_are_recorded_with_their_evidence") else {
        return;
    };
    let record = &gates["cut_over"];
    let revision = record["revision"].as_str().expect("the revision of the runs");
    assert!(revision.len() == 40 && revision.bytes().all(|b| b.is_ascii_hexdigit()));
    let backend = record["metadata_backend"].as_str().expect("the backend");
    assert!(backend.contains("FastTagger native") && backend.contains("ExifTool 13.64"));
    let conditions = record["conditions"].as_object().expect("the conditions");
    for name in [
        "matrix",
        "shadow_comparison",
        "write_share",
        "without_the_oracle",
        "no_program",
        "measured",
        "licences",
    ] {
        let condition = &conditions[name];
        let result = condition["result"].as_str().unwrap_or_default();
        assert_eq!(result, "PASS", "{name}: the cut-over landed on it");
        assert_eq!(condition["platform"], "linux-x86_64", "{name}");
        assert!(
            condition["command"].is_string() && condition["what"].is_string(),
            "{name}"
        );
        let evidence = condition["evidence"].as_array().expect("the evidence");
        let is_there = |file: &serde_json::Value| file.as_str().is_some_and(|file| common::record_path(file).is_file());
        assert!(!evidence.is_empty() && evidence.iter().all(is_there), "{name}");
    }
    // The logs are those of this revision, of complete runs: every program passed, and what could not
    // run without the oracle says so.
    let dev = common::dev_folder("the logs of the cut-over").expect("the gate record was read from it");
    let log = |name: &str| {
        let text = std::fs::read_to_string(dev.join("acceptance/evidence/linux-x86_64").join(name)).unwrap();
        assert!(
            text.contains(&format!("revision: {revision}\n")),
            "{name}: another revision, or with uncommitted changes"
        );
        assert!(text.contains("\nexit status: 0\n"), "{name}");
        assert!(!text.contains("test result: FAILED"), "{name}");
        text
    };
    let without = log("cut-over-without-oracle.log");
    for line in [
        "ORACLE NOT_RUN: ",
        "CORPUS RUN: ",
        "gui result: 35 passed; 0 failed",
        "SHIPPED CODE CHECK RUN",
    ] {
        assert!(without.contains(line), "{line}");
    }
    let with = log("cut-over-with-oracle.log");
    assert!(!with.contains("ORACLE NOT_RUN") && !with.contains("\nCORPUS NOT_RUN"));
    for line in [
        "SHADOW READS native, synthetic RUN, no difference",
        "SHADOW WRITES native, synthetic RUN, no difference",
        "SHADOW READS native, corpus RUN, no difference",
        "SHADOW WRITES native, corpus RUN, no difference",
        "both backends: oracle 24 of 30, native 24 of 30, 0 photos that only one of them writes",
    ] {
        assert!(with.contains(line), "{line}");
    }
}

/// Gates A to D are of the native backend (SPEC.md §19: a result "names the metadata backend that it
/// ran with"). Gates B and D rest on the shadow comparison with the oracle (§17.2), and D also on the
/// whole suite without it. Each platform's logs say so themselves: of the gates' revision, every program passed, the
/// counts of the comparison with the oracle's version, and the list of the differences that it allows
/// (for HEICs and PNGs, with their formats' own named rules).
#[test]
fn the_gates_are_of_the_native_backend_and_rest_on_the_comparison_with_the_oracle() {
    let Some(gates) = gate_record("the_gates_are_of_the_native_backend_and_rest_on_the_comparison_with_the_oracle")
    else {
        return;
    };
    let revision = gates["source_revision"].as_str().expect("the source revision");
    let native = |value: &serde_json::Value| {
        value
            .as_str()
            .is_some_and(|backend| backend.starts_with("FastTagger native "))
    };
    assert!(
        native(&gates["metadata_backend"]),
        "the backend of the gates is not the native one"
    );
    for (gate, record) in gates["gates"].as_object().expect("the gates") {
        for (platform, result) in record["platforms"].as_object().expect("the platforms") {
            assert!(
                result["result"] != "PASS" || native(&result["metadata_backend"]),
                "gate {gate} on {platform} does not name the native backend"
            );
        }
    }
    // What a release asks of the gates is in what they establish (SPEC.md §19).
    for (gate, words) in [
        ("B", "shadow comparison"),
        ("D", "shadow comparison"),
        ("D", "oracle runtime physically absent"),
        ("P", "no ExifTool, no Perl"),
    ] {
        let establishes = gates["gates"][gate]["establishes"].as_str().unwrap_or_default();
        assert!(
            establishes.contains(words),
            "gate {gate} does not establish {words:?}: {establishes:?}"
        );
    }

    let shadow = &gates["shadow_comparison"];
    let oracle = shadow["oracle"].as_str().expect("the oracle");
    let subject = shadow["subject"].as_str().expect("the subject");
    assert_eq!(gates["metadata_backend"].as_str(), Some(subject));
    let platforms = shadow["platforms"].as_object().expect("the platforms");
    let listed: Vec<&str> = platforms.keys().map(String::as_str).collect();
    assert_eq!(listed, ["linux-x86_64", "windows-x64"]);
    for (platform, run) in platforms {
        let read = |file: &str| {
            let text = std::fs::read_to_string(common::record_path(file)).expect("the log of a run");
            assert!(
                text.contains(&format!("revision: {revision}\n")),
                "{file}: another revision, or with uncommitted changes"
            );
            assert!(!text.contains("test result: FAILED"), "{file}: a test failed");
            text
        };
        // With the oracle: the counts, the version and the list of the allowed differences.
        let with = read(run["with_the_oracle"]["log"].as_str().expect("the log"));
        let rules: BTreeSet<&str> = with
            .lines()
            .filter_map(|line| line.strip_prefix("SHADOW RULE ")?.split(" (fixture ").next())
            .collect();
        assert!(!rules.is_empty(), "{platform}: the list of the allowed differences");
        for what in [
            "READS native, synthetic",
            "WRITES native, synthetic",
            "READS native, corpus",
            "WRITES native, corpus",
        ] {
            let line = with
                .lines()
                .find(|line| line.starts_with(&format!("SHADOW {what} RUN, no difference: ")))
                .unwrap_or_else(|| unreachable!("{platform}: {what} did not run, or found a difference"));
            assert!(
                line.contains(&format!("oracle {oracle}")) && line.contains(&format!("subject {subject}")),
                "{platform}: {line}"
            );
        }
        // A block of the comparison of HEICs or PNGs may also use its format's own rules, which the log
        // does not list: they are the named rules of common::heic and common::png, with their fixtures.
        let mut block = "";
        for line in with.lines() {
            if line.starts_with("SHADOW READS ") || line.starts_with("SHADOW WRITES ") {
                block = line;
            }
            let Some(used) = line.strip_prefix("  allowed by a rule: ") else {
                continue;
            };
            let own: &[common::shadow::Rule] = if block.contains(" HEIC ") {
                common::heic::HEIC_RULES
            } else if block.contains(" PNG ") {
                common::png::PNG_RULES
            } else {
                &[]
            };
            for name in used.split("), ").filter_map(|piece| piece.split(" (").next()) {
                assert!(
                    name == "none" || rules.contains(name) || own.iter().any(|rule| rule.name == name),
                    "{platform}: the rule {name} is in no list"
                );
            }
        }
        // Without it: the comparisons report NOT_RUN, and everything else ran and passed.
        let without = read(run["without_the_oracle"]["log"].as_str().expect("the log"));
        for line in ["ORACLE NOT_RUN: ", "SHADOW READS native, synthetic NOT_RUN: "] {
            assert!(without.contains(line), "{platform}: {line}");
        }
        assert!(
            !without.contains("\nCORPUS NOT_RUN"),
            "{platform}: the corpus did not run"
        );
        for case in ["with_the_oracle", "without_the_oracle"] {
            let result = &run[case];
            assert_eq!(result["result"], "PASS", "{platform}, {case}");
            assert_eq!(result["exit_status"], 0, "{platform}, {case}");
            assert!(result["command"].is_string(), "{platform}, {case}");
        }
    }
}

/// `THIRD_PARTY_LICENSES` is the record of what comes with FastTagger, and the oracle of the tests
/// does not (SPEC.md §10.11, §18.4): the record says so, and it names no artifact, hash, source or licence of
/// `runtime/manifest.json`, which is the oracle's own record. That one is complete: every component
/// with its version, licence and home, every artifact with its source, size and hash.
#[test]
fn the_third_party_record_has_nothing_of_the_oracle_and_the_manifest_names_all_of_it() {
    let root = common::repository_root();
    let record = std::fs::read_to_string(root.join("THIRD_PARTY_LICENSES")).expect("THIRD_PARTY_LICENSES is there");
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("runtime").join("manifest.json")).unwrap()).unwrap();
    let text = |value: &serde_json::Value| {
        let text = value.as_str().expect("a text in the manifest");
        assert!(!text.is_empty());
        text.to_string()
    };
    let mut of_the_oracle = Vec::new();
    let component = |component: &serde_json::Value| -> Vec<String> {
        ["version", "license", "homepage"]
            .map(|key| text(&component[key]))
            .to_vec()
    };
    of_the_oracle.extend(component(&manifest["exiftool"]));
    of_the_oracle.extend(component(&manifest["perl"]));
    let platforms = manifest["platforms"].as_object().expect("the platforms");
    assert_eq!(platforms.len(), 3);
    for pinned in platforms.values() {
        of_the_oracle.push(text(&pinned["tree_sha256"]));
        // A platform whose package brings a Perl of its own names that one too.
        if let Some(perl) = pinned.get("perl") {
            of_the_oracle.extend(component(perl));
        }
        let artifacts = pinned["artifacts"].as_array().expect("the artifacts");
        assert!(!artifacts.is_empty());
        for artifact in artifacts {
            assert!(artifact["size"].as_u64().is_some_and(|size| size > 0));
            of_the_oracle.push(text(&artifact["file"]));
            of_the_oracle.push(text(&artifact["sha256"]));
            of_the_oracle.extend(artifact["urls"].as_array().expect("the sources").iter().map(text));
        }
    }
    let named: Vec<&String> = of_the_oracle
        .iter()
        .filter(|fact| record.contains(fact.as_str()))
        .collect();
    assert!(named.is_empty(), "THIRD_PARTY_LICENSES names: {named:?}");
    assert!(record.contains("No other program comes with FastTagger"));
    // What does come with it and is no crate of the registry: the font, and the fork of the toolkit at
    // the revision of Cargo.toml.
    let manifest = std::fs::read_to_string(root.join("Cargo.toml")).expect("Cargo.toml is there");
    let revisions: BTreeSet<&str> = manifest
        .split("rev = \"")
        .skip(1)
        .filter_map(|rest| rest.split('"').next())
        .collect();
    assert_eq!(revisions.len(), 2, "egui's and winit's: {revisions:?}");
    for part in [
        "Roboto",
        "fonts/LICENSE-Roboto.txt",
        "https://github.com/storytold/egui",
        "https://github.com/storytold/winit",
        "https://www.sqlite.org/copyright.html",
    ] {
        assert!(record.contains(part), "the record lacks {part:?}");
    }
    for revision in revisions {
        assert!(record.contains(revision), "the record lacks the revision {revision}");
    }
    // Each font has its licence beside it, and no font is there that the record does not name.
    let fonts = root.join("crates").join("fasttagger").join("fonts");
    for font in std::fs::read_dir(&fonts).expect("the fonts are there") {
        let name = font.expect("a font").file_name().to_string_lossy().into_owned();
        let known = ["Roboto-Regular.ttf", "Roboto-Medium.ttf", "LICENSE-Roboto.txt"];
        assert!(known.contains(&name.as_str()), "{name} is not in the record");
    }
    let licence = std::fs::read_to_string(fonts.join("LICENSE-Roboto.txt")).expect("the font's licence");
    assert!(licence.contains("Apache License") && licence.contains("Version 2.0"));
    // The toolkit of before is gone: the window is egui alone.
    assert!(!record.to_lowercase().contains("slint"), "the record names Slint");
    // FastTagger's own licence is the MIT licence.
    let own = std::fs::read_to_string(root.join("LICENSE")).expect("LICENSE is there");
    assert!(own.starts_with("MIT License"));
}

/// The notices of the Rust crates in `THIRD_PARTY_LICENSES` are the ones of this lock file (SPEC.md
/// §18.4, §19 P). `tools/third_party_licenses.py` generates them and writes the hash of `Cargo.lock`
/// into the record, so a changed lock file fails here until the record is regenerated. Every crate
/// that the record lists is in the lock file at that version, carries a licence text in the record,
/// and the crates of FastTagger's metadata code, its store and its window are among them.
#[test]
fn the_third_party_record_is_the_one_of_this_lock_file() {
    use sha2::{Digest, Sha256};
    let root = common::repository_root();
    let record = std::fs::read_to_string(root.join("THIRD_PARTY_LICENSES")).expect("THIRD_PARTY_LICENSES is there");
    let lock_bytes = std::fs::read(root.join("Cargo.lock")).expect("Cargo.lock is there");
    let hash: String = Sha256::digest(&lock_bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert!(
        record.contains(&format!("Cargo.lock sha256: {hash}\n")),
        "Cargo.lock changed: regenerate the record with `python3 -I tools/third_party_licenses.py`"
    );

    // The generated part: the inventory (section 1) and the texts (section 3).
    let begin = record.find("<<<<<<<< GENERATED by").expect("the generated part begins");
    let end = record
        .find("<<<<<<<< END of the generated part")
        .expect("the generated part ends");
    assert!(begin < end);
    let generated = &record[begin..end];
    let inventory_start = generated.find("\n1. The crates in the binary\n").expect("section 1");
    let inventory_end = generated.find("\n2. Crates without a licence file").expect("section 2");
    let texts_start = generated.find("\n3. The licence texts\n").expect("section 3");
    assert!(inventory_start < inventory_end && inventory_end < texts_start);
    let texts = &generated[texts_start..];
    let users: String = texts
        .lines()
        .filter(|line| line.starts_with('[') && line.contains("] used by: "))
        .collect::<Vec<&str>>()
        .join("\n");
    assert!(!users.is_empty(), "no licence text in the record");

    let lock = String::from_utf8(lock_bytes).unwrap();
    let in_lock: BTreeSet<(String, String)> = lock
        .split("[[package]]")
        .skip(1)
        .filter_map(|package| {
            let field = |key: &str| {
                package
                    .lines()
                    .find_map(|line| line.strip_prefix(key)?.strip_prefix(" = \"")?.strip_suffix('"'))
                    .map(str::to_string)
            };
            Some((field("name")?, field("version")?))
        })
        .collect();
    let mut listed = BTreeSet::new();
    for line in generated[inventory_start..inventory_end].lines() {
        let Some(entry) = line.strip_prefix("  ").filter(|entry| entry.contains("  [")) else {
            continue;
        };
        let mut words = entry.split(' ');
        let (name, version) = (words.next().unwrap(), words.next().unwrap());
        assert!(
            in_lock.contains(&(name.to_string(), version.to_string())),
            "{name} {version} is not in Cargo.lock"
        );
        assert!(
            users.contains(&format!("{name} {version}")),
            "{name} {version} has no licence text in the record"
        );
        listed.insert(name);
    }
    for crate_name in [
        "img-parts",
        "kamadak-exif",
        "roxmltree",
        "md-5",
        "rusqlite",
        "libsqlite3-sys",
        "eframe",
        "egui",
        "epaint",
        "egui_glow",
        "winit",
        "sha2",
    ] {
        assert!(listed.contains(crate_name), "{crate_name} is not in the record");
    }
    // A port of ExifTool is not used, whatever its licence says (SPEC.md §1.3).
    for port in ["exif-oxide", "exiftool-rs"] {
        assert!(
            !listed.contains(port) && !in_lock.iter().any(|(name, _)| name == port),
            "{port}"
        );
    }
    // No crate of the toolkit of before is left, in the product or in its tests, and none of egui's own
    // fonts, whose licences are not of the policy.
    for gone in ["slint", "i-slint-", "epaint_default_fonts"] {
        let found = in_lock.iter().find(|(name, _)| name.starts_with(gone));
        assert_eq!(found, None, "{gone}");
    }
}

/// The code of the files of a folder by file name, without their unit tests.
/// Runs `cargo tree -p fasttagger --offline` for a target and edge kinds and returns its stdout.
/// Without the crates of the other platforms downloaded, --offline fails: the message then says
/// so (run `cargo fetch`) instead of showing cargo's raw error.
fn cargo_tree_text(cargo: &std::ffi::OsStr, target: &str, edges: &str) -> String {
    let output = Command::new(cargo)
        .current_dir(common::repository_root())
        .args(["tree", "-p", "fasttagger", "--edges", edges, "--target", target])
        .args(["--prefix", "none", "--locked", "--offline"])
        .output()
        .expect("cargo tree runs");
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        let missing = stderr.contains("--offline")
            || stderr.contains("offline mode")
            || stderr.contains("failed to download")
            || stderr.contains("no matching package");
        assert!(
            !missing,
            "the crates of other platforms are not downloaded: run `cargo fetch` first, then run this test again.\ncargo said: {stderr}"
        );
        panic!("{stderr}");
    }
    String::from_utf8(output.stdout).unwrap()
}

fn modules_of(folder: &str) -> Vec<(String, String)> {
    let mut modules = Vec::new();
    for entry in std::fs::read_dir(common::repository_root().join(folder)).expect("the source folder") {
        let path = entry.expect("a source file").path();
        // A folder here would be code that nobody looks at.
        assert!(path.is_file(), "{} is not a file", path.display());
        let text = std::fs::read_to_string(&path).expect("a source file is readable");
        let code = text.split("#[cfg(test)]\nmod tests {").next().unwrap_or("").to_string();
        let name = path.file_name().and_then(|n| n.to_str()).expect("a file name");
        modules.push((name.to_string(), code));
    }
    modules
}

/// The code of the core's modules by file name, without their tests.
fn core_modules() -> Vec<(String, String)> {
    modules_of("crates/fasttagger-core/src")
}

/// What starts a program, in this code: each place as `file: line`. Lines that are comments do not
/// count.
fn starts_a_program(modules: &[(String, String)]) -> Vec<String> {
    const CALLS: [&str; 12] = [
        "process::Command",
        "Command::new",
        "CommandExt",
        "process::Child",
        "process::Stdio",
        "CreateProcess",
        "ShellExecute",
        "WinExec",
        "posix_spawn",
        "execve",
        "execv(",
        "fork(",
    ];
    lines_with(modules, &CALLS)
}

/// Where this code speaks of ExifTool or Perl, in any capitals.
fn speaks_of_exiftool(modules: &[(String, String)]) -> Vec<String> {
    lines_with(modules, &["exiftool", "perl"])
}

fn lines_with(modules: &[(String, String)], words: &[&str]) -> Vec<String> {
    let mut found = Vec::new();
    for (name, code) in modules {
        for line in code.lines().map(str::trim).filter(|line| !line.starts_with("//")) {
            let lower = line.to_lowercase();
            if words.iter().any(|word| lower.contains(&word.to_lowercase())) {
                found.push(format!("{name}: {line}"));
            }
        }
    }
    found.sort();
    found
}

/// SPEC.md §10.1: the code that ships starts no program for metadata and holds no
/// ExifTool or Perl supervisor, launcher or path. The only programs that it starts are the ones that
/// show a photo in its folder or open it with the default program, when the user asks for that
/// (`crates/fasttagger/src/reveal.rs`): three by their literal names and the shell of
/// Windows, and they are listed here line by line, so that no other comes in unseen. What is left of the name
/// are three texts: the group of a reader's notes, by its documented name; the namespace of the XMP
/// properties that ExifTool writes of itself; and the file of FPT's own commands, which the import
/// detects and keeps inactive (§3.4). That no process is started when photos are read and written is
/// shown by `native_backend.rs::no_process_is_started`.
#[test]
fn the_code_that_ships_starts_no_program_and_holds_nothing_of_exiftool() {
    let root = common::repository_root();
    let mut shipped = Vec::new();
    for folder in ["crates/fasttagger-core/src", "crates/fasttagger/src"] {
        let modules = modules_of(folder);
        assert!(modules.len() > 5, "{folder}");
        shipped.extend(modules);
    }
    // Nothing runs when FastTagger is built.
    for package in ["crates/fasttagger-core", "crates/fasttagger"] {
        assert!(!root.join(package).join("build.rs").exists(), "{package}");
        let manifest = std::fs::read_to_string(root.join(package).join("Cargo.toml")).expect("the manifest");
        assert!(
            !manifest.contains("[build-dependencies]") && !manifest.contains("\nbuild ="),
            "{package}"
        );
    }

    assert_eq!(
        starts_a_program(&shipped),
        [
            "reveal.rs: Program::DbusSend => std::process::Command::new(\"dbus-send\"),",
            "reveal.rs: Program::Open => std::process::Command::new(\"open\"),",
            "reveal.rs: Program::XdgOpen => std::process::Command::new(\"xdg-open\"),",
            "reveal.rs: ShellExecuteW(",
            "reveal.rs: fn command(self) -> std::process::Command {",
            "reveal.rs: use std::process::Stdio;",
            "reveal.rs: use windows::Win32::UI::Shell::{ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems, ShellExecuteW};",
        ]
    );
    assert_eq!(
        speaks_of_exiftool(&shipped),
        [
            "import.rs: \"exiftool.txt\",",
            "model.rs: pub const NOTES: &str = \"ExifTool\";",
            "xmp.rs: (\"http://ns.exiftool.org/1.0/\", \"XMP-et\"),",
        ]
    );
    // The two fonts are compiled in, and nothing else: nothing from the folder of the pinned runtime.
    assert_eq!(
        lines_with(&shipped, &["include_str!", "include_bytes!"]),
        [
            "theme.rs: (\"Roboto Medium\", include_bytes!(\"../fonts/Roboto-Medium.ttf\")),",
            "theme.rs: (\"Roboto\", include_bytes!(\"../fonts/Roboto-Regular.ttf\")),",
        ]
    );
    // The app opens its engine with the product's backend, and has no switch to another one.
    let app = modules_of("crates/fasttagger/src");
    assert_eq!(
        lines_with(&app, &["with_backend", "MetadataBackend"]),
        Vec::<String>::new()
    );
    // Once for the window, and once for whoever asks without one.
    assert_eq!(lines_with(&app, &["Engine::open("]).len(), 2);
    // The control: the same questions find the supervisor and the launcher where they are now.
    let oracle = modules_of("crates/fasttagger-core/tests/oracle");
    assert!(!starts_a_program(&oracle).is_empty());
    assert!(speaks_of_exiftool(&oracle).len() > 50);
    assert!(!lines_with(&oracle, &["include_str!"]).is_empty());

    // And nobody brings it along: no crate of the product is a port of ExifTool or runs it.
    let Some(cargo) = std::env::var_os("CARGO") else {
        common::report("CRATES OF THE PRODUCT NOT_RUN: this test was not started by cargo");
        return;
    };
    let text = cargo_tree_text(&cargo, "all", "normal,build");
    let crates: BTreeSet<&str> = text.lines().filter_map(|line| line.split(' ').next()).collect();
    assert!(crates.contains("fasttagger-core") && crates.contains("kamadak-exif"));
    for of_exiftool in ["exiftool", "exif-oxide", "perl"] {
        let found: Vec<&&str> = crates.iter().filter(|name| name.contains(of_exiftool)).collect();
        assert!(found.is_empty(), "{found:?}");
    }
    common::report(&format!(
        "SHIPPED CODE CHECK RUN: {} files and {} crates, no program is started and nothing is ExifTool's",
        shipped.len(),
        crates.len()
    ));
}

/// SPEC.md §10.2 "Independence": the JpegInspector, with the comparison inside the containers, has
/// readings of its own. Of the project's modules it knows errors and plans only.
#[test]
fn the_inspector_shares_no_code_with_the_readers_and_the_writers() {
    let modules = core_modules();
    let (_, code) = modules.iter().find(|(name, _)| name == "jpeg.rs").expect("jpeg.rs");
    let used: BTreeSet<&str> = code
        .split("crate::")
        .skip(1)
        .filter_map(|rest| rest.split(|c: char| !c.is_ascii_alphanumeric() && c != '_').next())
        .collect();
    assert_eq!(used, BTreeSet::from(["model", "plan"]));
    for library in ["roxmltree", "img_parts", "exif::", "super::"] {
        assert!(!code.contains(library), "jpeg.rs uses {library}");
    }
}

/// SPEC.md §9.3: the comparison inside the containers is off for the backend that rewrites
/// whole packets, which only the oracle of the tests is, and nobody else can turn it off. The
/// trait's default is on, and no backend of the product changes it.
#[test]
fn only_the_oracle_says_that_it_rewrites_whole_packets() {
    let (product, oracle) = (core_modules(), modules_of("crates/fasttagger-core/tests/oracle"));
    let modules: Vec<(String, String)> = product.iter().chain(&oracle).cloned().collect();
    let who = |text: &str| -> Vec<&str> {
        let found = modules.iter().filter(|(_, code)| code.contains(text));
        let mut names: Vec<&str> = found.map(|(name, _)| name.as_str()).collect();
        names.sort_unstable();
        names
    };
    assert_eq!(who("fn rewrites_whole_packets"), ["commit.rs", "exiftool.rs"]);
    assert_eq!(who("rewrites_whole_packets()"), ["commit.rs"]);
    // The product has one backend, and the engine opens with it.
    let of_the_product = product
        .iter()
        .filter(|(_, code)| code.contains("impl MetadataBackend for"));
    let names: Vec<&str> = of_the_product.map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["native.rs"]);
    let (_, coordinator) = modules.iter().find(|(name, _)| name == "commit.rs").expect("commit.rs");
    let default = "fn rewrites_whole_packets(&self) -> Option<String> {\n        None\n    }";
    assert_eq!(coordinator.matches(default).count(), 1);
    // The transaction asks once, and compares the inside for every backend that says nothing, with
    // the bytes that the photo was planned from.
    for text in [
        "let whole_packets = ctx.backend.rewrites_whole_packets();",
        "if whole_packets.is_none() {",
        "violations.extend(inspect::compare_inside(\n            (&facts.structure, &source_bytes),",
    ] {
        assert_eq!(coordinator.matches(text).count(), 1, "{text}");
    }
}

/// SPEC.md §4.3, §14.1: what an entry of a folder listing is (a file, a folder, a link)
/// is asked of the entry itself without following a link (`DirEntry::metadata`, which is `lstat` on
/// Unix, or `fsops::identity`), never taken from the type that the listing gives with its name
/// (`DirEntry::file_type`, the `d_type` of Unix): a Mac's SMB client gives a link the type of a plain
/// file, and no file system of this computer can be made to do that in a test. The browser's
/// listing alone keeps the listing's type, where it decides nothing that is removed, restored, counted
/// or indexed and where asking each photo would cost a `stat` (SPEC.md §11.1): it narrows the entries
/// that are asked whether they are folders, and it marks links in the grid, a mark that the panel,
/// staging and the write do not use. The places of the tree of folders (SPEC.md §3.2) keep it too:
/// the volumes and shares in the folders that the system mounts them in, where a `stat` of a share that
/// does not answer would wait for it, and where the type only shows a place. The last line is the type
/// that `symlink_metadata` gave.
#[test]
fn no_decision_takes_the_type_that_a_folder_listing_gives() {
    let mut shipped = core_modules();
    shipped.extend(modules_of("crates/fasttagger/src"));
    assert_eq!(
        lines_with(&shipped, &["file_type("]),
        [
            "thumbs.rs: if entry.file_name().to_string_lossy().starts_with('.') || !entry.file_type().is_ok_and(|kind| kind.is_dir()) {",
            "thumbs.rs: let Ok(kind) = entry.file_type() else {",
            "thumbs.rs: let Ok(kind) = entry.file_type() else { continue };",
            "thumbs.rs: let browse_only = if meta.file_type().is_symlink() {",
        ]
    );
    // The control: the same question finds the listing's type where the oracle's runtime is copied.
    assert!(!lines_with(&modules_of("crates/fasttagger-core/tests/oracle"), &["file_type("]).is_empty());
}

/// Photos, screenshots, icons, raw files and sidecars: none of these may be tracked.
const FORBIDDEN_EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "jpe", "jfif", "png", "gif", "bmp", "tif", "tiff", "heic", "heif", "avif", "webp", "jxl", "psd",
    "svg", "ico", "icns", "xmp", "dng", "cr2", "cr3", "nef", "arw", "orf", "rw2", "raf", "pef", "srw", "mp4", "mov",
];

/// The one exception (SPEC.md §17.8): the showcase screenshots of the real window, PNG files
/// directly in this folder.
const SHOWCASE: &str = "docs/showcase/";

/// Whether a tracked path is one of the showcase screenshots: a `.png` directly in `SHOWCASE`.
/// Only the lower-case extension, as `.gitignore` lets only that one through.
fn is_showcase_screenshot(path: &str) -> bool {
    path.strip_prefix(SHOWCASE)
        .is_some_and(|name| !name.contains('/') && name.ends_with(".png"))
}

#[test]
fn only_png_files_directly_in_the_showcase_are_excepted() {
    assert!(is_showcase_screenshot("docs/showcase/browse-dark.png"));
    for path in [
        "docs/showcase/photo.jpg",
        "docs/showcase/inner/browse-dark.png",
        "docs/browse-dark.png",
        "crates/docs/showcase/browse-dark.png",
        "docs/showcase/browse-dark.png.xmp",
        "docs/showcase/browse-dark.PNG",
    ] {
        assert!(!is_showcase_screenshot(path), "{path}");
    }
}

#[test]
fn no_image_or_sidecar_file_is_tracked() {
    let root = common::repository_root();
    let listed = Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["ls-files", "-z"])
        .output();
    let listed = match listed {
        Ok(output) if output.status.success() => output.stdout,
        _ => {
            // A source archive without git has no index to check.
            common::report("TRACKED-FILE CHECK NOT_RUN: this is not a git checkout");
            return;
        }
    };
    let paths: Vec<String> = listed
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .collect();
    assert!(
        paths.iter().any(|p| p == "Cargo.toml"),
        "git lists the repository's files"
    );
    let offenders: Vec<&String> = paths
        .iter()
        .filter(|path| !is_showcase_screenshot(path))
        .filter(|path| {
            let name = path.rsplit('/').next().unwrap_or(path);
            name.rsplit_once('.')
                .is_some_and(|(_, e)| FORBIDDEN_EXTENSIONS.contains(&e.to_lowercase().as_str()))
        })
        .collect();
    assert!(
        offenders.is_empty(),
        "image or sidecar files are tracked: {offenders:?}"
    );
    common::report(&format!(
        "TRACKED-FILE CHECK RUN: {} tracked files, none is an image or a sidecar but the {} showcase screenshots",
        paths.len(),
        paths.iter().filter(|path| is_showcase_screenshot(path)).count()
    ));
}

/// The product has no server that the window could be used through, and nothing of its tests; and on
/// the platforms of a release it has no async runtime (SPEC.md §1.4). What only tests use does not count.
/// (On Linux, which is best-effort, the screen reader's D-Bus connection and the dialogs bring one.)
#[test]
fn the_product_has_no_server_no_test_library_and_no_async_runtime() {
    let Some(cargo) = std::env::var_os("CARGO") else {
        common::report("PRODUCT CRATES CHECK NOT_RUN: this test was not started by cargo");
        return;
    };
    let tree = |target: &str, edges: &str| {
        let text = cargo_tree_text(&cargo, target, edges);
        text.lines()
            .filter_map(|line| line.split(' ').next().map(String::from))
            .collect::<BTreeSet<String>>()
    };
    let linux = "x86_64-unknown-linux-gnu";
    for target in ["x86_64-pc-windows-msvc", "aarch64-apple-darwin"] {
        let product = tree(target, "normal,build");
        assert!(product.contains("eframe") && product.contains("glow"), "{target}");
        for runtime in ["tokio", "async-executor", "async-io", "async-net", "smol", "zbus"] {
            assert!(!product.contains(runtime), "{target} has {runtime}");
        }
    }
    let product = tree("all", "normal,build");
    for other in ["egui_kittest", "kittest", "httparse", "prost", "hyper", "async-net"] {
        assert!(!product.contains(other), "the product has {other}");
    }
    // The same question finds them where they are.
    assert!(tree(linux, "normal,build").contains("async-executor"));
    assert!(tree(linux, "normal,build,dev").contains("egui_kittest"));
    common::report("PRODUCT CRATES CHECK RUN: no server, no test library, and no async runtime in a release");
}

/// SPEC.md §16 decides what an agent may change. What can be asked without a
/// window (SPEC.md §16) calls these functions of the core and no others: they read, change
/// pending changes, write what is pending, restore, carry out the decisions of the Recovery view, save
/// fields and settings, import a settings export and update the index. Removing retained originals stays
/// refused to an agent.
#[test]
fn what_is_asked_without_a_window_is_what_agent_access_allows() {
    let modules = modules_of("crates/fasttagger/src");
    let (_, code) = modules.iter().find(|(name, _)| name == "agent.rs").expect("agent.rs");
    // As one line, without comments: a call may go over several lines.
    let lines = code.lines().map(str::trim).filter(|line| !line.starts_with("//"));
    let code: String = lines.flat_map(str::split_whitespace).collect();
    let called = |on: &str| -> BTreeSet<String> {
        let names = code.split(on).skip(1);
        let name = |rest: &str| -> String {
            let name = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_');
            name.collect()
        };
        names.map(name).collect()
    };
    let expected = |names: &[&str]| -> BTreeSet<String> { names.iter().map(|name| name.to_string()).collect() };
    let engine = called("engine.");
    assert_eq!(
        engine,
        expected(&[
            "all_metadata",
            "clean_staging",
            "configured",
            "discard",
            "find",
            "import_report",
            "index_status",
            "inventory",
            "kept_searches",
            "keyword_files",
            "keywords_in",
            "library",
            "only_keywords",
            "pending",
            "recover_api_backup",
            "recovery_items",
            "refresh_configuration",
            "replace_pending",
            "resolve",
            "restorable_batch_of",
            "restore_batch_of",
            "restore_last_write",
            "retained",
            "retained_folders",
            "review_of",
            "save_configured",
            "set_staged_by",
            "settings",
            "space_estimate_of",
            "stage",
            "stage_actions",
            "store",
            "suggestions",
            "update_index",
            "view_selection",
            "write_of",
        ])
    );
    // What stays refused to an agent, by its name, and what writes without the folders' reach or the
    // window's checks.
    for withheld in [
        "remove_retained",
        "remove_replaced",
        "save_configuration",
        "save_import",
        "add_suggestions",
        "save_search",
        "delete_saved_search",
        "rotate",
        "file_operation",
        "recover",
        "write",
        "restore_batch",
    ] {
        assert!(!engine.contains(withheld), "{withheld}");
    }
    assert_eq!(called("store()."), expected(&["data_version"]));
    assert_eq!(
        called("import::"),
        expected(&["", "apply", "changes", "fpt_folder", "preview"])
    );
    // The settings file of portable use is read and written as the window's start does it.
    assert_eq!(called("worker::"), expected(&["settings_at_start"]));
    assert_eq!(called("portable::"), expected(&["file_beside"]));
    assert_eq!(called("engine::"), expected(&["", "read_keyword_file"]));
    assert_eq!(called("thumbs::"), expected(&["is_photo_name", "list_folder"]));
    assert_eq!(called("std::fs::"), expected(&["metadata"]));
    // The decision of the Recovery view is named by its type; no function of the commit is called.
    assert_eq!(called("commit::"), expected(&["Resolution"]));
    for of_the_core in ["files::", "fsops::", "Store::", "Index::", "File::", "OpenOptions"] {
        assert!(!code.contains(of_the_core), "{of_the_core}");
    }
    // Under no other name, and what asks for it calls nothing of the core but that.
    assert!(!code.contains("engine()") && !code.contains("pubengine:"));
    for (name, code) in modules.iter().filter(|(name, _)| name == "mcp.rs" || name == "cli.rs") {
        assert!(!code.contains("fasttagger_core"), "{name}");
    }
}

/// The window's MCP server (SPEC.md §12.4) is in a `ui-test` build and in
/// no other: a build without the feature, and so every release build, opens no port. That a `ui-test`
/// build has it, and only on the loopback address, is seen on the process in `window_mcp.rs`. The server
/// for agents is of every build, and is reached by its standard input alone (`agent.rs` of the app).
#[test]
fn only_a_ui_test_build_has_the_mcp_server() {
    let root = common::repository_root();
    // The feature is there, off by default, and only its tests ask for it.
    let manifest = std::fs::read_to_string(root.join("crates/fasttagger/Cargo.toml")).expect("the manifest");
    let features = manifest.split("\n[features]\n").nth(1).expect("the features");
    let features = features.split("\n[").next().unwrap();
    assert!(features.lines().any(|line| line.starts_with("ui-test = ")));
    assert!(!features.lines().any(|line| line.starts_with("default")), "{features}");
    // The modules of the server are in no other build.
    let library = std::fs::read_to_string(root.join("crates/fasttagger/src/lib.rs")).expect("the library");
    let behind = |condition: &str, module: &str| library.contains(&format!("#[cfg({condition})]\npub mod {module};\n"));
    assert!(behind("any(test, feature = \"ui-test\")", "mcp_http"), "{library}");
    assert!(behind("any(test, feature = \"ui-test\")", "headless"), "{library}");
    assert!(behind("feature = \"ui-test\"", "window_mcp"), "{library}");
    // Nor is what keeps such a build on disposable photos.
    assert!(behind("any(test, feature = \"ui-test\")", "ui_test"), "{library}");
    // No code that ships listens or connects.
    let mut shipped = Vec::new();
    for folder in ["crates/fasttagger-core/src", "crates/fasttagger/src"] {
        shipped.extend(modules_of(folder));
    }
    let server: Vec<_> = shipped.extract_if(.., |(file, _)| file == "mcp_http.rs").collect();
    assert!(shipped.iter().any(|(file, _)| file == "mcp.rs"));
    assert!(shipped.iter().any(|(file, _)| file == "ui_test.rs"));
    let network = ["TcpListener", "TcpStream", "UdpSocket", "std::net"];
    assert_eq!(lines_with(&shipped, &network), Vec::<String>::new());
    // And the server takes a port of the loopback address alone.
    assert_eq!(
        lines_with(&server, &["bind(", "0.0.0.0", "unspecified", "Ipv6"]),
        [
            "mcp_http.rs: TcpListener::bind((Ipv4Addr::LOCALHOST, port))",
            "mcp_http.rs: pub fn bind(port: u16) -> std::io::Result<Port> {"
        ]
    );
    common::report("MCP SERVER CHECK RUN: a build without ui-test has no MCP server, and no code that listens");
}
