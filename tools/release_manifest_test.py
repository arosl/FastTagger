#!/usr/bin/env python3
"""tools/release_manifest_test.py: tests of tools/release_manifest.py with stand-in release files.

Usage: python3 -I tools/release_manifest_test.py

It makes the files that the release job gets (zips, their .sha256 files, and the parts of both build
jobs) in a temporary folder, makes the manifest, and checks that it is made for the good set and refused
for each fault. Nothing here needs a Mac, a Windows machine or the network.
"""

import hashlib
import json
import os
import shutil
import sys
import tempfile
import unittest
import zipfile

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import release_manifest as rm

VERSION = "1.2.3"
COMMIT = "0123456789abcdef0123456789abcdef01234567"


def selftest(platform, **changes):
    report = {
        "app_version": VERSION,
        "backend": {"name": "native", "version": "1"},
        "platform": platform,
        "checks": [{"name": "state", "result": "PASS", "detail": "ok"}, {"name": "write", "result": "PASS", "detail": "ok"}],
    }
    report.update(changes)
    return {"passed": True, "report": report}


WINDOWS_SIGNED = {"tool": "Get-AuthenticodeSignature", "status": "Valid", "status_message": "", "signer": "CN=Someone"}
WINDOWS_UNSIGNED = {"tool": "Get-AuthenticodeSignature", "status": "NotSigned", "status_message": "", "signer": None}
MAC_ADHOC = {"kind": "ad-hoc", "notarized": False, "authority": [], "stapler_valid": False, "spctl": {"exit": 3, "output": "rejected"}}
MAC_NOTARIZED = {
    "kind": "developer-id",
    "notarized": True,
    "authority": ["Developer ID Application: Someone (TEAM)", "Apple Root CA"],
    "stapler_valid": True,
    "spctl": {"exit": 0, "output": "accepted\nsource=Notarized Developer ID"},
}


def write_json(path, data):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as f:
        json.dump(data, f)


class Set:
    """A good release set in a temporary folder."""

    def __init__(self, test):
        self.dir = tempfile.mkdtemp(prefix="release_manifest_test_")
        test.addCleanup(shutil.rmtree, self.dir)
        self.assets = os.path.join(self.dir, "assets")
        self.parts = os.path.join(self.dir, "parts")
        self.root = os.path.join(self.dir, "root")
        os.makedirs(self.assets)
        os.makedirs(self.root)
        with open(os.path.join(self.root, "rust-toolchain.toml"), "w") as f:
            f.write('[toolchain]\nchannel = "9.9.9"\n')
        with open(os.path.join(self.root, "Cargo.lock"), "w") as f:
            f.write("# lock\n")
        for platform, info in rm.PLATFORMS.items():
            name = info["zip"].format(v=VERSION)
            with zipfile.ZipFile(os.path.join(self.assets, name), "w") as z:
                z.writestr("program", platform)
            with open(os.path.join(self.assets, name), "rb") as f:
                digest = hashlib.sha256(f.read()).hexdigest()
            with open(os.path.join(self.assets, name + ".sha256"), "w") as f:
                f.write(f"{digest}  {name}\n")
        self.put("windows-x64", selftest("windows-x64"), WINDOWS_SIGNED)
        self.put("macos-arm64", selftest("macos-arm64"), MAC_NOTARIZED)

    def put(self, platform, tested, signing):
        part = os.path.join(self.parts, rm.PLATFORMS[platform]["part"])
        write_json(os.path.join(part, "selftest.json"), tested)
        write_json(os.path.join(part, "signing.json"), signing)

    def args(self, *more):
        return ["make", "--version", VERSION, "--commit", COMMIT, "--run-id", "42", "--assets", self.assets,
                "--parts", self.parts, "--root", self.root, *more]

    def manifest(self):
        return os.path.join(self.assets, rm.manifest_name(VERSION))


