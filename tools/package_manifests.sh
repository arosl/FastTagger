#!/usr/bin/env bash
# tools/package_manifests.sh - fill the version, the download address and the SHA-256 of a Windows
# release into the Scoop bucket and the winget manifests (SPEC.md §18.2; docs/PUBLISH.md), and write
# the Homebrew cask and formula with tools/package_brew.sh.
#
# Usage: tools/package_manifests.sh VERSION [--zip FILE | --unreleased] [--private]
#   VERSION       the version of the release, without the v of its tag (0.2.0 for the tag v0.2.0)
#   --zip FILE    take the SHA-256 from this file instead of downloading the release asset (a zip
#                 built here, the same bytes as the asset); Homebrew's files are written as unreleased
#   --unreleased  no release yet: the SHA-256 is 64 zeros, which no download matches
#   --private     the repository is still private: the Homebrew formula clones it over SSH
#
# Homebrew's files come first (tools/package_brew.sh --help): when they cannot be written, for example
# because the release has no macOS asset, the script stops and writes nothing.
#
# Without --zip or --unreleased the script downloads the release asset from the public repository,
# and its .sha256 file when there is one, which must say the same. Either way it checks the zip's
# layout: fasttagger.exe, LICENSE and THIRD_PARTY_LICENSES at its top, nothing else.
#
# The repository is named in one place, packaging/REPOSITORY. The release asset is
#   <repository>/releases/download/v<VERSION>/fasttagger-<VERSION>-windows-x64.zip
# and the script writes, whole, bucket/fasttagger.json (Scoop) and packaging/winget/*.yaml (winget,
# identifier arosl.FastTagger). Except with --unreleased, it also sets the one FASTTAGGER= line of
# docs/INSTALL.md (Linux and macOS with Nix) to git+<repository>. It changes nothing else, commits nothing and
# publishes nothing.
#
# Exit: 0 written; 1 the asset is missing or not as expected; 2 usage.
set -euo pipefail

usage() { sed -n '2,/^set -euo/p' "$0" | sed '$d; s/^# \{0,1\}//'; }
die() { echo "package_manifests: $1" >&2; exit "${2:-2}"; }

root=$(cd "$(dirname "$0")/.." && pwd)
version="" zip="" unreleased=false private=""
while (($#)); do
  case $1 in
    --zip) zip=${2:?--zip needs a file}; shift 2 ;;
    --unreleased) unreleased=true; shift ;;
    --private) private=--private; shift ;;
    -h|--help) usage; exit 0 ;;
    -*) die "unknown option $1" ;;
    *) [[ -z $version ]] || die "one version only"; version=$1; shift ;;
  esac
done
[[ -n $version ]] || { usage >&2; exit 2; }
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$ ]] || die "not a version: $version"
[[ -z $zip ]] || ! $unreleased || die "--zip and --unreleased exclude each other"
# Decided here, as the download below sets zip.
brew_mode=--unreleased
[[ -n $zip ]] || $unreleased || brew_mode=""

