#!/usr/bin/env bash
# Tests of tools/check_public_text.sh: each rule finds what it is for, and passes the text that it
# allows (the controls). In temporary folders and repositories only.
#   bash tools/check_public_text_test.sh
set -uo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
check=$here/check_public_text.sh
tmp=$(mktemp -d "${TMPDIR:-/tmp}/check_public_text_test.XXXXXX")
trap 'rm -r -- "$tmp"' EXIT   # the test's own temporary folder only
fails=0
export GIT_CONFIG_GLOBAL=/dev/null
export GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@example.invalid GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@example.invalid

ok() {   # ok <what> <got> <wanted>
  if [[ $2 == "$3" ]]; then echo "ok   $1"; else echo "FAIL $1: got '$2', wanted '$3'"; fails=$((fails + 1)); fi
}

# line <path> <text>: the result of the check of a folder that holds one file with that one line:
# the rule that it breaks, or "clean".
line() {
  local dir out
  dir=$(mktemp -d "$tmp/case.XXXXXX")   # called in a subshell: no counter of the caller's
  mkdir -p "$dir/$(dirname "$1")"
  printf '%s\n' "$2" >"$dir/$1"
  out=$("$check" "$dir" 2>&1)
  case $? in
    0) echo clean ;;
    1) sed -n 's/^check_public_text: [^:]*:1: \([^:]*\):.*/\1/p' <<<"$out" | sort -u | tr '\n' ' ' | sed 's/ $//' ;;
    *) echo "error: $out" ;;
  esac
}

# Task IDs of the development process.
ok "a task ID in a comment" "$(line src/a.rs '// As ft-abcd found, the owner'"'"'s answer.')" "owner task-id"
ok "a task ID with a part" "$(line src/a.rs '// (ft-6zd8-b)')" task-id
ok "a task ID at the end of a line" "$(line src/a.rs '// see ft-0jm9')" task-id
ok "words with ft- inside pass" "$(line src/a.rs '// soft-link, draft-mode and Shift-arrows')" clean
ok "the oracle's markers pass" "$(line src/a.rs 'let mark = "{ft-out 1 status=}{ft-err 1}{ft-begin 1}";')" clean
ok "the index thread's name passes" "$(line src/a.rs '.name("ft-index".to_string())')" clean
ok "the guest's host name passes" "$(line tools/a.sh 'hostname ft-samba')" clean
ok "a marker next to a task ID still fails" "$(line src/a.rs '// {ft-out N} (ft-x9je)')" task-id
ok "upper case is no task ID" "$(line tools/a.sh 'echo FT-SAMBA READY')" clean

# The private records and the development folder.
ok "the plan" "$(line docs/a.md 'As plan.md §4.7 says.')" private-record
ok "the feature checklist" "$(line docs/a.md 'See features.md.')" private-record
ok "the classification record" "$(line src/a.rs '// ASSUMPTIONS.md D9')" private-record
ok "a pointer into the development folder" "$(line src/a.rs '//! (dev/docs/HEIC.md)')" development-folder
ok "the gate record's path" "$(line src/a.rs '// dev/acceptance/gates.json')" development-folder
ok "the folder as a string" "$(line src/a.rs 'root.join("dev")')" development-folder
ok "the bead database" "$(line tools/a.sh "git ls-files ':(exclude).beads'")" development-folder
ok "the agents' instructions" "$(line deny.toml '# (SPEC.md §18.4, AGENTS.md rule 6)')" development-folder
ok "device files pass" "$(line tools/a.sh 'x >/dev/null 2>&1 </dev/urandom; ls /dev/shm /dev/kvm')" clean
ok "a word that ends in dev passes" "$(line tools/a.sh 'apt-get install libudev/stable')" clean

