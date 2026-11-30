#!/usr/bin/env bash
# tools/clean_machine_selftest.sh - the clean-machine self-test of the Windows release asset (SPEC.md
# §17.4 "the clean-machine self-test", §18.3, check P of §19): install the zip on a Windows x64 machine that holds
# nothing of FastTagger, and run the installed program's --version and self-test twice, as a user
# who starts it for the first time and then again.
#
# Usage: tools/clean_machine_selftest.sh ZIP OUT
#   ZIP  fasttagger-X.Y.Z-windows-x64.zip: the asset of a release, or one that
#        tools/make_windows_zip.py made (the record says which file it was, by its SHA-256)
#   OUT  a new file for the record
#
# The Windows machine is the SSH destination FASTTAGGER_WIN_SSH (a standard account), else
# WDVM_ALIAS, which the test VM's `vm run` sets after it has reset the machine to its clean base
# (tools/wintest.sh says the same). A machine that already has FastTagger's program or data
# folder is refused.
# The installation is left where it is: the machine is meant to be thrown away.
#
# What is checked, and written in the record:
#   here:   the zip holds fasttagger.exe, LICENSE and THIRD_PARTY_LICENSES and nothing else; the
#           Windows libraries that the program loads by name (from its import table)
#   there:  the system; no perl, exiftool, java or javaw on the account's PATH; no data folder
#           %LOCALAPPDATA%\FastTagger yet. The zip is unpacked into
#           %LOCALAPPDATA%\Programs\FastTagger (where a per-user installation goes), then:
#           fasttagger.exe --version ("fasttagger X.Y.Z" of the zip's name), --selftest (the
#           first run, which makes the data folder), --selftest --json (the second run), each
#           with the default data folder; both self-tests pass, and no folder of the self-test's
#           write is left in the data folder.
# The record names no account and no computer.
#
# Exit: 0 every check passed (last line CLEAN-SELFTEST PASS); 1 a check failed (CLEAN-SELFTEST
# FAIL); 2 refused or usage.
set -euo pipefail

usage() { sed -n '2,/^set -euo/p' "$0" | sed '$d; s/^# \{0,1\}//'; }
die() { echo "clean_machine_selftest: $*" >&2; exit 2; }

