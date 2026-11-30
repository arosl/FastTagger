#!/usr/bin/env bash
# tools/fetch_runtime.sh - fetch the pinned ExifTool + Perl runtime of runtime/manifest.json: the
# oracle of the tests (SPEC.md §10.11: pinned, hash-verified, never in a package). FastTagger itself
# neither uses nor needs it. Without it the comparisons with the oracle report NOT_RUN.
#
#   tools/fetch_runtime.sh                     install the runtime of this host's platform
#   tools/fetch_runtime.sh --platform P        another platform's runtime (to pin it, or for a test
#                                              machine)
#   tools/fetch_runtime.sh --dest DIR          install into DIR (the default is the place where the
#                                              tests look for it)
#   tools/fetch_runtime.sh --print-dir         print the default location and exit
#
# Platforms: linux-x86_64, macos-arm64, windows-x64.
#
# What it does, in order:
#   1. Each artifact comes from the download cache or from its pinned URLs, and its SHA-256 must
#      equal the pin. A wrong hash is fatal; nothing of it is unpacked.
#   2. Only the listed members are unpacked, unmodified, into a new directory.
#   3. runtime-files.sha256 gets one line per file ("<sha256>  <path>", sorted by path; a symbolic
#      link is "symlink:<target>  <path>"). Its own SHA-256 is the tree digest.
#   4. The tree digest must equal "tree_sha256" of the manifest. With an empty pin the script
#      prints the digest for the maintainer to record, and installs under the name "unpinned".
#   5. The finished directory is moved into place in one rename.
#
# The script never deletes anything. A failed run leaves its work directory (named
# <dest>.partial.<pid>) for inspection and says so.
#
# It needs bash, curl, tar, jq and sha256sum or shasum (and unzip for windows-x64). It uses no
# Perl and no ExifTool of the host.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
manifest=$here/../runtime/manifest.json
config_src=$here/../runtime/exiftool.config
agent="fasttagger-runtime-fetch/0.1"

platform="" dest="" print_dir=0
while (($#)); do
  case $1 in
    --platform) platform=${2:?--platform needs a value}; shift 2 ;;
    --dest) dest=${2:?--dest needs a value}; shift 2 ;;
    --print-dir) print_dir=1; shift ;;
    -h|--help) sed -n '2,29p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "fetch_runtime: unknown argument: $1 (see --help)" >&2; exit 2 ;;
  esac
done

die() { echo "fetch_runtime: $*" >&2; exit 1; }
for tool in jq curl tar; do
  command -v "$tool" >/dev/null 2>&1 || die "$tool is not on PATH"
done
if command -v sha256sum >/dev/null 2>&1; then
  hasher=(sha256sum)
elif command -v shasum >/dev/null 2>&1; then
  hasher=(shasum -a 256)
else
  die "neither sha256sum nor shasum is on PATH"
fi
sha256_of() { "${hasher[@]}" <"$1" | cut -d' ' -f1; }

if [[ -z $platform ]]; then
  case "$(uname -s)/$(uname -m)" in
    Linux/x86_64) platform=linux-x86_64 ;;
    Darwin/arm64) platform=macos-arm64 ;;
    MINGW*/x86_64|MSYS*/x86_64|CYGWIN*/x86_64) platform=windows-x64 ;;
    *) die "no pinned runtime for $(uname -s)/$(uname -m); see runtime/manifest.json" ;;
  esac
fi
[[ $(jq -r --arg p "$platform" '.platforms | has($p)' "$manifest") == true ]] \
  || die "runtime/manifest.json has no platform '$platform'"

pin=$(jq -r --arg p "$platform" '.platforms[$p].tree_sha256' "$manifest")
base=${FASTTAGGER_DEV_RUNTIME_BASE:-$HOME/.cache/fasttagger/runtime}
if [[ -z $dest ]]; then
  if [[ -n $pin ]]; then dest=$base/$platform-${pin:0:16}; else dest=$base/$platform-unpinned; fi
fi
if ((print_dir)); then
  echo "$dest"
  exit 0
fi

if [[ -f $dest/RUNTIME.json && -f $dest/runtime-files.sha256 ]]; then
  have=$(sha256_of "$dest/runtime-files.sha256")
  if [[ -n $pin && $have == "$pin" ]]; then
    echo "fetch_runtime: present: $dest (tree $have)"
    exit 0
  fi
  die "$dest exists but its file list has the digest $have, not the pin '${pin:-<none>}'. Nothing was changed; choose another --dest or remove that directory yourself."
fi
[[ -e $dest ]] && die "$dest exists and is not a finished runtime. Nothing was changed."