# Host details.
ok "a project path" "$(line src/a.rs '// in /data/projects/x')" host-path
ok "a temporary path" "$(line src/a.rs '// in /data/tmp/x')" host-path
ok "a home folder" "$(line src/a.rs '// in /home/someone/x')" host-path
ok "a Mac home folder" "$(line src/a.rs '// in /Users/someone/x')" host-path
ok "a worktree" "$(line src/a.rs '// in .worktrees/x')" host-path
ok "a LAN address" "$(line src/a.rs 'let a = "192.168.1.5";')" ip-address
ok "a Tailscale address" "$(line src/a.rs 'connect("100.64.1.2")')" ip-address
ok "a public address" "$(line docs/a.md 'The server is at 8.8.4.4.')" ip-address
ok "the loopback passes" "$(line src/a.rs 'bind("127.0.0.1:0"); "0.0.0.0"')" clean
ok "QEMU's user network passes" "$(line tools/a.sh 'ip addr add 10.0.2.15/24 dev eth0')" clean
ok "a documentation address passes" "$(line src/a.rs '["192.0.2.5", "203.0.113.9"]')" clean
ok "a version passes" "$(line runtime/a.json '"urls": ["https://x/download/5.44.0.0/perl.tar.gz"], "d": "relocatable-perl 5.44.0.0"')" clean
ok "versions pass" "$(line docs/a.md 'plan v4.12.12, ExifTool 13.64, egui 0.37.0')" clean
ok "a Tailscale name" "$(line docs/a.md 'On box.tail1a2b.ts.net.')" tailscale
ok "an e-mail address" "$(line docs/a.md 'Ask a.b@example.com.')" email
ok "a noreply address passes" "$(line docs/a.md 'Co-Authored-By: X <noreply@anthropic.com>, 1+x@users.noreply.github.com')" clean
ok "a git URL passes" "$(line Formula/a.rb 'head "git@github.com:someone/x.git"')" clean
ok "the licences of others may name their authors" "$(line THIRD_PARTY_LICENSES 'authors: A B <a@b.example>')" clean

# "owner" in the personal sense; the file-system sense passes.
ok "an attribution" "$(line Cargo.toml '# It is small (owner, 24 November 2026).')" owner
ok "an approval" "$(line src/a.rs '// The owner approved it.')" owner
ok "an answer" "$(line src/a.rs '/// the owner'"'"'s answer to it')" owner
ok "a person's machines" "$(line flake.nix '# for the owner'"'"'s own machines')" owner
ok "an acceptance" "$(line docs/a.md '(accepted by the owner for the first release)')" owner
ok "the owner of a project" "$(line docs/a.md 'Ask the owner of the repository.')" owner
for text in \
  '/// no write permission for its owner' \
  "/// which the photo's owner keeps for itself" \
  'let others = |owner: u32| owner != user.as_raw();' \
  '/// the owner of the photo has said so that nobody' \
  '// MNT_IGNORE_OWNERSHIP: every user counts as the owner of every file.' \
  '/// The permission bits that let others than the owner read' \
  '/// the two belong to different owners or groups' \
  'let owner = path.file_name()?;' \
  '(!owner.is_empty()).then(|| path.with_file_name(owner))' \
  '/// permission bits, owner and group, the times' \
  '    owner: (u32, u32),' \
  '.map_err(|e| failed("giving the prepared file the original'"'"'s owner", e))?;' \
  '// A change of the owner may take bits away from the mode.' \
  '/// On NTFS: the named streams, the owner, the group' \
  '/// another owner without the right' \
  '    if a.owner != b.owner {' \
  '(security::OWNER_SECURITY_INFORMATION, "owner"),' \
  '// then an owner SID S-1-1-0.' \
  '// An owner that this account may not name: the system itself.' \
  '// 1, self-relative, the owner at offset 20' \
  '// An account with the right to restore files may name any owner.' \
  '# rename, filesystem type, owner, extended attributes' \
  '"An attribute of this photo (owner, permissions, times) cannot be preserved"' \
  'const FPT: &str = "[IPTC:COPYRIGHTNOTICE]\n [owner]\n  me\n";' \
  'fn owner(text: &str) -> SelectionField {' \
  '..field("owner", "IPTC:CopyrightNotice", TagKind::Text)' \
  'window.tick("owner: me");' \
  '// another owner: the file'"'"'s ownership cannot be preserved, which leaves its owner.' \
  '" (on a Mac mount it with owners on: hdiutil attach -owners on)"' \
  '// a disk image mounted without owners' \
  '// Beyond an owner that cannot be kept, a folder' \
  'owner=$(stat -f %u "$dir") || die "the owner of $dir is not known"' \
  'chown -h "$owner" "$dir/$name.part"' \
  '#   to, for the test of a photo whose owner cannot be kept' \
  "New-Item -Path (Join-Path \$Prepare 'other-owner\\photo.jpg')" \
  '      "owner": "NixOS",' \
  '      the copyright owner that is granting the License.' \
  'OWNER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT,' \
  'CameraOwnerName, OwnerName, companion_owner, owner_gone, FASTTAGGER_TEST_OTHER_OWNER'; do
  ok "file-system sense: $text" "$(line src/a.rs "$text")" clean
