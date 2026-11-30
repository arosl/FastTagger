#!/usr/bin/env bash
# tools/package_brew.sh - write the Homebrew cask and formula of this repository's tap (SPEC.md §18.2):
# Casks/fasttagger.rb, which installs FastTagger.app from a release, and Formula/fasttagger.rb, which
# builds FastTagger from source.
#
# Usage: tools/package_brew.sh VERSION [--unreleased | --zip FILE] [--private]
#   VERSION       the version of the release, without the v of its tag (0.2.0 for the tag v0.2.0)
#   --unreleased  no release yet: the cask's SHA-256 is 64 zeros, which no download matches, and the
#                 formula builds only the newest commit (brew install --HEAD)
#   --zip FILE    as --unreleased, but the cask's SHA-256 is the one of FILE (a FastTagger.app zip that
#                 tools/make_app.sh --zip made here), to try the cask before a release
#   --private     the repository is private: the formula clones it over SSH (the key of the user)
#                 instead of https
#
# With neither --unreleased nor --zip, the release exists and the repository is public: the script
# downloads the cask's asset (and checks it against the asset's .sha256 file when there is one) and
# the source archive of the tag, whose SHA-256 the formula's stable version takes.
#
# What the script reads: the repository from packaging/REPOSITORY (its one place), the bundle
# identifier and the oldest macOS from packaging/macos/Info.plist. The release asset is
#   <repository>/releases/download/v<VERSION>/FastTagger-<VERSION>-macos.zip
# with FastTagger.app at its top (tools/make_app.sh --zip). It writes the two files whole, and changes,
# commits and publishes nothing else.
#
# Exit: 0 written; 1 a download or a file is missing or not as expected; 2 usage.
set -euo pipefail

usage() { sed -n '2,/^set -euo/p' "$0" | sed '$d; s/^# \{0,1\}//'; }
die() { echo "package_brew: $1" >&2; exit "${2:-2}"; }

root=$(cd "$(dirname "$0")/.." && pwd)
version="" zip="" unreleased=false private=false
while (($#)); do
  case $1 in
    --zip) zip=${2:?--zip needs a file}; unreleased=true; shift 2 ;;
    --unreleased) unreleased=true; shift ;;
    --private) private=true; shift ;;
    -h|--help) usage; exit 0 ;;
    -*) die "unknown option $1" ;;
    *) [[ -z $version ]] || die "one version only"; version=$1; shift ;;
  esac
done
[[ -n $version ]] || { usage >&2; exit 2; }
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$ ]] || die "not a version: $version"

repository=$(tr -d '[:space:]' <"$root/packaging/REPOSITORY")
[[ $repository =~ ^https://github\.com/([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+)$ ]] ||
  die "packaging/REPOSITORY is not the https address of a GitHub repository: $repository"
ssh_url="git@github.com:${BASH_REMATCH[1]}/${BASH_REMATCH[2]}.git"
asset="FastTagger-$version-macos.zip"
url="$repository/releases/download/v$version/$asset"
source_url="$repository/archive/refs/tags/v$version.tar.gz"

plist_value() {
  python3 -I -c 'import plistlib, sys; print(plistlib.load(open(sys.argv[1], "rb"))[sys.argv[2]])' \
    "$root/packaging/macos/Info.plist" "$1"
}
bundle_id=$(plist_value CFBundleIdentifier) || die "cannot read packaging/macos/Info.plist" 1
minimum=$(plist_value LSMinimumSystemVersion) || die "cannot read packaging/macos/Info.plist" 1
# macOS 11 is the oldest that Homebrew runs on, and brew style refuses to name it.
case ${minimum%%.*} in
  11) macos="depends_on :macos" ;;
  12) macos="depends_on macos: :monterey" ;; 13) macos="depends_on macos: :ventura" ;;
  14) macos="depends_on macos: :sonoma" ;; 15) macos="depends_on macos: :sequoia" ;;
  26) macos="depends_on macos: :tahoe" ;;
  *) die "no Homebrew name known for macOS $minimum (LSMinimumSystemVersion)" 1 ;;
esac

sha256_of() { sha256sum <"$1" | cut -d' ' -f1; }

# The cask installs the app at the zip's top; nothing else may be there.
check_layout() {
  python3 -I -c '
import sys, zipfile
with zipfile.ZipFile(sys.argv[1]) as z:
    names = z.namelist()
if not names or any(not n.startswith("FastTagger.app/") for n in names) or "FastTagger.app/Contents/Info.plist" not in names:
    sys.exit("only FastTagger.app may be at the top of the zip")
' "$1" || die "$1 is not a zip of FastTagger.app" 1
}

