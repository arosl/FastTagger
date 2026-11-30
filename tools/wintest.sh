#!/usr/bin/env bash
# tools/wintest.sh - run FastTagger's tests on a Windows x64 machine over SSH (SPEC.md §17). Windows
# is a release-blocking platform, and this development host is not one.
#
# Nothing is compiled or installed on the Windows machine. The script:
#   1. cross-compiles here, for x86_64-pc-windows-gnu, the test programs of `cargo test
#      --workspace`, the application and the demo (rustup target; mingw-w64 for SQLite's C code).
#      The debug information is line tables only: with all of it, each test program of the
#      window is more than 500 MB;
#   2. bundles them with the tracked files of the public tree (some tests read them; the files that
#      .gitattributes marks export-ignore stay here), the oracle of
#      the tests (tools/fetch_runtime.sh --platform windows-x64) and, when FASTTAGGER_CORPUS is
#      set, the tracked files of the private corpus;
#   3. copies the bundle to a new folder in the temp folder of the SSH account, unpacks it there
#      and runs every test program the way `cargo test` runs it (tools/wintest.ps1). The tests are
#      told which extensions of the Microsoft Store that decode HEICs the account has; where it
#      lacks one, the script registers it for the account (Add-AppxPackage -RegisterByFamilyName:
#      HEIF, then HEVC too) and runs the tests of the pictures of HEICs again in each state;
#   4. brings the output back and writes tests.log (the output of every program) and
#      summary.tsv next to it;
#   5. deletes the remote folder.
#
# Usage: tools/wintest.sh [options]
#   --scale N        also run the Gate A measurement (crates/fasttagger/tests/scale.rs in a
#                    release build) with N photos, for both kinds of folder
#   --perf           also run the performance measurement before the migration release
#                    (crates/fasttagger/tests/perf.rs in a release build, FASTTAGGER_PERF_SIZE=full);
#                    with --only perf it runs alone, beside the check of that program
#   --window-mcp     also use the window through its MCP server, without a display (a `ui-test`
#                    build, SPEC.md §12.4); with --only, also when the text does not match it
#   --samba          also run the recovery suite and the file operations (and with --window-mcp the
#                    window's writes, an_agent_writes_..._and_restores_them) with their photos on
#                    the Samba share that tools/samba_share.sh serves on this host: run this script
#                    as its COMMAND. The Windows machine reaches it through a remote forward of its
#                    SSH connection, at port 4445 of its loopback, under the name ft-samba, which
#                    the administrator adds to its hosts file for the run. Needs Windows 11 24H2
#                    or later (net use /TCPPORT) and FASTTAGGER_WIN_ADMIN_SSH. Its runs end in
#                    -on-samba, so --only samba runs them alone
#   --only TEXT      only the test programs whose name holds TEXT
#   --without-oracle leave the oracle here: the comparisons with it report NOT_RUN, and everything
#                    else must pass (SPEC.md §10.1)
#   --out DIR       where the results go (a new folder; default target/wintest/<UTC time>)
#   --timeout SEC    the time limit of one test program (default 3600)
#   --keep           leave the remote folder where it is
#
# The Windows machine is named by SSH destinations in the environment:
#   FASTTAGGER_WIN_SSH         a standard account. Every test runs as it.
#   FASTTAGGER_WIN_ADMIN_SSH   optional: an administrator of the same machine. It makes what
#                              some tests need: a network share, a volume with exFAT, the root of
#                              a sync and a folder for the mark of one (the recovery suite and the
#                              file operations run again with their photos on each), a file that belongs to another
#                              account, and a small volume with NTFS (a disk that is really full);
#                              the volumes are virtual disks in files. And it runs again the tests
#                              of what only an administrator may make (symbolic links). Without it
#                              those tests report NOT_RUN. With --scale it also traces the file
#                              operations of the window's thread; without it the measurement says
#                              nothing about that thread.
# On this development host the machine is the Windows test VM: `vm run -- tools/wintest.sh`
# resets it to its clean state and sets WDVM_ALIAS and WDVM_ADMIN_ALIAS, which this script uses
# when the two variables above are not set. That VM is a test machine: a run in it never stands
# for acceptance on a real desktop.
#
# The machine needs OpenSSH, Windows PowerShell and tar.exe (all part of Windows 10 and 11), and
# no network. Exit: 0 every program passed; 1 a program or the build failed; 2 refused or usage.
set -euo pipefail