done

# Extra rules from a file; skip globs; a bad rule.
mkdir -p "$tmp/extra"
printf 'Made by Zed Example.\n' >"$tmp/extra/README.md"
printf 'Copyright (c) Zed Example\n' >"$tmp/extra/LICENSE"
printf '# a comment\nperson\ti\t\\bzed example\\b\t-\tLICENSE\n' >"$tmp/rules.tsv"
out=$("$check" --patterns "$tmp/rules.tsv" "$tmp/extra"); rc=$?
ok "a rule of a pattern file is found" "$rc $(grep -c 'README.md:1: person:' <<<"$out")" "1 1"
ok "and its skip glob is kept" "$(grep -c LICENSE <<<"$out")" 0
ok "without the file the line passes" "$("$check" "$tmp/extra" >/dev/null; echo $?)" 0
printf 'bad\tx\tregex\n' >"$tmp/bad.tsv"
ok "a bad rule is a usage error" "$("$check" --patterns "$tmp/bad.tsv" "$tmp/extra" >/dev/null 2>&1; echo $?)" 2

# In a git work tree: the tracked files without those that .gitattributes marks export-ignore.
git init -q "$tmp/repo"
mkdir -p "$tmp/repo/dev" "$tmp/repo/src" "$tmp/repo/target"
printf '/dev/** export-ignore\n/.gitattributes export-ignore\n' >"$tmp/repo/.gitattributes"
printf '/target/\n' >"$tmp/repo/.gitignore"
printf '// ft-abcd as the owner said, see plan.md\n' >"$tmp/repo/dev/notes.rs"
printf '// ft-abcd, a new file in dev/\n' >"$tmp/repo/dev/new.rs"
printf '// ft-abcd, ignored\n' >"$tmp/repo/target/built.rs"
printf '// plain\n' >"$tmp/repo/src/a.rs"
git -C "$tmp/repo" add .gitattributes .gitignore dev/notes.rs src/a.rs
git -C "$tmp/repo" commit -qm base
ok "export-ignored and ignored files are not read" "$("$check" "$tmp/repo" >/dev/null; echo $?)" 0
printf '// ft-abcd\n' >"$tmp/repo/src/new.rs"
ok "a new file is read" "$("$check" "$tmp/repo" | head -n 1)" "check_public_text: src/new.rs:1: task-id: // ft-abcd"
rm -- "$tmp/repo/src/new.rs"   # the test's own file
printf '// ft-abcd\n' >>"$tmp/repo/src/a.rs"
ok "a tracked file is read as it is now" "$("$check" "$tmp/repo" | head -n 1)" \
  "check_public_text: src/a.rs:2: task-id: // ft-abcd"
ok "run inside the work tree, it checks its top" "$(cd "$tmp/repo/src" && "$check" >/dev/null; echo $?)" 1

(( fails )) && { echo "$fails check(s) failed"; exit 1; }
echo "all checks passed"
