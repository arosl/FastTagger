#!/usr/bin/env python3
"""tools/release_manifest.py: the manifest of a release (SPEC.md §18.3).

Usage:
  python3 -I tools/release_manifest.py mac-signing --app FastTagger.app --out FILE
  python3 -I tools/release_manifest.py make --version X.Y.Z --commit SHA --run-id N
                                       --assets DIR --parts DIR [--root DIR] [--out FILE]
  python3 -I tools/release_manifest.py check --version X.Y.Z --assets DIR

The release workflow (.github/workflows/release.yml) runs these:

  mac-signing  on the macOS runner: asks codesign, stapler and spctl what they say of the finished app
               and writes the answer to FILE. (The Windows job writes its own record with
               Get-AuthenticodeSignature.)
  make         on the release runner: joins what each build job uploaded (DIR/parts-windows-x64 and
               DIR/parts-macos-arm64, each with selftest.json and signing.json) with the toolchain, the
               commit, the version and the SHA-256 of the four assets in DIR, and writes
               DIR/fasttagger-X.Y.Z-manifest.json. Nothing there is replaced.
  check        reads the manifest in DIR again and compares it with the files: DIR holds the four assets
               and the manifest and nothing else, and every size and SHA-256 in the manifest is the
               file's.

A manifest is refused, and so the release stops, when a platform's part is missing, when a self-test
did not pass on every check or says another version or platform, when a signing record is not one of
the states that FastTagger ships (Windows: a valid signature or none; macOS: ad hoc or Developer ID,
and "notarized" only with a valid stapled ticket and Gatekeeper's word), or when an asset's .sha256 file
does not say the hash of its zip.

Only the standard library (Python 3.11 or later, for tomllib).

Exit: 0 done; 1 a check failed; 2 usage.
"""

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
import tomllib

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
FORMAT = 1

# The platform ids are the ones of `fasttagger --selftest` (engine::platform_id). Each build job uploads
# part (selftest.json, signing.json) as an artifact of the name in "part".
PLATFORMS = {
    "windows-x64": {"part": "parts-windows-x64", "zip": "fasttagger-{v}-windows-x64.zip"},
    "macos-arm64": {"part": "parts-macos-arm64", "zip": "FastTagger-{v}-macos.zip"},
}
WINDOWS_STATES = ("Valid", "NotSigned")
NOTARIZED_SOURCE = "source=Notarized Developer ID"


class Refused(Exception):
    """A check failed: the message says which."""