class ReleaseManifest(unittest.TestCase):
    def test_a_good_set_makes_a_manifest_that_checks(self):
        s = Set(self)
        self.assertEqual(rm.main(s.args()), 0)
        self.assertEqual(rm.main(["check", "--version", VERSION, "--assets", s.assets]), 0)
        with open(s.manifest()) as f:
            manifest = json.load(f)
        self.assertEqual(manifest["toolchain"]["rust"], "9.9.9")
        self.assertEqual(manifest["commit"], COMMIT)
        self.assertEqual([a["name"] for a in manifest["assets"]], rm.asset_names(VERSION))
        self.assertEqual(manifest["platforms"]["macos-arm64"]["backend"]["name"], "native")
        s2 = Set(self)
        s2.put("windows-x64", selftest("windows-x64"), WINDOWS_UNSIGNED)
        s2.put("macos-arm64", selftest("macos-arm64"), MAC_ADHOC)
        self.assertEqual(rm.main(s2.args()), 0, "unsigned and ad hoc builds are allowed, and recorded")

    def test_a_missing_part_is_refused(self):
        for platform in rm.PLATFORMS:
            for name in ("selftest.json", "signing.json"):
                s = Set(self)
                os.remove(os.path.join(s.parts, rm.PLATFORMS[platform]["part"], name))
                self.assertEqual(rm.main(s.args()), 1, f"{platform} without {name}")
                self.assertFalse(os.path.exists(s.manifest()))
        s = Set(self)
        shutil.rmtree(os.path.join(s.parts, rm.PLATFORMS["macos-arm64"]["part"]))
        self.assertEqual(rm.main(s.args()), 1, "a platform without its report")

    def test_a_self_test_that_is_not_a_clean_pass_is_refused(self):
        faults = {
            "a failed check": selftest("windows-x64", checks=[{"name": "write", "result": "FAIL", "detail": ""}]),
            "a check not run": selftest("windows-x64", checks=[{"name": "write", "result": "NOT_RUN", "detail": ""}]),
            "no checks": selftest("windows-x64", checks=[]),
            "another version": selftest("windows-x64", app_version="1.2.4"),
            "another platform": selftest("macos-arm64"),
        }
        for what, tested in faults.items():
            s = Set(self)
            s.put("windows-x64", tested, WINDOWS_SIGNED)
            self.assertEqual(rm.main(s.args()), 1, what)
        s = Set(self)
        tested = selftest("windows-x64")
        tested["passed"] = False
        s.put("windows-x64", tested, WINDOWS_SIGNED)
        self.assertEqual(rm.main(s.args()), 1, "passed: false")

    def test_a_signing_record_that_is_not_shipped_is_refused(self):
        windows = {
            "a broken signature": dict(WINDOWS_SIGNED, status="HashMismatch"),
            "valid without a signer": dict(WINDOWS_SIGNED, signer=None),
            "not signed with a signer": dict(WINDOWS_UNSIGNED, signer="CN=Someone"),
        }
        for what, record in windows.items():
            s = Set(self)
            s.put("windows-x64", selftest("windows-x64"), record)
            self.assertEqual(rm.main(s.args()), 1, what)
        mac = {
            "notarized without a ticket": dict(MAC_NOTARIZED, stapler_valid=False),
            "notarized without Gatekeeper": dict(MAC_NOTARIZED, spctl={"exit": 3, "output": "rejected"}),
            "ad hoc and notarized": dict(MAC_ADHOC, notarized=True),
            "unsigned": dict(MAC_ADHOC, kind="unsigned"),
            "another authority": dict(MAC_NOTARIZED, authority=["Apple Development: Someone"]),
        }
        for what, record in mac.items():
            s = Set(self)
            s.put("macos-arm64", selftest("macos-arm64"), record)
            self.assertEqual(rm.main(s.args()), 1, what)

    def test_the_assets_must_be_the_four_and_agree_with_their_hash_files(self):
        s = Set(self)
        os.remove(os.path.join(s.assets, rm.asset_names(VERSION)[2]))
        self.assertEqual(rm.main(s.args()), 1, "a missing asset")
        s = Set(self)
        with open(os.path.join(s.assets, rm.asset_names(VERSION)[0]), "ab") as f:
            f.write(b"x")
        self.assertEqual(rm.main(s.args()), 1, "a zip that changed after its .sha256 file")

    def test_a_manifest_is_not_replaced_and_its_inputs_are_checked(self):
        s = Set(self)
        self.assertEqual(rm.main(s.args()), 0)
        self.assertEqual(rm.main(s.args()), 1, "a second manifest")
        self.assertEqual(rm.main(Set(self).args("--out", s.manifest())), 1, "an existing --out")
        bad = Set(self)
        args = bad.args()
        args[args.index(COMMIT)] = "v1"
        self.assertEqual(rm.main(args), 1, "a commit that is not a SHA")

    def test_check_finds_a_changed_asset_a_stranger_and_a_manifest_that_lies(self):
        check = ["check", "--version", VERSION, "--assets"]
        s = Set(self)
        self.assertEqual(rm.main(s.args()), 0)
        with open(os.path.join(s.assets, "stranger.txt"), "w") as f:
            f.write("x")
        self.assertEqual(rm.main(check + [s.assets]), 1, "an extra file")
        os.remove(os.path.join(s.assets, "stranger.txt"))
        with open(s.manifest()) as f:
            manifest = json.load(f)
        manifest["platforms"]["windows-x64"]["selftest"]["report"]["checks"][0]["result"] = "FAIL"
        with open(s.manifest(), "w") as f:
            json.dump(manifest, f)
        self.assertEqual(rm.main(check + [s.assets]), 1, "a manifest with a failed self-test")
        s = Set(self)
        self.assertEqual(rm.main(check + [s.assets]), 1, "no manifest")
        self.assertEqual(rm.main(s.args()), 0)
        with open(os.path.join(s.assets, rm.asset_names(VERSION)[0]), "ab") as f:
            f.write(b"x")
        self.assertEqual(rm.main(check + [s.assets]), 1, "an asset that is not the one of the manifest")

    def test_codesign_text_is_read(self):
        adhoc = "Identifier=fasttagger\nFormat=app bundle\nSignature=adhoc\nTeamIdentifier=not set\n"
        got = rm.parse_codesign(adhoc)
        self.assertTrue(got["adhoc"])
        self.assertIsNone(got["team_identifier"])
        signed = ("Identifier=net.example.fasttagger\nAuthority=Developer ID Application: Someone (ABCDE12345)\n"
                  "Authority=Developer ID Certification Authority\nAuthority=Apple Root CA\nTeamIdentifier=ABCDE12345\n")
        got = rm.parse_codesign(signed)
        self.assertFalse(got["adhoc"])
        self.assertEqual(got["team_identifier"], "ABCDE12345")
        self.assertEqual(len(got["authority"]), 3)


if __name__ == "__main__":
    unittest.main()