source_hash=""
if $unreleased; then
  hash=$(printf '0%.0s' {1..64})
  if [[ -n $zip ]]; then
    [[ -f $zip ]] || die "no file $zip" 1
    check_layout "$zip"
    hash=$(sha256_of "$zip")
  fi
else
  work=$(mktemp -d)
  trap 'rm -f -- "$work/asset.zip" "$work/asset.sha256" "$work/source.tar.gz"; rmdir -- "$work"' EXIT
  curl -fsSL --proto '=https' -o "$work/asset.zip" "$url" || die "cannot download $url" 1
  check_layout "$work/asset.zip"
  hash=$(sha256_of "$work/asset.zip")
  if curl -fsSL --proto '=https' -o "$work/asset.sha256" "$url.sha256"; then
    said=$(grep -Eo '^[0-9A-Fa-f]{64}' "$work/asset.sha256" | head -n1 | tr 'A-F' 'a-f')
    [[ $said == "$hash" ]] || die "$url.sha256 says ${said:-nothing}, the download is $hash" 1
  fi
  curl -fsSL --proto '=https' -o "$work/source.tar.gz" "$source_url" || die "cannot download $source_url" 1
  source_hash=$(sha256_of "$work/source.tar.gz")
fi

description="Desktop app to tag photos with keywords, captions and titles"
generated="# Written by tools/package_brew.sh (SPEC.md §18.2): change that script, not this file."

mkdir -p "$root/Casks" "$root/Formula"
cat >"$root/Casks/fasttagger.rb" <<EOF
$generated
cask "fasttagger" do
  version "$version"
  sha256 "$hash"

  url "$repository/releases/download/v#{version}/FastTagger-#{version}-macos.zip"
  name "FastTagger"
  desc "$description"
  homepage "$repository"

  livecheck do
    url :url
    strategy :github_latest
  end

  depends_on arch: :arm64
  $macos

  app "FastTagger.app"

  zap trash: [
    "~/Library/Application Support/FastTagger",
    "~/Library/Preferences/$bundle_id.plist",
    "~/Library/Saved Application State/$bundle_id.savedState",
  ]

  caveats <<~EOS
    FastTagger is not notarized by Apple yet. Thus macOS blocks the first start.
    Do these steps one time:
      1. Open FastTagger. macOS refuses to open it.
      2. Open System Settings > Privacy & Security.
      3. Click "Open Anyway" next to FastTagger.
      4. Confirm with Touch ID or your password.
  EOS
end
EOF

if $private; then
  head_line="head \"$ssh_url\", branch: \"main\", using: :git"
else
  head_line="head \"$repository.git\", branch: \"main\""
fi
if [[ -n $source_hash ]]; then
  stable=$(printf '  url "%s"\n  sha256 "%s"\n' "$source_url" "$source_hash")
else
  stable=""
fi

{
  cat <<EOF
$generated
class Fasttagger < Formula
  desc "$description"
  homepage "$repository"
EOF
  [[ -z $stable ]] || echo "$stable"
  cat <<EOF
  license "MIT"
  $head_line

  depends_on "rust" => :build

  # On a Mac only Apple silicon (SPEC.md §1.1 Targets): Intel Macs are never supported.
  on_macos do
    depends_on arch: :arm64
  end

  def install
    system "cargo", "install", *std_cargo_args(path: "crates/fasttagger")
    # FastTagger.app, for Spotlight and Launchpad once it is copied into ~/Applications (caveats).
    system "tools/make_app.sh", "--binary", bin/"fasttagger", "--out", prefix if OS.mac?
  end

  def caveats
    return unless OS.mac?

    <<~EOS
      FastTagger.app is in #{opt_prefix}. Launchpad and Spotlight do not show a
      symbolic link. Copy the app into ~/Applications, and do this again after each upgrade:
        ditto #{opt_prefix}/FastTagger.app ~/Applications/FastTagger.app
      The usual install on a Mac is the cask: brew install --cask fasttagger
    EOS
  end

  test do
    assert_match "fasttagger", shell_output("#{bin}/fasttagger --version")
    system bin/"fasttagger", "--selftest", "--data-dir", testpath/"data"
  end
end
EOF
} >"$root/Formula/fasttagger.rb"

echo "package_brew: version $version, cask SHA-256 $hash${source_hash:+, source SHA-256 $source_hash}"
echo "package_brew: wrote Casks/fasttagger.rb and Formula/fasttagger.rb ($($private && echo "SSH, private" || echo https))"