repository=$(tr -d '[:space:]' <"$root/packaging/REPOSITORY")
[[ $repository =~ ^https://github\.com/[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$ ]] ||
  die "packaging/REPOSITORY is not the https address of a GitHub repository: $repository"
owner_url=${repository%/*}
# The Nix install (docs/INSTALL.md "Linux and macOS with Nix") names the repository in one line,
# FASTTAGGER=git+ssh://... while the repository is private. A release makes it git+<repository>.
install_doc=$root/docs/INSTALL.md
[[ $(grep -c '^FASTTAGGER=' "$install_doc") == 1 ]] ||
  die "docs/INSTALL.md must have one line FASTTAGGER=... (Linux and macOS with Nix)" 1
asset="fasttagger-$version-windows-x64.zip"
url="$repository/releases/download/v$version/$asset"
# Scoop's autoupdate writes the version into this; $version is Scoop's, not the shell's.
url_pattern="$repository/releases/download/v\$version/fasttagger-\$version-windows-x64.zip"

# The zip must hold what the manifests start, at its top: winget names the file, Scoop runs it.
check_layout() {
  local listed
  listed=$(python3 -I -c '
import sys, zipfile
with zipfile.ZipFile(sys.argv[1]) as z:
    print("\n".join(sorted(z.namelist())))
' "$1") || die "$1 is not a zip" 1
  [[ $listed == $'LICENSE\nTHIRD_PARTY_LICENSES\nfasttagger.exe' ]] ||
    die "$1 must hold fasttagger.exe, LICENSE and THIRD_PARTY_LICENSES at its top and nothing else; it holds: ${listed//$'\n'/, }" 1
}

if $unreleased; then
  hash=$(printf '0%.0s' {1..64})
else
  work=$(mktemp -d)
  trap 'rm -f -- "$work/$asset" "$work/$asset.sha256"; rmdir -- "$work"' EXIT
  if [[ -z $zip ]]; then
    curl -fsSL --proto '=https' -o "$work/$asset" "$url" || die "cannot download $url" 1
    zip=$work/$asset
  fi
  [[ -f $zip ]] || die "no file $zip" 1
  check_layout "$zip"
  hash=$(sha256sum <"$zip" | cut -d' ' -f1)
  # The .sha256 file is optional: no error when there is none.
  if [[ $zip == "$work/$asset" ]] && curl -fsL --proto '=https' -o "$work/$asset.sha256" "$url.sha256"; then
    said=$(grep -Eo '^[0-9A-Fa-f]{64}' "$work/$asset.sha256" | head -n1 | tr 'A-F' 'a-f')
    [[ $said == "$hash" ]] || die "$url.sha256 says ${said:-nothing}, the download is $hash" 1
  fi
fi
hash_upper=$(tr 'a-f' 'A-F' <<<"$hash")

# Homebrew, before anything is written here: it downloads and checks the macOS asset of a
# release, and writes nothing when a check fails.
"$root/tools/package_brew.sh" "$version" ${brew_mode:+"$brew_mode"} ${private:+"$private"} || exit 1

description="A desktop app to tag photos. It writes keywords, captions and titles into JPEG, PNG and HEIC photos."

cat >"$root/bucket/fasttagger.json" <<EOF
{
    "version": "$version",
    "description": "$description",
    "homepage": "$repository",
    "license": "MIT",
    "notes": "FastTagger keeps its data in %LOCALAPPDATA%\\\\FastTagger. An update or an uninstall does not remove this folder.",
    "architecture": {
        "64bit": {
            "url": "$url",
            "hash": "$hash"
        }
    },
    "bin": "fasttagger.exe",
    "shortcuts": [
        [
            "fasttagger.exe",
            "FastTagger"
        ]
    ],
    "checkver": {
        "github": "$repository"
    },
    "autoupdate": {
        "architecture": {
            "64bit": {
                "url": "$url_pattern",
                "hash": {
                    "url": "\$url.sha256"
                }
            }
        }
    }
}
EOF

winget=$root/packaging/winget
id=arosl.FastTagger
manifest_version=1.10.0
schema=https://aka.ms/winget-manifest

# Quoted, as YAML reads 1.10 or a SHA-256 of digits alone as a number.
cat >"$winget/$id.yaml" <<EOF
# yaml-language-server: \$schema=$schema.version.$manifest_version.schema.json

PackageIdentifier: $id
PackageVersion: "$version"
DefaultLocale: en-US
ManifestType: version
ManifestVersion: $manifest_version
EOF

cat >"$winget/$id.installer.yaml" <<EOF
# yaml-language-server: \$schema=$schema.installer.$manifest_version.schema.json

PackageIdentifier: $id
PackageVersion: "$version"
InstallerType: zip
NestedInstallerType: portable
NestedInstallerFiles:
- RelativeFilePath: fasttagger.exe
  PortableCommandAlias: fasttagger
Scope: user
Installers:
- Architecture: x64
  InstallerUrl: $url
  InstallerSha256: "$hash_upper"
ManifestType: installer
ManifestVersion: $manifest_version
EOF

cat >"$winget/$id.locale.en-US.yaml" <<EOF
# yaml-language-server: \$schema=$schema.defaultLocale.$manifest_version.schema.json

PackageIdentifier: $id
PackageVersion: "$version"
PackageLocale: en-US
Publisher: ${owner_url##*/}
PublisherUrl: $owner_url
PackageName: FastTagger
PackageUrl: $repository
License: MIT
LicenseUrl: $repository/blob/main/LICENSE
ShortDescription: "$description"
Moniker: fasttagger
Tags:
- photo
- metadata
- keywords
- xmp
- iptc
ReleaseNotesUrl: $repository/releases/tag/v$version
ManifestType: defaultLocale
ManifestVersion: $manifest_version
EOF

echo "package_manifests: version $version, $url, SHA-256 $hash"
echo "package_manifests: wrote bucket/fasttagger.json and packaging/winget/$id{,.installer,.locale.en-US}.yaml"

# Not while there is no release: the repository may still be private, and Nix fetches it over SSH then.
if ! $unreleased; then
  sed -i "s|^FASTTAGGER=[^ ]*|FASTTAGGER=git+$repository|" "$install_doc"
  echo "package_manifests: docs/INSTALL.md installs with Nix from git+$repository"
fi