usage() { sed -n '2,/^set -euo/p' "$0" | sed '$d; s/^# \{0,1\}//'; }
die() { echo "wintest: $*" >&2; exit 2; }

scale="" only="" out="" timeout=3600 keep=false window_mcp=false oracle=true samba=false perf=false
while (($#)); do
  case $1 in
    --scale) scale=${2:?--scale needs a number of photos}; shift 2 ;;
    --perf) perf=true; shift ;;
    --window-mcp) window_mcp=true; shift ;;
    --samba) samba=true; shift ;;
    --only) only=${2:?--only needs a text}; shift 2 ;;
    --without-oracle) oracle=false; shift ;;
    --out) out=${2:?--out needs a folder}; shift 2 ;;
    --timeout) timeout=${2:?--timeout needs a number of seconds}; shift 2 ;;
    --keep) keep=true; shift ;;
    -h | --help) usage; exit 0 ;;
    *) die "unknown argument $1 (see --help)" ;;
  esac
done
[[ $timeout =~ ^[1-9][0-9]*$ ]] || die "--timeout must be a whole number of seconds"
[[ -z $scale || $scale =~ ^[1-9][0-9]*$ ]] || die "--scale must be a whole number of photos"

top=$(git rev-parse --show-toplevel 2>/dev/null) || die "not in the repository"
cd "$top" || die "cannot enter $top"
user=${FASTTAGGER_WIN_SSH:-${WDVM_ALIAS:-}}
admin=${FASTTAGGER_WIN_ADMIN_SSH:-${WDVM_ADMIN_ALIAS:-}}
[[ -n $user ]] || die "no Windows machine: set FASTTAGGER_WIN_SSH, or run inside 'vm run' (see --help)"
for tool in cargo jq tar scp ssh iconv base64 unzip x86_64-w64-mingw32-gcc; do
  command -v "$tool" >/dev/null 2>&1 || die "$tool is not on PATH"
done
if $samba; then
  [[ -n ${FASTTAGGER_SAMBA_ADDRESS:-} && -n ${FASTTAGGER_SAMBA_PASSWORD:-} ]] \
    || die "--samba: run as the COMMAND of tools/samba_share.sh"
  [[ -n $admin ]] || die "--samba needs an administrator of the Windows machine (FASTTAGGER_WIN_ADMIN_SSH)"
fi
samba_port=4445 samba_name=ft-samba
triple=x86_64-pc-windows-gnu
prepared='C:\fasttagger-test-share' # what the administrator prepares is in this folder
unset CARGO_TARGET_DIR
export CARGO_PROFILE_DEV_DEBUG=line-tables-only