def sha256_of(path):
    digest = hashlib.sha256()
    with open(path, "rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def read_json(path, what):
    try:
        with open(path, encoding="utf-8-sig") as f:  # PowerShell may write a byte order mark
            return json.load(f)
    except FileNotFoundError:
        raise Refused(f"{what} is missing: {path}") from None
    except (OSError, ValueError) as e:
        raise Refused(f"{what} cannot be read ({path}): {e}") from None


def manifest_name(version):
    return f"fasttagger-{version}-manifest.json"


def asset_names(version):
    names = []
    for platform in PLATFORMS.values():
        zipped = platform["zip"].format(v=version)
        names += [zipped, zipped + ".sha256"]
    return names


def need(condition, message):
    if not condition:
        raise Refused(message)


def check_selftest(platform, version, data):
    """The self-test of `--selftest --json` must say pass, for this version and this platform."""
    need(isinstance(data, dict) and isinstance(data.get("report"), dict), f"{platform}: the self-test JSON has no report")
    report = data["report"]
    checks = report.get("checks")
    need(isinstance(checks, list) and checks, f"{platform}: the self-test ran no check")
    failed = [c.get("name") for c in checks if not isinstance(c, dict) or c.get("result") != "PASS"]
    need(not failed, f"{platform}: the self-test has checks that are not PASS: {failed}")
    need(data.get("passed") is True, f"{platform}: the self-test does not say passed")
    need(report.get("app_version") == version, f"{platform}: the self-test is of version {report.get('app_version')}, not {version}")
    need(report.get("platform") == platform, f"{platform}: the self-test ran on {report.get('platform')}")
    backend = report.get("backend")
    need(isinstance(backend, dict) and backend.get("name") and backend.get("version"), f"{platform}: the self-test names no metadata backend")


def check_windows_signing(data):
    need(isinstance(data, dict), "windows-x64: the signing record is not an object")
    status, signer = data.get("status"), data.get("signer")
    need(status in WINDOWS_STATES, f"windows-x64: the Authenticode status is {status!r}, not one of {WINDOWS_STATES}")
    if status == "Valid":
        need(isinstance(signer, str) and signer, "windows-x64: a valid signature without a signer")
    else:
        need(signer is None, "windows-x64: an unsigned program with a signer")


def check_macos_signing(data):
    need(isinstance(data, dict), "macos-arm64: the signing record is not an object")
    kind, notarized, authority = data.get("kind"), data.get("notarized"), data.get("authority")
    need(kind in ("ad-hoc", "developer-id"), f"macos-arm64: the app is signed as {kind!r}, neither ad hoc nor Developer ID")
    need(isinstance(notarized, bool) and isinstance(authority, list), "macos-arm64: the signing record is incomplete")
    if kind == "ad-hoc":
        need(not authority and not notarized, "macos-arm64: an ad hoc signature with an authority or a ticket")
    else:
        need(authority and authority[0].startswith("Developer ID Application:"), f"macos-arm64: the authority is {authority}")
    if notarized:
        spctl = data.get("spctl")
        need(data.get("stapler_valid") is True, "macos-arm64: notarized without a valid stapled ticket")
        need(isinstance(spctl, dict) and spctl.get("exit") == 0 and NOTARIZED_SOURCE in str(spctl.get("output")),
             "macos-arm64: notarized, but Gatekeeper does not say 'Notarized Developer ID'")


SIGNING_CHECKS = {"windows-x64": check_windows_signing, "macos-arm64": check_macos_signing}


def check_platform(platform, version, section):
    """The checks of one platform of the manifest; make and check run the same ones."""
    need(isinstance(section, dict), f"{platform}: missing in the manifest")
    check_selftest(platform, version, section.get("selftest"))
    SIGNING_CHECKS[platform](section.get("signing"))


def asset_entries(directory, version):
    """Name, size and SHA-256 of the four assets; each .sha256 file must say the hash of its zip."""
    entries = []
    for name in asset_names(version):
        path = os.path.join(directory, name)
        need(os.path.isfile(path), f"the asset {name} is missing in {directory}")
        entries.append({"name": name, "size": os.path.getsize(path), "sha256": sha256_of(path)})
    for entry in entries:
        if entry["name"].endswith(".sha256"):
            continue
        with open(os.path.join(directory, entry["name"] + ".sha256"), encoding="utf-8") as f:
            said = f.read().split()
        need(said == [entry["sha256"], entry["name"]] or said == [entry["sha256"], "*" + entry["name"]],
             f"{entry['name']}.sha256 does not say the SHA-256 of {entry['name']}")
    return entries


def make(args):
    version = args.version
    need(re.fullmatch(r"[0-9a-f]{40}", args.commit), f"the commit is not 40 hexadecimal digits: {args.commit!r}")
    need(re.fullmatch(r"[0-9]+", args.run_id), f"the run id is not a number: {args.run_id!r}")
    out = args.out or os.path.join(args.assets, manifest_name(version))
    need(not os.path.exists(out), f"{out} is there already")
    with open(os.path.join(args.root, "rust-toolchain.toml"), "rb") as f:
        toolchain = tomllib.load(f)["toolchain"]
    platforms = {}
    for platform, info in PLATFORMS.items():
        part = os.path.join(args.parts, info["part"])
        section = {
            "asset": info["zip"].format(v=version),
            "selftest": read_json(os.path.join(part, "selftest.json"), f"{platform}: the self-test JSON"),
            "signing": read_json(os.path.join(part, "signing.json"), f"{platform}: the signing record"),
        }
        check_platform(platform, version, section)
        section["backend"] = section["selftest"]["report"]["backend"]
        platforms[platform] = section
    manifest = {
        "format": FORMAT,
        "version": version,
        "tag": f"v{version}",
        "commit": args.commit,
        "run": args.run_id,
        "toolchain": {
            "rust": toolchain["channel"],
            "cargo_lock_sha256": sha256_of(os.path.join(args.root, "Cargo.lock")),
        },
        "assets": asset_entries(args.assets, version),
        "platforms": platforms,
    }
    with open(out, "x", encoding="utf-8") as f:
        json.dump(manifest, f, indent=2)
        f.write("\n")
    print(f"release_manifest: {out}")


def check(args):
    version = args.version
    path = os.path.join(args.assets, manifest_name(version))
    manifest = read_json(path, "the manifest")
    need(manifest.get("format") == FORMAT and manifest.get("version") == version
         and manifest.get("tag") == f"v{version}", "the manifest is of another format or version")
    need(manifest.get("assets") == asset_entries(args.assets, version), "the assets are not what the manifest says")
    listed = sorted(os.listdir(args.assets))
    need(listed == sorted(asset_names(version) + [manifest_name(version)]), f"the files are: {listed}")
    platforms = manifest.get("platforms")
    need(isinstance(platforms, dict) and sorted(platforms) == sorted(PLATFORMS), "the manifest names other platforms")
    for platform in PLATFORMS:
        check_platform(platform, version, platforms[platform])
    print(f"release_manifest: {path} agrees with the assets")


def parse_codesign(text):
    """What `codesign -dvv` says (it writes to stderr): the identifier, team, signature and authorities."""
    lines = [line.partition("=") for line in text.splitlines() if "=" in line]

    def first(key):
        return next((v for k, _, v in lines if k == key), None)

    team = first("TeamIdentifier")
    return {
        "identifier": first("Identifier"),
        "team_identifier": None if team in (None, "not set") else team,
        "adhoc": first("Signature") == "adhoc",
        "authority": [v for k, _, v in lines if k == "Authority"],
    }


def run(command):
    done = subprocess.run(command, capture_output=True, text=True, timeout=300, check=False)
    return done.returncode, (done.stdout + done.stderr).strip()


def mac_signing(args):
    code, said = run(["codesign", "-dvv", args.app])
    need(code == 0, f"codesign cannot read {args.app}: {said}")
    signature = parse_codesign(said)
    # An ad hoc app has no ticket and Gatekeeper refuses it: both answers are recorded, not required.
    stapler_code, stapler_said = run(["xcrun", "stapler", "validate", args.app])
    spctl_code, spctl_said = run(["spctl", "--assess", "--type", "execute", "--verbose=2", args.app])
    record = {
        "tool": "codesign -dvv, xcrun stapler validate, spctl --assess",
        "kind": "ad-hoc" if signature["adhoc"] else "developer-id" if signature["authority"] else "unsigned",
        "identifier": signature["identifier"],
        "team_identifier": signature["team_identifier"],
        "authority": [] if signature["adhoc"] else signature["authority"],
        "stapler_valid": stapler_code == 0,
        "spctl": {"exit": spctl_code, "output": spctl_said},
        "notarized": stapler_code == 0 and spctl_code == 0 and NOTARIZED_SOURCE in spctl_said,
    }
    with open(args.out, "w", encoding="utf-8") as f:
        json.dump(record, f, indent=2)
        f.write("\n")
    print(f"release_manifest: {args.app} is {record['kind']}, notarized: {record['notarized']}")
    if stapler_said and stapler_code != 0:
        print(f"release_manifest: stapler says: {stapler_said}")


def main(argv):
    parser = argparse.ArgumentParser(description="The manifest of a release.")
    sub = parser.add_subparsers(dest="command", required=True)
    p = sub.add_parser("mac-signing")
    p.add_argument("--app", required=True)
    p.add_argument("--out", required=True)
    p.set_defaults(run=mac_signing)
    p = sub.add_parser("make")
    p.add_argument("--version", required=True)
    p.add_argument("--commit", required=True)
    p.add_argument("--run-id", required=True)
    p.add_argument("--assets", required=True)
    p.add_argument("--parts", required=True)
    p.add_argument("--root", default=ROOT)
    p.add_argument("--out")
    p.set_defaults(run=make)
    p = sub.add_parser("check")
    p.add_argument("--version", required=True)
    p.add_argument("--assets", required=True)
    p.set_defaults(run=check)
    args = parser.parse_args(argv)
    try:
        args.run(args)
    except Refused as e:
        print(f"release_manifest: {e}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
