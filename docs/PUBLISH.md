# Publishing FastTagger to the package managers

The Scoop bucket, the winget manifests and the Homebrew cask are ready. Only the address of a real
public release and its SHA-256 are missing (`SPEC.md` §18.2). The Homebrew formula, which builds
from source, works now over SSH.

## Enabling, once the repository is public

1. Make the repository public.
2. Push the release tag `vX.Y.Z`. The release workflow builds the assets and publishes the release
   when every build and check passes.
   Its Windows asset is `fasttagger-X.Y.Z-windows-x64.zip`, its macOS asset
   `FastTagger-X.Y.Z-macos.zip`.
3. `tools/package_manifests.sh X.Y.Z`, then commit `bucket/`, `packaging/winget/`, `Casks/`,
   `Formula/` and `docs/INSTALL.md` and land it. Scoop and Homebrew work from this commit on, and
   docs/INSTALL.md's Nix commands use the public address.
4. winget, on Windows: `wingetcreate submit packaging\winget` (it asks for the GitHub login). winget
   works once Microsoft merges that pull request into microsoft/winget-pkgs.

For each later release, steps 2 to 4 again.

Nothing else is needed. The repository's address is in one place, `packaging/REPOSITORY`; it is
the public https address already, which is what Scoop, winget and Homebrew need. Step 3 also
switches the Homebrew formula from SSH to https.

The Nix flake holds no address of its own: it is installed from the address on the one line
`FASTTAGGER=...` of docs/INSTALL.md "Linux and macOS with Nix". While the repository is private that line is the SSH
form, `git+ssh://git@github.com/arosl/FastTagger`; step 3 makes it `git+` and `packaging/REPOSITORY`. A
tag needs nothing more (`"$FASTTAGGER?ref=vX.Y.Z"`).

Until step 3, the Homebrew files are as `tools/package_manifests.sh 0.1.0 --unreleased --private`
(or `tools/package_brew.sh 0.1.0 --unreleased --private` alone) writes them: the formula clones over
SSH, and the cask's SHA-256 is 64 zeros.

## What step 3 does

`tools/package_manifests.sh X.Y.Z` (its `--help` says the rest) downloads the release assets, checks
them, and writes the whole of these six files again:

| File | For |
|---|---|
| `bucket/fasttagger.json` | Scoop: `scoop bucket add fasttagger https://github.com/arosl/FastTagger`, then `scoop install fasttagger` |
| `packaging/winget/arosl.FastTagger.yaml` | winget: the version manifest |
| `packaging/winget/arosl.FastTagger.installer.yaml` | winget: the installer manifest |
| `packaging/winget/arosl.FastTagger.locale.en-US.yaml` | winget: the default locale manifest |
| `Casks/fasttagger.rb` | Homebrew: the cask, FastTagger.app into /Applications (docs/INSTALL.md "macOS") |
| `Formula/fasttagger.rb` | Homebrew: the formula, from the tag's source (and `--HEAD` from main) |

The Homebrew files are written by `tools/package_brew.sh`, which the script runs first: it downloads
`FastTagger-X.Y.Z-macos.zip` (FastTagger.app, and nothing else, at its top; its `.sha256` asset, when
there is one, must agree) and the tag's source archive, whose SHA-256 the formula takes. If either is
missing, nothing at all is written.

Except with `--unreleased`, it also sets the line `FASTTAGGER=...` of docs/INSTALL.md to
`git+<packaging/REPOSITORY>`, for the Nix install, and changes nothing else in docs/INSTALL.md.

The checks: the zip holds exactly `fasttagger.exe`, `LICENSE` and `THIRD_PARTY_LICENSES` at its top;
when the release has a `fasttagger-X.Y.Z-windows-x64.zip.sha256` asset, it names the same SHA-256 as
the download. If a check fails, the script writes nothing. `--zip FILE` takes the SHA-256 from a
local zip instead (a test); `--unreleased` writes 64 zeros, the state the files are in until the first
release.

## Making a release

The release workflow `.github/workflows/release.yml` builds a release from a tag, and from nothing
else. A maintainer makes each release:

1. Set the version in `Cargo.toml` (`[workspace.package] version`), run
   `python3 -I tools/third_party_licenses.py` if `Cargo.lock` changed, and land the commit.
2. Tag that commit `vX.Y.Z` (the version with a `v`) and push the tag:
   `git tag -a vX.Y.Z -m "FastTagger X.Y.Z"`, then `git push origin vX.Y.Z`.
3. The workflow runs (the repository's Actions page shows it):
   - **Version and licences:** the tag must be `v` and the version of `Cargo.toml`;
     `THIRD_PARTY_LICENSES` must be the record of `Cargo.lock`; `cargo deny check` must pass.
   - **Windows x64** (`windows-latest`): `cargo build --release --locked` for
     `x86_64-pc-windows-msvc` with the C runtime linked statically (`.cargo/config.toml`), a check
     that the program imports no DLL of the Visual C++ runtime (a clean Windows does not have it;
     the runner does, so the self-test cannot show it), signing through SignPath when its secrets
     are set, `--version` and `--selftest` of the program (its JSON result is kept for the
     manifest, with what `Get-AuthenticodeSignature` says of the program), then
     `tools/make_windows_zip.py`, which refuses a debug build, a program for another machine, a
     program that imports the Visual C++ runtime and a test build (one that contains
     `--photo-root`). `python3 -I tools/make_windows_zip_test.py` tests these checks.
   - **macOS arm64** (`macos-latest`): `tools/make_app.sh --zip`, with a Developer ID signature and
     notarization when their secrets are set (else signed ad hoc), then `--version` and `--selftest`
     of the app (JSON result kept) and what `codesign`, the stapler and `spctl` say of the app
     (`tools/release_manifest.py mac-signing`). `make_app.sh` refuses a test build too.
   - **Release:** the manifest is made (see "The manifest" below), the five files are checked
     (names, SHA-256 files, the zips' layouts, the manifest against the files) and put on a
     draft release of the tag. When all of this passed, the workflow publishes the release. Its
     notes say how each program is signed and, for a program that is not signed, what the user
     does when the system warns.
4. Check the published assets on a clean machine. The runner of the workflow is not one: install
   the Windows zip on one and run its self-test with `tools/clean_machine_selftest.sh <zip> <record>`
   (an SSH destination of a standard account in `FASTTAGGER_WIN_SSH`; the script refuses a machine
   where FastTagger was before). On a Mac, use a new user account: unpack the app and run
   `FastTagger.app/Contents/MacOS/fasttagger --selftest`. If a check fails, land the fix and make
   the next version.
5. Then the package managers: steps 3 and 4 of "Enabling" above.

A run that fails makes no release. If the cause is outside the code (a secret, a service), correct it
and run the failed jobs again from the Actions page. If the code must change, land the fix and make
the next version (steps 1 and 2 again). A run again for a tag that failed before publishing replaces
the assets of its draft, and refuses to change a published release.

The workflow uses the toolchain of `rust-toolchain.toml`, `Cargo.lock` as it is, no build cache and
no optional feature. Its actions are pinned by commit. It needs no secret other than GitHub's own
token, which may only write the release. Check it with
[actionlint](https://github.com/rhysd/actionlint) and [zizmor](https://github.com/zizmorcore/zizmor)
after each change: `actionlint .github/workflows/release.yml` and
`zizmor --persona pedantic .github/workflows/release.yml`.

### The manifest

Each release has the file `fasttagger-X.Y.Z-manifest.json` next to the zips. It is a record, not an
asset that a package manager reads. It holds:

- the version, the tag, the commit and the number of the workflow run;
- the toolchain (`rust-toolchain.toml`) and the SHA-256 of `Cargo.lock`;
- name, size and SHA-256 of the four assets (the two zips and their `.sha256` files);
- for each platform (`windows-x64`, `macos-arm64`): the metadata backend and its version, the whole
  JSON result of `fasttagger --selftest --json`, and the signature check. Windows: the status and
  the signer that `Get-AuthenticodeSignature` reports (`Valid`, or `NotSigned`). macOS: ad hoc or
  Developer ID with its authorities, whether the ticket is stapled, and what `spctl` answers.

`tools/release_manifest.py make` refuses to make it, and so the run makes no release, when a
platform's self-test or signature record is missing, when a self-test has a check that is not
`PASS` or is of another version or platform, when a signature is not one that FastTagger ships (for
example `HashMismatch`, or "notarized" without a valid ticket), or when a `.sha256` file does not
say the hash of its zip. `tools/release_manifest.py check` then reads the file again against the
assets. `python3 -I tools/release_manifest_test.py` tests both with stand-in files; it needs no Mac,
no Windows machine and no network.

### Signing secrets

Signing switches on only when its secrets are set (Settings → Secrets and variables → Actions →
Repository secrets). Without them the run still makes the release: the Windows program is not signed
and the app is signed ad hoc, and the job logs, the run's summary and the release notes say so. A
group of secrets that is only partly set fails the run.

| Secret | What |
|---|---|
| `MACOS_CERTIFICATE_P12` | The Developer ID Application certificate with its private key, exported from Keychain Access as a .p12 file, in base64 (`base64 -i cert.p12 \| pbcopy`) |
| `MACOS_CERTIFICATE_PASSWORD` | The password of that .p12 file |
| `APPLE_API_KEY_P8` | Notarization: the text of the App Store Connect API key's `AuthKey_XXXXXXXXXX.p8` file (App Store Connect → Users and Access → Integrations, a team key with the Developer role) |
| `APPLE_API_KEY_ID` | The key ID of that API key |
| `APPLE_API_ISSUER_ID` | The issuer ID shown above the list of keys |
| `SIGNPATH_API_TOKEN` | Windows: the API token of a SignPath CI user that may submit signing requests to the project |
| `SIGNPATH_ORGANIZATION_ID` | The SignPath organization ID |
| `SIGNPATH_PROJECT_SLUG` | The project's slug in SignPath |
| `SIGNPATH_SIGNING_POLICY_SLUG` | The signing policy's slug (for example `release-signing`) |

- **macOS.** The job imports the certificate into a keychain of its own, with a random password, and
  deletes it at the end. The certificate must hold exactly one Developer ID Application identity.
  `make_app.sh` signs with the hardened runtime and a secure timestamp. Notarization needs the
  signing secrets too. Its success is not taken from `notarytool`'s exit status: its answer must say
  `Accepted`, the stapled ticket must validate, and Gatekeeper (`spctl`) must accept the app as a
  notarized Developer ID app.
- **Windows.** SignPath Foundation signs only builds made by GitHub Actions from the public
  repository, so these secrets belong to that repository. In SignPath, the project's GitHub trusted
  build system is the public repository, and its artifact configuration signs the program at the top
  of the uploaded artifact:
  `<artifact-configuration xmlns="http://signpath.io/artifact-configuration/v1"><zip-file><pe-file path="fasttagger.exe"><authenticode-sign/></pe-file></zip-file></artifact-configuration>`.
  The job sends the unsigned program as a workflow artifact, waits for the signed one, and checks
  its signature with Windows' own `Get-AuthenticodeSignature`.

## What the release must hold

- The asset `fasttagger-X.Y.Z-windows-x64.zip` on the release of the tag `vX.Y.Z`, with
  `fasttagger.exe` (x86_64, release build, without the `ui-test` feature), `LICENSE` and
  `THIRD_PARTY_LICENSES` at the top of the zip, and no folder.
- Optionally `fasttagger-X.Y.Z-windows-x64.zip.sha256`, in the form of `sha256sum`'s output. The
  script checks it, and Scoop's `autoupdate` reads it.
- The asset `FastTagger-X.Y.Z-macos.zip`, made on a Mac by `tools/make_app.sh --zip` (release
  build, without the `ui-test` feature, arm64 only: Intel Macs are never supported): FastTagger.app
  at the top of the zip and nothing else, the app signed ad hoc until the signing secrets are set.
  Optionally its `.sha256`, which `tools/make_app.sh --zip` writes next to it.

The release workflow makes all four files, the two `.sha256` files included
(`tools/make_windows_zip.py` writes the Windows zip and its `.sha256`).

## The choices

- **The zip, not an installer.** The signed per-user installer of `SPEC.md` §18.1 does not exist yet
  (check P, `SPEC.md` §19). So winget installs the zip as a portable program (`InstallerType: zip`,
  `NestedInstallerType: portable`, the command `fasttagger`, no Start menu entry); Scoop installs it
  with a shim and a Start menu entry (Scoop Apps). When the installer exists, the winget installer
  manifest can name it instead.
- **No `persist` in Scoop.** FastTagger keeps its state in `%LOCALAPPDATA%\FastTagger` (`SPEC.md`
  §8.3), outside Scoop's folders, so an update or an uninstall leaves it, and the manifest's notes say
  so. Portable use (`SPEC.md` §15, a `fasttagger_settings.xml` next to the program) is not carried from one
  version to the next, as Scoop gives each version a folder of its own. It is not persisted either:
  FastTagger keeps its settings in its local data folder unless that file is there, and a Scoop
  install has no reason to be portable.
- **The winget identifier** is `arosl.FastTagger`, the publisher `arosl` (the GitHub account). The
  manifests follow schema 1.10.0. `packaging/winget/` holds the three manifests and nothing else,
  because `wingetcreate submit` reads every file of the folder.
- **Submitting to winget** by hand instead of wingetcreate: fork microsoft/winget-pkgs, put the
  three files into `manifests/a/arosl/FastTagger/X.Y.Z/` and open a pull request.

## How it was tested

- The four files validate against Scoop's `schema.json` and winget's 1.10.0 schemas (Python
  `jsonschema`), both as `--unreleased` writes them and with a real SHA-256.
- `tools/package_manifests.sh` against a zip of a release build of this revision: `--zip`; the
  download path with a stand-in for curl (the asset alone, the asset with a matching `.sha256`, a
  `.sha256` that differs, a release that does not exist); a zip with another layout is refused.
- In the Windows 11 test VM (build 26300, standard account, no network): Scoop 0.6.0 installed by its
  own installer, the bucket in place, a copy of `bucket/fasttagger.json` whose address points to a
  server on the development host. `scoop install fasttagger/fasttagger` checked the hash and
  installed; the shim, the Start menu shortcut, `fasttagger --version` through the shim and
  `fasttagger --selftest` passed; `scoop uninstall fasttagger` removed the program, the shim and the
  shortcut and left `%LOCALAPPDATA%\FastTagger`. Not tested: `scoop bucket add` (git and GitHub are
  not reachable from the VM) and winget (no `winget` command in the VM's sessions).
- In that VM, a directory junction that the standard account makes is not followed (an administrator's
  is), so Scoop's `current` junction was empty and the shim could not be made. The run used Scoop's
  setting `scoop config no_junction true`. docs/INSTALL.md "Windows" says this for a user who
  meets it.

## How the Homebrew files were tested

- On Linux, in a throwaway KVM guest (Ubuntu 26.04 cloud image; rootless podman cannot run on the
  development host), Homebrew 7.0.16 with this repository tapped as `arosl/fasttagger`: `brew style`
  and `brew audit --strict` pass for the cask and the formula, as written now (SSH, unreleased), with
  https and with a release (stable source and a real SHA-256). `brew audit --new` (online) fails only
  where the repository is private and has no release yet (404s). Homebrew 7 loads nothing from a tap
  until `brew trust --tap arosl/fasttagger`.
- In that guest, `brew install --HEAD --formula` of the formula from a local clone (its `head` pointed
  there) built FastTagger with Homebrew's Rust 1.100.0 in 4.5 minutes; `fasttagger --version`,
  `brew test` (the version and `--selftest`) and `brew uninstall` passed.
- `tools/package_brew.sh` and `tools/package_manifests.sh` with a stand-in for curl: a release with
  both assets writes all six files; a matching `.sha256` passes; one that differs, a missing macOS
  asset, a missing release and a zip with another layout are refused, and nothing is written.
- `tools/make_app.sh --binary` on Linux: the app's parts and its Info.plist read back. On a Mac (the
  build, `codesign`, the zip, the cask installing into /Applications, Spotlight, Gatekeeper, the
  formula's app), these checks run on a Mac only.