stamp=$(date -u +%Y%m%dT%H%M%SZ)
out=${out:-target/wintest/$stamp}
[[ ! -e $out ]] || die "$out exists already; give a new folder"
mkdir -p "$out"
out=$(cd "$out" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/fasttagger-wintest.XXXXXX")
stage=$work/stage
mkdir -p "$stage/bin" "$stage/src" "$stage/runtime"
log() { echo "wintest: $*" | tee -a "$out/wintest.log"; }

# ---- 1. build ---------------------------------------------------------------------------

# built ARGS... runs a cargo build and prints "package folder, kind, name, file" of every
# executable that it made.
built() {
  if ! cargo "$@" --target "$triple" --message-format=json >"$work/build.json" 2>>"$out/build.log"; then
    jq -r 'select(.reason == "compiler-message") | .message.rendered' "$work/build.json" >>"$out/build.log" 2>/dev/null || true
    log "the build failed: cargo $* (see $out/build.log)"
    exit 1
  fi
  jq -r --arg top "$top/" 'select(.reason == "compiler-artifact" and .executable != null)
    | [(.manifest_path | ltrimstr($top) | rtrimstr("/Cargo.toml")), .target.kind[0], .target.name, .executable] | @tsv' \
    "$work/build.json"
}

log "building for $triple at $(git rev-parse --short HEAD)$(git diff --quiet HEAD -- || echo ' with uncommitted changes')"
: >"$stage/manifest.tsv"
: >"$stage/manifest-admin.tsv"
# The order of `cargo test`: package by package; the library's tests, the binary's, then the
# test files by name.
tests=$(built test --workspace --no-run | awk -F'\t' '$2 == "lib" || $2 == "bin" || $2 == "test"' \
  | awk -F'\t' '{ rank = ($2 == "lib") ? 0 : ($2 == "bin") ? 1 : 2; print $1 "\t" rank "\t" $0 }' | sort -t$'\t' -k1,1 -k2,2n -k5,5 | cut -f3-)
while IFS=$'\t' read -r folder kind name file; do
  [[ -n $folder ]] || continue
  # `cargo test --no-run` also builds the application itself; its tests are the file with a hash.
  if [[ $(basename "$file") != *-*.exe ]]; then
    cp "$file" "$stage/bin/"
    continue
  fi
  staged=${folder##*/}.$kind.$name
  cp "$file" "$stage/bin/$staged.exe"
  with=""
  # These start the application.
  if [[ $staged == fasttagger.test.agent || $staged == fasttagger.test.window ]]; then with='FASTTAGGER_BIN=%OUT%\..\bin\fasttagger.exe'; fi
  if [[ -z $only || $staged == *"$only"* ]]; then
    printf '%s\t%s\t%s\t%s\t%s\n' "$staged" "$staged" "${folder//\//\\}" "" "$with" >>"$stage/manifest.tsv"
  fi
done <<<"$tests"

core=crates/fasttagger-core
# What only an administrator may make on Windows: symbolic links.
for extra in "lib.fasttagger_core fsops::" "test.pipeline links_sidecars_and_protected_files_are_refused" \
  "test.recovery links_and_renames_during_the_transaction_are_conflicts a_file_that_is_not_the_recorded_copy_is_not_removed"; do
  printf '%s\t%s\t%s\t%s\t%s\n' "fasttagger-core.${extra%% *}" "fasttagger-core.${extra%% *}" \
    "${core//\//\\}" "${extra#* } --nocapture" "" >>"$stage/manifest-admin.tsv"
done

if [[ -z $only ]]; then
  demo=$(built build -p fasttagger-core --example demo | awk -F'\t' '$2 == "example" { print $4 }')
  cp "$demo" "$stage/bin/demo.exe"
  # cmd.exe puts the account's temp folder in the place of %TEMP%.
  printf '%s\t%s\t%s\t%s\t%s\n' selftest fasttagger 'crates\fasttagger' '--selftest --data-dir "%TEMP%\fasttagger-selftest"' "" >>"$stage/manifest.tsv"
  printf '%s\t%s\t%s\t%s\t%s\n' selftest-json fasttagger 'crates\fasttagger' '--selftest --json --data-dir "%TEMP%\fasttagger-selftest"' "" >>"$stage/manifest.tsv"
  printf '%s\t%s\t%s\t%s\t%s\n' demo demo "${core//\//\\}" "" "" >>"$stage/manifest.tsv"
fi
if $window_mcp; then
  # Last: the feature makes the application and its tests again.
  driven=$(built test -p fasttagger --features ui-test --test window_mcp --no-run)
  cp "$(awk -F'\t' '$2 == "test" { print $4 }' <<<"$driven")" "$stage/bin/fasttagger.window_mcp.exe"
  cp "$(awk -F'\t' '$2 == "bin" { print $4 }' <<<"$driven")" "$stage/bin/fasttagger.ui-test.exe"
  printf '%s\t%s\t%s\t%s\t%s\n' window-mcp fasttagger.window_mcp 'crates\fasttagger' "--nocapture" \
    'FASTTAGGER_UI_TEST_BIN=%OUT%\..\bin\fasttagger.ui-test.exe|FASTTAGGER_SCREENSHOT_DIR=%OUT%\screenshots' >>"$stage/manifest.tsv"
fi
if [[ -n $scale ]]; then
  measure=$(built test --release -p fasttagger --test scale --no-run | awk -F'\t' '$2 == "test" { print $4 }')
  cp "$measure" "$stage/bin/fasttagger.release.scale.exe"
  # With an administrator, the file operations of the window's thread are traced (see below).
  traced=${admin:+"|FASTTAGGER_SCALE_IO_TRACE=$prepared\\io-trace"}
  for kind in plain camera; do
    printf '%s\t%s\t%s\t%s\t%s\n' "gate-a-$scale-$kind" fasttagger.release.scale 'crates\fasttagger' "" \
      "FASTTAGGER_SCALE_COUNT=$scale|FASTTAGGER_SCALE_PROFILE=$kind|FASTTAGGER_SCALE_REPORT=%OUT%\\gate-a-$scale-$kind.json$traced" >>"$stage/manifest.tsv"
  done
fi
if $perf; then
  measure=$(built test --release -p fasttagger --test perf --no-run | awk -F'\t' '$2 == "test" { print $4 }')
  cp "$measure" "$stage/bin/fasttagger.release.perf.exe"
  printf '%s\t%s\t%s\t%s\t%s\n' perf-full fasttagger.release.perf 'crates\fasttagger' "" \
    "FASTTAGGER_PERF_SIZE=full|FASTTAGGER_PERF_REPORT=%OUT%\\perf-full.json" >>"$stage/manifest.tsv"
fi
: >"$stage/manifest-samba.tsv"
if $samba; then
  unc="\\\\$samba_name\\${FASTTAGGER_SAMBA_SHARE:-photos}"
  for suite in recovery files; do
    # The record names each run by its list as well: recovery-on-samba.
    printf '%s\t%s\t%s\t%s\t%s\n' "$suite" "fasttagger-core.test.$suite" "${core//\//\\}" "" \
      "FASTTAGGER_TEST_PHOTOS_IN=$unc\\photos|FASTTAGGER_TEST_OTHER_VOLUMES=$unc\\volume" >>"$stage/manifest-samba.tsv"
  done
  if $window_mcp; then
    printf '%s\t%s\t%s\t%s\t%s\n' window-mcp fasttagger.window_mcp 'crates\fasttagger' \
      "an_agent_writes_keywords_a_caption_and_a_title_on_five_photos_and_restores_them --exact --nocapture" \
      "FASTTAGGER_UI_TEST_BIN=%OUT%\\..\\bin\\fasttagger.ui-test.exe|FASTTAGGER_SCREENSHOT_DIR=%OUT%\\screenshots|FASTTAGGER_TEST_PHOTOS_IN=$unc\\photos" \
      >>"$stage/manifest-samba.tsv"
  fi
fi
[[ -s $stage/manifest.tsv || -s $stage/manifest-samba.tsv ]] || die "no test program matches --only $only"

# ---- 2. bundle --------------------------------------------------------------------------

git ls-files -z -- . ':(exclude,attr:export-ignore)' | tar --null --ignore-failed-read -T - -cf - 2>/dev/null | tar -xf - -C "$stage/src"
if $oracle; then
  pin=$(jq -r '.platforms["windows-x64"].tree_sha256' runtime/manifest.json)
  tools/fetch_runtime.sh --platform windows-x64 --dest "$stage/runtime/windows-x64-${pin:0:16}" >>"$out/build.log" 2>&1 \
    || { log "the oracle's runtime for Windows could not be put together (see $out/build.log)"; exit 1; }
else
  log "the oracle is not there: the comparisons with it report NOT_RUN"
fi
corpus=${FASTTAGGER_CORPUS:-}
if [[ -n $corpus ]]; then
  [[ -z $(git -C "$corpus" status --porcelain) ]] || die "the corpus clone $corpus has changes; the tests need it as its commit has it"
  mkdir -p "$stage/corpus/.git"
  git -C "$corpus" ls-files -z | tar -C "$corpus" --null -T - -cf - | tar -xf - -C "$stage/corpus"
  # The copy has no history. It says its commit where git keeps the commit of a checkout that
  # is on no branch; the tests check every file against the manifest anyway.
  git -C "$corpus" rev-parse HEAD >"$stage/corpus/.git/HEAD"
  log "the private corpus goes along (commit $(git -C "$corpus" rev-parse --short HEAD)); it is deleted there after the run"
else
  log "FASTTAGGER_CORPUS is not set: the corpus tests will report NOT_RUN"
fi
cp tools/wintest.ps1 "$stage/wintest.ps1"
(cd "$stage" && tar -czf "$work/bundle.tgz" -- *)
log "bundle: $(du -h "$work/bundle.tgz" | cut -f1), $(wc -l <"$stage/manifest.tsv") runs"

# ---- 3. the Windows machine ---------------------------------------------------------------

ssh_opts=(-o BatchMode=yes -o ConnectTimeout=30 -o ServerAliveInterval=30)
# remote ACCOUNT SCRIPT runs a PowerShell script there. -EncodedCommand works whatever the
# account's shell is.
remote() {
  local encoded
  encoded=$(printf '%s' "\$ProgressPreference = 'SilentlyContinue'; $2" | iconv -f UTF-8 -t UTF-16LE | base64 -w0)
  ssh "${ssh_opts[@]}" "$1" powershell.exe -NoProfile -NonInteractive -EncodedCommand "$encoded"
}
quoted() { printf '%s' "${1//\'/\'\'}"; } # the body of a PowerShell single-quoted string
# runner prints the PowerShell text that calls tools/wintest.ps1 in the remote folder. The
# script's text is read and called: a Windows installation as it comes does not run a script
# file by its name.
runner() { printf "& ([scriptblock]::Create([IO.File]::ReadAllText('%s\\\\wintest.ps1'))) -Root '%s'" "$(quoted "$dir")" "$(quoted "$dir")"; }

folder=fasttagger-wintest-$stamp-$$
dir=""
hosts_line="127.0.0.1 $samba_name"
hosts_file='$env:SystemRoot\System32\drivers\etc\hosts'
named=false
cleanup() {
  local status=$?
  if $named; then
    remote "$admin" "\$h = \"$hosts_file\"; \$kept = @(Get-Content -LiteralPath \$h | Where-Object { \$_ -ne '$hosts_line' }); Set-Content -LiteralPath \$h -Value \$kept -Encoding ASCII" \
      || log "WARNING: the line '$hosts_line' was not removed from the hosts file"
  fi
  [[ ! -S $work/samba.sock ]] || ssh -S "$work/samba.sock" -O exit "$user" 2>/dev/null || true
  if [[ -n $dir ]] && ! $keep; then
    # Only a folder that this script made, in the temp folder of the account; the check runs there.
    remote "$user" "\$d = [IO.Path]::GetFullPath('$(quoted "$dir")'); \$base = [IO.Path]::GetFullPath([IO.Path]::GetTempPath()); if (-not \$d.StartsWith(\$base, [StringComparison]::OrdinalIgnoreCase) -or (Split-Path -Leaf \$d) -notlike 'fasttagger-wintest-*') { exit 4 }; Remove-Item -LiteralPath \$d -Recurse -Force -ErrorAction SilentlyContinue; if (Test-Path -LiteralPath \$d) { exit 5 }" \
      || log "WARNING: the remote folder $folder was not deleted"
  fi
  rm -rf -- "$work"
  exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

dir=$(remote "$user" "\$d = Join-Path ([IO.Path]::GetTempPath()) '$folder'; New-Item -ItemType Directory -Path \$d | Out-Null; [IO.Path]::GetFullPath(\$d)" | tr -d '\r' | tail -n 1)
[[ $dir == *"\\$folder" ]] || { log "unexpected remote folder '$dir'"; dir=""; exit 2; }
log "remote folder: $folder in the temp folder of the account"

# The output is kept as evidence, so it names no account and no computer: what comes back gets
# %USERPROFILE%, <account> and <computer> in the place of the profile folder, of the account
# after the computer's name, and of the computer's name.
escaped() { printf '%s' "$1" | sed 's/[][\\.*^$/]/\\&/g'; }
# hide TEXT PLACEHOLDER adds the sed commands for TEXT as it is written and as a program writes
# it inside a string, with each backslash twice.
hide() {
  [[ -n $1 ]] || return 0
  local twice=${1//\\/\\\\} put=${2//\\/\\\\}
  printf 's/%s/%s/gI\n' "$(escaped "$twice")" "${put//\\/\\\\}" "$(escaped "$1")" "$put" >>"$work/names.sed"
}
: >"$work/names.sed"
for account in "$user" $admin; do
  mapfile -t who < <(remote "$account" "\$env:USERPROFILE; \$env:USERNAME; \$env:COMPUTERNAME" | tr -d '\r')
  [[ ${#who[@]} -eq 3 ]] || { log "the Windows machine did not say who the account is"; exit 2; }
  hide "${who[0]}" '%USERPROFILE%'
  hide "${who[2]}\\${who[1]}" '<computer>\<account>'
  printf 's/\\b%s\\b/<computer>/gI\n' "$(escaped "${who[2]}")" >>"$work/names.sed"
done
scp -q "${ssh_opts[@]}" "$work/bundle.tgz" "$user:${dir//\\//}/bundle.tgz"
remote "$user" "\$ErrorActionPreference = 'Stop'; Set-Location -LiteralPath '$(quoted "$dir")'; & tar.exe -xzf bundle.tgz; if (\$LASTEXITCODE) { exit \$LASTEXITCODE }; Remove-Item -LiteralPath bundle.tgz"

share="" foreign="" small="" volumes="" sync_root=""
if [[ -n $admin ]]; then
  # The administrator may read the standard account's folder, and so the script in it. It makes
  # a network share, in it a file of its own that everybody may write to, two small volumes, and a
  # folder that Windows takes for one of a synchronisation program.
  made=$(remote "$admin" "$(runner) -Prepare '$prepared'" | tr -d '\r') || made=""
  share=$(sed -n 's/^share //p' <<<"$made" | tail -n 1)
  small=$(sed -n 's/^small //p' <<<"$made" | tail -n 1)
  exfat=$(sed -n 's/^exfat //p' <<<"$made" | tail -n 1)
  sync_root=$(sed -n 's/^sync-root //p' <<<"$made" | tail -n 1)
  marked=$(sed -n 's/^marked-folder //p' <<<"$made" | tail -n 1)
  if [[ $share == '\\'* ]]; then
    foreign="$prepared\\other-owner\\photo.jpg"
  else
    log "the administrator could not prepare the machine; what needs it will report NOT_RUN"
    share="" small="" exfat="" sync_root="" marked=""
  fi
  [[ -n $small || -z $share ]] || log "no small volume could be made; the test of a full disk will report NOT_RUN"
  [[ -n $exfat || -z $share ]] || log "no volume with exFAT could be made; nothing runs there"
  [[ -n $sync_root || -z $share ]] || log "no root of a sync could be made; nothing runs there"
  volumes=$share${exfat:+;$exfat}
  # The recovery suite and the file operations again, with their photos on each of these and
  # everything else where it was. The list is sent on its own: it names what has only just been made.
  : >"$stage/manifest-volumes.tsv"
  for suite in fasttagger-core.test.recovery fasttagger-core.test.files; do
    for place in "share=$share" "exfat=$exfat" "sync-root=$sync_root" "marked-folder=$marked"; do
      run_name=$suite-on-${place%%=*}
      if [[ -n ${place#*=} && (-z $only || $run_name == *"$only"*) ]]; then
        mark=""
        [[ $place != marked-folder=* ]] || mark='|FASTTAGGER_TEST_PHOTOS_MARKED=1'
        printf '%s\t%s\t%s\t%s\t%s\n' "$run_name" "$suite" "${core//\//\\}" "" \
          "FASTTAGGER_TEST_PHOTOS_IN=${place#*=}$mark" >>"$stage/manifest-volumes.tsv"
      fi
    done
  done
  [[ ! -s $stage/manifest-volumes.tsv ]] \
    || scp -q "${ssh_opts[@]}" "$stage/manifest-volumes.tsv" "$user:${dir//\\//}/manifest-volumes.tsv"
fi
# Whether a virus scanner watches every file in real time while the tests write: only the
# administrator may ask Microsoft Defender. The tests are told, and the record says it.
scanner=""
if [[ -n $admin ]]; then
  scanner=$(remote "$admin" "\$s = Get-MpComputerStatus -ErrorAction SilentlyContinue; if (\$s -and \$s.RealTimeProtectionEnabled -and \$s.OnAccessProtectionEnabled) { 'Microsoft Defender Antivirus ' + \$s.AMProductVersion + ' with real-time protection' }" \
    | tr -d '\r' | tail -n 1) || scanner=""
fi
log "virus scanner: ${scanner:-none known to watch in real time}"

run() { # run ACCOUNT RESULTS MANIFEST [HEIC-DECODERS [SHARE-TO-CONNECT]]
  local status=0
  remote "$1" "$(runner) -Out '$2' -Manifest '$3' -TimeoutSec $timeout -OtherVolumes '$(quoted "$volumes")' -Share '$(quoted "${share:+$share;$prepared}")' -SyncRoot '$(quoted "$sync_root")' -OtherOwner '$(quoted "$foreign")' -SmallVolume '$(quoted "$small")' -HeicDecoders '${4:-}' -VirusScanner '$(quoted "$scanner")' -Map '$(quoted "${5:-}")'" \
    | tee -a "$out/wintest.log" || status=$?
  remote "$1" "Set-Location -LiteralPath '$(quoted "$dir")'; & tar.exe -czf '$2.tgz' '$2'; exit \$LASTEXITCODE" || true
  scp -q "${ssh_opts[@]}" "$1:${dir//\\//}/$2.tgz" "$work/$2.tgz" && tar -xzf "$work/$2.tgz" -C "$out" || status=1
  find "$out/$2" -type f -exec sed -i -f "$work/names.sed" {} + 2>/dev/null || status=1
  # Every run of the list must have reported: a runner that did not start reports nothing, and
  # nothing is not a pass.
  if [[ $(grep -c . "$out/$2/results.tsv" 2>/dev/null || true) != "$(grep -c . "$stage/$3")" ]]; then
    log "not every run of $3 reported a result"
    status=1
  fi
  return "$status"
}

failed=0
# The measurement of Gate A asks for a trace of its file operations, which only an administrator
# may make. A measurement that asks and gets none fails. The side that answers ends when the runs
# are over (the file "quit"), or by its own time limit.
tracer=""
if [[ -n $scale && -n $admin ]]; then
  # The folder gets its permissions from the one that the administrator prepared. The limit
  # covers every run of the list, since the measurements are its last.
  remote "$admin" "New-Item -ItemType Directory -Force -Path '$prepared\\io-trace' | Out-Null; Get-ChildItem -LiteralPath '$prepared\\io-trace' -File | Remove-Item" \
    || log "the folder for the trace could not be made"
  remote "$admin" "$(runner) -Trace '$prepared\\io-trace' -TimeoutSec $((timeout * $(wc -l <"$stage/manifest.tsv")))" >>"$out/wintest.log" 2>&1 &
  tracer=$!
fi
# The pictures of HEICs need extensions of the Microsoft Store, which each account has or has not: the
# tests are told which, and run again after the account got the one that it lacks.
heic_decoders() {
  remote "$user" "\$heif = [bool](Get-AppxPackage -Name Microsoft.HEIFImageExtension); \$hevc = [bool](Get-AppxPackage -Name Microsoft.HEVCVideoExtension); if (\$heif -and \$hevc) { 'both' } elseif (\$heif) { 'heif' } elseif (\$hevc) { 'hevc' } else { 'none' }" \
    | tr -d '\r' | tail -n 1
}
heic=$(heic_decoders) || heic=""
[[ $heic =~ ^(none|heif|hevc|both)$ ]] || { log "the Windows machine did not say which HEIC extensions the account has"; heic=""; }
if [[ -s $stage/manifest.tsv ]]; then
  log "running as the standard account (time limit $timeout s each; HEIC extensions: ${heic:-unknown})"
  run "$user" results manifest.tsv "$heic" || failed=1
fi
if [[ -n $tracer ]]; then
  remote "$admin" "New-Item -ItemType File -Force -Path '$prepared\\io-trace\\quit' | Out-Null" || log "the trace could not be told to end"
  wait "$tracer" || { log "the administrator's side of the trace failed"; failed=1; }
  # A trace that was recorded is in the reports; one that was not has failed its measurement.
fi
if [[ -s $stage/manifest-volumes.tsv ]]; then
  log "running the recovery suite and the file operations again with their photos in other places: $share $exfat $sync_root $marked"
  run "$user" results-on-volumes manifest-volumes.tsv || failed=1
fi
if [[ -s $stage/manifest-samba.tsv ]]; then
  log "the Samba share: ${FASTTAGGER_SAMBA_ABOUT:-a server of tools/samba_share.sh}"
  # The machine reaches the server at its own loopback, by a name that is not its own.
  if ssh "${ssh_opts[@]}" -M -S "$work/samba.sock" -f -N -o ExitOnForwardFailure=yes \
    -R "127.0.0.1:$samba_port:$FASTTAGGER_SAMBA_ADDRESS" "$user" \
    && remote "$admin" "Add-Content -LiteralPath \"$hosts_file\" -Value \"\`r\`n$hosts_line\" -Encoding ASCII"; then
    named=true
    scp -q "${ssh_opts[@]}" "$stage/manifest-samba.tsv" "$user:${dir//\\//}/manifest-samba.tsv"
    log "running the recovery suite and the file operations$($window_mcp && echo ', and the window,') with their photos on $unc"
    run "$user" results-on-samba manifest-samba.tsv "" \
      "$unc|$samba_port|$samba_name\\${FASTTAGGER_SAMBA_USER:-fasttagger}|$FASTTAGGER_SAMBA_PASSWORD" || failed=1
  else
    log "the Windows machine could not be given the way to the Samba share"
    failed=1
  fi
fi
: >"$stage/manifest-heic.tsv"
for heic_run in "heic-pictures fasttagger-core.test.heic_pictures ${core//\//\\} " \
  "windows-properties-heics fasttagger-core.test.windows_properties ${core//\//\\} " \
  "window-heics fasttagger.test.window crates\\fasttagger heics_show"; do
  read -r run_name program package arguments <<<"$heic_run"
  if [[ -z $only || $run_name == *"$only"* || $program == *"$only"* ]]; then
    printf '%s\t%s\t%s\t%s\t%s\n' "$run_name" "$program" "$package" "$arguments" "" >>"$stage/manifest-heic.tsv"
  fi
done
for wanted in heif both; do
  [[ -s $stage/manifest-heic.tsv && -n $heic && $heic != both ]] || break
  [[ $wanted == both || $heic == none ]] || continue
  # HEIF first (the picture then lacks HEVC alone), then HEVC as well.
  for family in Microsoft.HEIFImageExtension Microsoft.HEVCVideoExtension; do
    [[ $wanted == both || $family == Microsoft.HEIFImageExtension ]] || continue
    remote "$user" "Add-AppxPackage -RegisterByFamilyName -MainPackage ${family}_8wekyb3d8bbwe -ErrorAction Stop" >>"$out/wintest.log" 2>&1 \
      || log "$family could not be registered for the account"
  done
  now=$(heic_decoders) || now=""
  if [[ $now == "$heic" || ! $now =~ ^(none|heif|hevc|both)$ ]]; then
    log "the HEIC extensions of the account stayed ${now:-unknown}: the pictures of HEICs with $wanted are NOT_RUN"
    break
  fi
  heic=$now
  scp -q "${ssh_opts[@]}" "$stage/manifest-heic.tsv" "$user:${dir//\\//}/manifest-heic.tsv"
  log "running the pictures of HEICs again, now that the account has the HEIC extensions: $heic"
  run "$user" "results-with-$heic" manifest-heic.tsv "$heic" || failed=1
done

if [[ -n $admin && -z $only ]]; then
  log "running again, as the administrator, what only an administrator may set up"
  run "$admin" results-as-administrator manifest-admin.tsv || failed=1
fi

# ---- 4. the record ------------------------------------------------------------------------

{
  echo "FastTagger tests on Windows: tools/wintest.sh${scale:+ --scale $scale}$($perf && echo ' --perf')${only:+ --only $only}"
  echo "revision: $(git rev-parse HEAD)$(git diff --quiet HEAD -- || echo ' with uncommitted changes')"
  echo "built on: $(uname -sm), $(rustc --version), target $triple, $(x86_64-w64-mingw32-gcc --version | head -n 1)"
  # Windows PowerShell starts a UTF-8 file with a byte order mark.
  cat "$out"/results/system.txt "$out"/results-on-samba/system.txt 2>/dev/null | head -n 5 | tr -d '\r' | sed 's/^\xef\xbb\xbf//' || true
  if [[ -n $scanner ]]; then
    echo "virus scanner: $scanner"
  elif [[ -n $admin ]]; then
    echo "virus scanner: none watches in real time"
  else
    echo "virus scanner: not known (no administrator could ask)"
  fi
  if [[ -n $corpus ]]; then
    echo "corpus: commit $(git -C "$corpus" rev-parse HEAD)"
  else
    echo "corpus: not given; the corpus tests report NOT_RUN"
  fi
  if $samba; then
    echo "samba share: $unc at port $samba_port of the machine's loopback, forwarded to tools/samba_share.sh: ${FASTTAGGER_SAMBA_ABOUT:-}"
    tr -d '\r' <"$out/results-on-samba/connection.txt" 2>/dev/null | sed 's/^\xef\xbb\xbf//' | grep . || true
  fi
} >"$out/tests.log"
printf 'run\texit\tseconds\tpassed\tfailed\tignored\n' >"$out/summary.tsv"
for results in results results-on-volumes results-on-samba results-with-heif results-with-hevc results-with-both results-as-administrator; do
  [[ -f $out/$results/results.tsv ]] || continue
  while IFS=$'\t' read -r name code seconds; do
    seconds=${seconds%$'\r'}
    [[ -n $name ]] || continue
    text=$out/$results/$name.log
    {
      echo
      echo "     Running $name${results#results} (exit $code, $seconds s)"
      tr -d '\r' <"$text"
    } >>"$out/tests.log"
    counts=$(tr -d '\r' <"$text" | sed -n 's/^test result: [a-zA-Z]*\. \([0-9]*\) passed; \([0-9]*\) failed; \([0-9]*\) ignored.*/\1\t\2\t\3/p; s/^gui result: \([0-9]*\) passed; \([0-9]*\) failed.*/\1\t\2\t0/p' | tail -n 1)
    printf '%s\t%s\t%s\t%s\n' "$name${results#results}" "$code" "$seconds" "${counts:-$'\t\t'}" >>"$out/summary.tsv"
  done <"$out/$results/results.tsv"
done
column -t -s $'\t' "$out/summary.tsv" | tee -a "$out/wintest.log"
if ((failed)); then
  log "FAILED (the output of every program: $out/tests.log)"
  exit 1
fi
log "all runs passed (the output of every program: $out/tests.log)"
