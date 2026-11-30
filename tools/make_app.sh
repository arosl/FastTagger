#!/usr/bin/env bash
# tools/make_app.sh - build FastTagger.app from the release binary (SPEC.md §18.1), the app that the
# Homebrew cask installs into /Applications, where Spotlight, Launchpad and the Dock find it.
#
# Usage: tools/make_app.sh [--binary FILE]... [--out DIR] [--zip [--notarize]]
#   --binary FILE  put this fasttagger binary in the app. Without --binary the script builds the
#                  release binary on this Mac with cargo (--locked, no optional features). The app is
#                  Apple silicon (arm64) only: Intel Macs are never supported (SPEC.md §1.1 Targets), so
#                  there is no x86_64 and no universal build, and building needs an arm64 Mac.
#   --out DIR      the folder of FastTagger.app (default: target/macos). The script never replaces an
#                  app that is there already: it stops.
#   --zip          also write DIR/FastTagger-<version>-macos.zip (ditto, FastTagger.app at its top: the
#                  release asset of the cask) and its SHA-256 in DIR/FastTagger-<version>-macos.zip.sha256
#   --notarize     before the zip is written, have Apple notarize the signed app and staple the ticket to
#                  it (below). It needs --zip, a Mac and a Developer ID identity in CODESIGN_IDENTITY.
#
# The app: Contents/MacOS/fasttagger, Contents/Info.plist from packaging/macos/Info.plist (the bundle
# identifier and the oldest macOS are named there) with the version of Cargo.toml, the icon that
# tools/make_icon.py draws, and LICENSE and THIRD_PARTY_LICENSES in Contents/Resources.
#
# Signing: the bundle is signed ad hoc (codesign --sign -), so that its parts agree with each other.
# That is no Developer ID signature: Gatekeeper still blocks the first open of a downloaded
# copy, once (docs/INSTALL.md "macOS"). CODESIGN_IDENTITY names a signing identity instead of -
# (a Developer ID Application certificate in a keychain of the search list); the app is then signed
# with the hardened runtime and a secure timestamp, which notarization requires.
#
# Notarization (--notarize) sends a zip of the signed app to Apple with notarytool and an App Store
# Connect API key: NOTARY_KEY is the path of its .p8 file, NOTARY_KEY_ID its key ID and NOTARY_ISSUER
# its issuer ID. Success is not taken from notarytool's exit status: its answer must say Accepted, the
# stapled ticket must validate, and Gatekeeper (spctl) must accept the app as a notarized Developer ID
# app.
#
# The program is refused when it contains the text "--photo-root": only a test build (the ui-test
# feature) has it, and no app is made of one.
#
# With --binary the script needs only bash, python3 and the usual file tools (a Nix build); on
# another system than macOS it assembles the app for a look at its parts. Without Apple's codesign it
# signs the bundle ad hoc with rcodesign when that is on the PATH (the Nix build), and says
# so when it signs nothing. --zip and the build need a Mac.
#
# Exit: 0 made; 1 a step failed; 2 usage.
set -euo pipefail

usage() { sed -n '2,/^set -euo/p' "$0" | sed '$d; s/^# \{0,1\}//'; }
die() { echo "make_app: $1" >&2; exit "${2:-1}"; }

root=$(cd "$(dirname "$0")/.." && pwd)
binary="" out="$root/target/macos" zip=false notarize=false
while (($#)); do
  case $1 in
    --binary) [[ -z $binary ]] || die "one --binary only (the app is arm64 only)" 2
              binary=${2:?--binary needs a file}; shift 2 ;;
    --out) out=${2:?--out needs a folder}; shift 2 ;;
    --zip) zip=true; shift ;;
    --notarize) notarize=true; shift ;;
    -h|--help) usage; exit 0 ;;
    *) die "unknown argument $1" 2 ;;
  esac
done

mac=false
[[ $(uname -s) == Darwin ]] && mac=true
$mac || [[ -n $binary ]] || die "building the binary needs a Mac; elsewhere give --binary" 2
$mac || ! $zip || die "--zip needs a Mac (ditto)" 2
if $notarize; then
  $zip || die "--notarize needs --zip: the notarized app is the release asset" 2
  [[ -n ${CODESIGN_IDENTITY:-} && $CODESIGN_IDENTITY != - ]] ||
    die "--notarize needs a Developer ID identity in CODESIGN_IDENTITY; an ad hoc signature is not notarized" 2
  [[ -f ${NOTARY_KEY:-} && -n ${NOTARY_KEY_ID:-} && -n ${NOTARY_ISSUER:-} ]] ||
    die "--notarize needs NOTARY_KEY (the .p8 file), NOTARY_KEY_ID and NOTARY_ISSUER" 2
fi
command -v python3 >/dev/null || die "python3 is needed (the Xcode command line tools have it)"

template=$root/packaging/macos/Info.plist
plist_value() { python3 -I -c 'import plistlib, sys; print(plistlib.load(open(sys.argv[1], "rb"))[sys.argv[2]])' "$@"; }
minimum=$(plist_value "$template" LSMinimumSystemVersion) || die "cannot read $template"
version=$(awk -F'"' '/^\[workspace\.package\]/ { inside = 1; next } /^\[/ { inside = 0 }
  inside && $1 ~ /^version *= *$/ { print $2; exit }' "$root/Cargo.toml")
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+ ]] || die "no version in Cargo.toml's [workspace.package]"

app=$out/FastTagger.app
[[ ! -e $app ]] || die "$app is there already; move it away or give another --out"