downloads=${FASTTAGGER_DOWNLOADS:-$HOME/.cache/fasttagger/downloads}
mkdir -p "$downloads" "$(dirname "$dest")"
work=$dest.partial.$$
mkdir "$work"
echo "fetch_runtime: building $platform in $work"

count=$(jq -r --arg p "$platform" '.platforms[$p].artifacts | length' "$manifest")
for ((i = 0; i < count; i++)); do
  field() { jq -r --arg p "$platform" --argjson i "$i" ".platforms[\$p].artifacts[\$i]$1" "$manifest"; }
  file=$(field .file) sha=$(field .sha256) kind=$(field .kind) prefix=$(field .prefix) into=$(field .into)
  cached=$downloads/$sha-$file
  if [[ ! -f $cached || $(sha256_of "$cached") != "$sha" ]]; then
    got=0
    while IFS= read -r url; do
      echo "fetch_runtime: downloading $file from $url"
      if curl -fsSL --retry 2 -A "$agent" -o "$cached.part.$$" "$url" </dev/null \
        && [[ $(sha256_of "$cached.part.$$") == "$sha" ]]; then
        mv "$cached.part.$$" "$cached"
        got=1
        break
      fi
      echo "fetch_runtime: WARN $url did not give a file with the pinned SHA-256" >&2
    done < <(field '.urls[]')
    ((got)) || die "could not get $file with SHA-256 $sha from any pinned URL (work directory kept: $work)"
  fi
  echo "fetch_runtime: verified $file ($sha)"

  mkdir -p "$work/$into"
  members=()
  while IFS= read -r m; do members+=("$prefix/$m"); done < <(field '.members[]')
  case $kind in
    tar.gz) tar -xzf "$cached" -C "$work/$into" --strip-components=1 "${members[@]}" ;;
    zip)
      command -v unzip >/dev/null 2>&1 || die "unzip is not on PATH"
      mkdir "$work/.unzip"
      unzip -q "$cached" -d "$work/.unzip"
      # A zip may unpack its directories read-only, and a directory can only be moved when
      # its owner may write to it.
      chmod -R u+rwX "$work/.unzip"
      for m in "${members[@]}"; do
        [[ -e $work/.unzip/$m ]] || die "$file has no member $m (work directory kept: $work)"
        mv "$work/.unzip/$m" "$work/$into/"
      done
      rmdir "$work/.unzip/$prefix" "$work/.unzip" 2>/dev/null \
        || die "$file holds members that the manifest does not list (work directory kept: $work)"
      ;;
    *) die "unknown artifact kind '$kind' for $file" ;;
  esac
  while IFS=$'\t' read -r from to; do
    [[ -n $from ]] || continue
    mv "$work/$into/$from" "$work/$into/$to"
  done < <(field '.rename // {} | to_entries[] | [.key, .value] | @tsv')
done

cp "$config_src" "$work/exiftool.config"

# The file list: regular files sorted by path, then symbolic links sorted by path.
list=$work/runtime-files.sha256
(
  cd "$work" || exit 1
  export LC_ALL=C
  find . -type f ! -name runtime-files.sha256 -print0 | sort -z | xargs -0 "${hasher[@]}" \
    | sed -e 's/^\([0-9a-f]\{64\}\) [ *]\.\//\1  /'
  find . -type l | sort | while IFS= read -r l; do
    printf 'symlink:%s  %s\n' "$(readlink "$l")" "${l#./}"
  done
) >"$list"
# sha256sum escapes a name with a backslash or a line break; such a name is refused, not guessed.
if grep -q -v -E '^([0-9a-f]{64}|symlink:[^ ]+)  [^\\]+$' "$list"; then
  die "a file name of the runtime cannot be listed safely (work directory kept: $work)"
fi
tree=$(sha256_of "$list")
files=$(wc -l <"$list" | tr -d ' ')

jq -n --arg platform "$platform" --arg tree "$tree" --argjson files "$files" \
  --slurpfile m "$manifest" \
  '{platform: $platform, tree_sha256: $tree, file_count: $files,
    exiftool_version: $m[0].exiftool.version,
    perl_version: ($m[0].platforms[$platform].perl // $m[0].perl).version,
    artifacts: [$m[0].platforms[$platform].artifacts[] | {file, sha256}],
    built_by: "tools/fetch_runtime.sh"}' >"$work/RUNTIME.json"

if [[ -z $pin ]]; then
  echo "fetch_runtime: UNPINNED $platform: tree_sha256=$tree file_count=$files"
  echo "fetch_runtime: record that digest in runtime/manifest.json, then run this script again"
elif [[ $tree != "$pin" ]]; then
  die "the unpacked runtime has the tree digest $tree, but the manifest pins $pin (work directory kept: $work)"
fi

mv "$work" "$dest"
echo "fetch_runtime: installed: $dest (tree $tree, $files files)"