[[ ${1:-} == -h || ${1:-} == --help ]] && { usage; exit 0; }
(($# == 2)) || die "give ZIP and OUT (see --help)"
zip=$1 out=$2
[[ -f $zip ]] || die "no file $zip"
[[ ! -e $out ]] || die "$out exists already; give a new file"
name=$(basename -- "$zip")
[[ $name =~ ^fasttagger-([0-9]+\.[0-9]+\.[0-9]+)-windows-x64\.zip$ ]] || die "$name is not fasttagger-X.Y.Z-windows-x64.zip"
version=${BASH_REMATCH[1]}
user=${FASTTAGGER_WIN_SSH:-${WDVM_ALIAS:-}}
[[ -n $user ]] || die "no Windows machine: set FASTTAGGER_WIN_SSH, or run inside 'vm run' (see --help)"
for tool in unzip sha256sum ssh scp iconv base64 x86_64-w64-mingw32-objdump; do
  command -v "$tool" >/dev/null 2>&1 || die "$tool is not on PATH"
done

work=$(mktemp -d "${TMPDIR:-/tmp}/fasttagger-clean.XXXXXX")
trap 'rm -rf -- "$work"' EXIT
record=$work/record.txt
failed=0
say() { printf '%s\n' "$*" >>"$record"; }
fail() { say "FAIL: $*"; failed=1; }

# ---- here -------------------------------------------------------------------------------------

say "# The clean-machine self-test (SPEC.md §17.4, §18.3), $(date -u +%Y-%m-%dT%H:%M:%SZ)"
say "zip: $name, SHA-256 $(sha256sum -- "$zip" | cut -d' ' -f1), $(stat -c %s -- "$zip") bytes"
revision=$(git -C "$(dirname -- "$0")" rev-parse HEAD 2>/dev/null || echo unknown)
say "this script at revision $revision"
mapfile -t names < <(unzip -Z1 -- "$zip" | LC_ALL=C sort)
say "zip holds: ${names[*]}"
[[ "${names[*]}" == "LICENSE THIRD_PARTY_LICENSES fasttagger.exe" ]] \
  || fail "the zip must hold fasttagger.exe, LICENSE and THIRD_PARTY_LICENSES and nothing else"
unzip -q -d "$work/zip" -- "$zip" fasttagger.exe
mapfile -t dlls < <(x86_64-w64-mingw32-objdump -p "$work/zip/fasttagger.exe" | sed -n 's/^\s*DLL Name: //p' | sort -fu)
say "libraries in its import table: ${dlls[*]}"

# ---- there ------------------------------------------------------------------------------------

ssh_opts=(-o BatchMode=yes -o ConnectTimeout=30 -o ServerAliveInterval=30)
remote() {
  local encoded
  encoded=$(printf '%s' "\$ProgressPreference = 'SilentlyContinue'; $1" | iconv -f UTF-8 -t UTF-16LE | base64 -w0)
  ssh "${ssh_opts[@]}" "$user" powershell.exe -NoProfile -NonInteractive -EncodedCommand "$encoded"
}
temp=$(remote '[IO.Path]::GetTempPath()' | tr -d '\r' | tail -n 1)
[[ $temp == [A-Za-z]:\\* ]] || die "the Windows machine did not name its temp folder"
remote_zip="${temp%\\}\\$name"
scp -q "${ssh_opts[@]}" -- "$zip" "$user:${remote_zip//\\//}"

# Each line that the machine prints goes into the record; a line "FAIL: ..." is a failed check.
# The programs run through Start-Process: fasttagger.exe is a GUI program, which PowerShell would
# not wait for. The script goes over as a file: as a command line it would be longer than cmd allows.
script=$(cat <<'PS'
param([string]$Zip, [string]$Version)
$ErrorActionPreference = 'Stop'
# From the registry: a standard account may not ask WMI. Its ProductName says Windows 10 on
# Windows 11 too, which starts at build 22000.
$os = Get-ItemProperty -LiteralPath 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion'
$product = $os.ProductName
if ([int]$os.CurrentBuild -ge 22000) { $product = $product -replace '^Windows 10', 'Windows 11' }
"system: $product $($os.DisplayVersion), build $($os.CurrentBuild).$($os.UBR), $env:PROCESSOR_ARCHITECTURE"
$found = @(Get-Command perl, exiftool, java, javaw -ErrorAction SilentlyContinue | ForEach-Object { $_.Source })
if ($found.Count) { "FAIL: on PATH: $($found -join ', ')" } else { 'on PATH: no perl, exiftool, java or javaw' }
$vcrt = Test-Path -LiteralPath (Join-Path $env:SystemRoot 'System32\vcruntime140.dll')
"vcruntime140.dll in System32 (the Visual C++ runtime): $vcrt"
$data = Join-Path $env:LOCALAPPDATA 'FastTagger'
$home_ = Join-Path $env:LOCALAPPDATA 'Programs\FastTagger'
if ((Test-Path -LiteralPath $data) -or (Test-Path -LiteralPath $home_)) {
  'REFUSED: FastTagger was here already (%LOCALAPPDATA%\FastTagger or %LOCALAPPDATA%\Programs\FastTagger)'
  exit 2
}
'before: no %LOCALAPPDATA%\FastTagger and no %LOCALAPPDATA%\Programs\FastTagger'
Expand-Archive -LiteralPath $Zip -DestinationPath $home_
"installed: %LOCALAPPDATA%\Programs\FastTagger holds $((Get-ChildItem -LiteralPath $home_ -Name | Sort-Object) -join ', ')"
$exe = Join-Path $home_ 'fasttagger.exe'
function Run([string]$label, [string]$arguments) {
  $o = Join-Path $env:TEMP "fasttagger-clean-$label.out"; $e = Join-Path $env:TEMP "fasttagger-clean-$label.err"
  $p = Start-Process -FilePath $exe -ArgumentList $arguments -NoNewWindow -Wait -PassThru `
    -RedirectStandardOutput $o -RedirectStandardError $e
  "## fasttagger.exe $arguments  (exit $($p.ExitCode))"
  Get-Content -LiteralPath $o
  Get-Content -LiteralPath $e | ForEach-Object { "stderr: $_" }
  @{ code = $p.ExitCode; out = (Get-Content -Raw -LiteralPath $o) }
}
$r = Run 'version' '--version'; $r[0..($r.Count - 2)]; $v = $r[-1]
if ($v.code -ne 0 -or "$($v.out)".Trim() -ne "fasttagger $Version") { "FAIL: --version must say 'fasttagger $Version'" }
$r = Run 'first' '--selftest'; $r[0..($r.Count - 2)]; $s = $r[-1]
if ($s.code -ne 0 -or $s.out -notmatch '(?m)^SELFTEST PASS\r?$') { 'FAIL: the first self-test did not pass' }
$r = Run 'second' '--selftest --json'; $r[0..($r.Count - 2)]; $j = $r[-1]
$passed = $false; try { $passed = ($j.out | ConvertFrom-Json).passed -eq $true } catch { }
if ($j.code -ne 0 -or -not $passed) { 'FAIL: the second self-test (--json) did not pass' }
$left = @(if (Test-Path -LiteralPath $data) { Get-ChildItem -LiteralPath $data -Recurse -Force -Name | Sort-Object })
"after: %LOCALAPPDATA%\FastTagger holds $($left -join ', ')"
if ($left | Where-Object { $_ -like 'selftest-*' }) { 'FAIL: the folder of the self-test write was left' }
PS
)
quoted() { printf '%s' "${1//\'/\'\'}"; }
printf '%s\n' "$script" >"$work/selftest.ps1"
remote_script="${temp%\\}\\fasttagger-clean-selftest.ps1"
scp -q "${ssh_opts[@]}" -- "$work/selftest.ps1" "$user:${remote_script//\\//}"
set +e
# Read and called: a Windows installation as it comes does not run a script file by its name.
remote "& ([scriptblock]::Create([IO.File]::ReadAllText('$(quoted "$remote_script")'))) -Zip '$(quoted "$remote_zip")' -Version '$version'" >"$work/remote.txt" 2>&1
status=$?
set -e
# The record names no account and no computer.
mapfile -t who < <(remote "\$env:USERPROFILE; \$env:USERNAME; \$env:COMPUTERNAME" | tr -d '\r')
tr -d '\r' <"$work/remote.txt" >"$work/remote.lf"
if ((${#who[@]} == 3)); then
  esc() { printf '%s' "$1" | sed 's/[][\\.*^$/]/\\&/g'; }
  sed -i "s/$(esc "${who[0]}")/%USERPROFILE%/gI; s/$(esc "${who[2]}")/<computer>/gI; s/\\b$(esc "${who[1]}")\\b/<account>/gI" "$work/remote.lf"
fi
cat "$work/remote.lf" >>"$record"
grep -q '^FAIL: ' "$work/remote.lf" && failed=1
grep -q '^REFUSED: ' "$work/remote.lf" && { cp -- "$record" "$out"; die "the machine is not clean (see $out)"; }
((status == 0)) || fail "the script on the Windows machine ended with $status"
grep -q '^## fasttagger.exe --selftest --json ' "$work/remote.lf" || fail "the self-tests did not run"

if ((failed)); then say "CLEAN-SELFTEST FAIL"; else say "CLEAN-SELFTEST PASS"; fi
cp -- "$record" "$out"
cat -- "$out"
exit "$failed"