if [[ -z $binary ]]; then
  [[ $(uname -m) == arm64 ]] || die "FastTagger is for Apple silicon only; this Mac is $(uname -m) (SPEC.md §1.1 Targets)"
  # Built for the oldest macOS that the app says it runs on.
  export MACOSX_DEPLOYMENT_TARGET=$minimum
  (cd "$root" && env -u CARGO_TARGET_DIR cargo build --release --locked -p fasttagger)
  binary=$root/target/release/fasttagger
fi
[[ -f $binary && -x $binary ]] || die "not a program: $binary"
python3 -I -c 'import sys; sys.exit(b"--photo-root" in open(sys.argv[1], "rb").read())' "$binary" ||
  die "$binary is a test build (it contains --photo-root, the ui-test feature); no app is made of it"

mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$binary" "$app/Contents/MacOS/fasttagger"
chmod 755 "$app/Contents/MacOS/fasttagger"
sed "s/@VERSION@/$version/g" "$template" >"$app/Contents/Info.plist"
[[ $(plist_value "$app/Contents/Info.plist" CFBundleShortVersionString) == "$version" ]] ||
  die "the Info.plist that was written does not read back"
printf 'APPL????' >"$app/Contents/PkgInfo"
python3 -I "$root/tools/make_icon.py" "$app/Contents/Resources/FastTagger.icns"
cp "$root/LICENSE" "$root/THIRD_PARTY_LICENSES" "$app/Contents/Resources/"

# A sandboxed Nix build on a Mac has no Apple codesign. There rcodesign (apple-codesign, a build tool:
# the app does not contain it) signs the bundle, ad hoc, with the same result: the bundle identifier
# from Info.plist and the sealed resources. Where neither is on the PATH the app is left as it is, with
# the signature that the linker gave the program.
if command -v lipo >/dev/null; then
  archs=$(lipo -archs "$app/Contents/MacOS/fasttagger")
  echo "make_app: archs $archs"
  [[ $archs == arm64 ]] || die "the program is not arm64 only ($archs): Intel Macs are never supported (SPEC.md §1.1 Targets)"
fi
if $mac && command -v codesign >/dev/null; then
  if [[ ${CODESIGN_IDENTITY:--} == - ]]; then
    codesign --force --sign - "$app"
  else
    codesign --force --options runtime --timestamp --sign "$CODESIGN_IDENTITY" "$app"
  fi
  codesign --verify --strict --verbose=1 "$app"
elif command -v rcodesign >/dev/null; then
  [[ ${CODESIGN_IDENTITY:--} == - ]] || die "rcodesign here signs ad hoc only; CODESIGN_IDENTITY needs Apple's codesign on a Mac"
  rcodesign sign "$app"
  # Read the signature back (rcodesign's own verify is unreliable on ad hoc signatures, by its own
  # message): the identifier is the bundle id, and the resources are sealed in CodeResources.
  bundle_id=$(plist_value "$app/Contents/Info.plist" CFBundleIdentifier)
  info=$(rcodesign print-signature-info "$app")
  # (bash patterns, not grep: the Nix build's PATH has no grep)
  [[ $info == *$'\n'"          identifier: $bundle_id"$'\n'* ]] || die "the signature's identifier is not $bundle_id"
  [[ $info == *"'Resources (3): "* ]] || die "the signature has no sealed resources"
  [[ -s $app/Contents/_CodeSignature/CodeResources ]] || die "the bundle has no _CodeSignature/CodeResources"
else
  echo "make_app: not signed (no codesign or rcodesign here)"
fi
echo "make_app: $app (version $version, macOS $minimum or later)"

if $notarize; then
  sent=$(mktemp -d)
  ditto -c -k --keepParent "$app" "$sent/FastTagger.zip"
  # notarytool's exit status is not the answer: the status in its JSON is.
  xcrun notarytool submit "$sent/FastTagger.zip" --key "$NOTARY_KEY" --key-id "$NOTARY_KEY_ID" \
    --issuer "$NOTARY_ISSUER" --wait --timeout 1h --output-format json >"$sent/answer.json" || true
  read -r submission status < <(python3 -I -c '
import json, sys
try:
    answer = json.load(open(sys.argv[1]))
except ValueError:
    answer = {}
print(answer.get("id") or "-", answer.get("status") or "none")' "$sent/answer.json")
  rm -f -- "$sent/FastTagger.zip" "$sent/answer.json"
  rmdir -- "$sent"
  echo "make_app: notarization $submission: $status"
  if [[ $status != Accepted ]]; then
    [[ $submission == - ]] || xcrun notarytool log "$submission" --key "$NOTARY_KEY" \
      --key-id "$NOTARY_KEY_ID" --issuer "$NOTARY_ISSUER" || true
    die "Apple did not accept the app for notarization ($status)"
  fi
  xcrun stapler staple "$app"
  xcrun stapler validate "$app"
  assessed=$(spctl --assess --type execute --verbose=2 "$app" 2>&1) ||
    die "Gatekeeper refuses the notarized app: $assessed"
  echo "make_app: $assessed"
  [[ $assessed == *"source=Notarized Developer ID"* ]] ||
    die "Gatekeeper does not see a notarized Developer ID app: $assessed"
fi

if $zip; then
  asset=FastTagger-$version-macos.zip
  [[ ! -e $out/$asset ]] || die "$out/$asset is there already"
  ditto -c -k --keepParent "$app" "$out/$asset"
  (cd "$out" && shasum -a 256 "$asset" >"$asset.sha256")
  echo "make_app: $out/$asset, SHA-256 $(cut -d' ' -f1 <"$out/$asset.sha256")"
fi
