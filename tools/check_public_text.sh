#!/usr/bin/env bash
# tools/check_public_text.sh - the check of the text of the public tree. The files of FastTagger hold
# code, tests and documents that state requirements and their technical reasons. They hold no task
# numbers of the development process, no words of a person, no pointer into the development records,
# no paths or addresses of a development machine and no e-mail addresses other than noreply ones.
#
#   tools/check_public_text.sh [--patterns FILE]... [DIR]
#
# DIR is the tree to check (default: the top of the git work tree here, or the current folder).
# In a git work tree the files are the tracked files and the new files that git does not ignore,
# without those that .gitattributes marks export-ignore, as `git archive` leaves them out. In another
# folder they are all its files but target/ and .git/. Files that grep takes as binary are not read.
#
# Each line that breaks a rule is printed as `check_public_text: <file>:<line>: <rule>: <text>`.
# Exit 0 when no line does, 1 when one does, 2 on a usage error.
#
# A rule is one line of four or five fields separated by tabs:
#   name    the rule's name, printed with the line that breaks it
#   case    i: any case; c: the case as written
#   regex   an extended regular expression (grep -E): a line that holds it breaks the rule ...
#   allow   ... unless it holds it no more when every match of this expression is taken out of the
#           line first ("-" for none)
#   skip    path patterns (bash globs, separated by spaces) of the files that the rule does not
#           read ("-" for none)
# The rules below are generic. --patterns adds the rules of a file in the same format (lines that
# start with # are comments). This file and its test are not checked: they hold the rules and the
# text that breaks them.
set -u
export LC_ALL=C.UTF-8

self=tools/check_public_text.sh
own_test=tools/check_public_text_test.sh

# The generic rules. In "owner" the allowed matches are the file-system sense of the word (the
# owner of a file, owner and group, the keyword group "owner" of the tests), and in "ip-address"
# the loopback, the unspecified address, QEMU's user network and the documentation ranges.
read -r -d '' generic <<'EOF'
task-id	c	(^|[^[:alnum:]_.-])ft-[a-z0-9]{2,5}([.-][a-z0-9]{1,3})?([^[:alnum:]_-]|$)	\bft-(begin|out|err|index|samba)\b	-
private-record	i	\b(plan|features|assumptions)\.md\b	-	-
development-folder	c	(^|[^[:alnum:]_./~-])dev/|\.beads\b|"dev"|\b(AGENTS|CLAUDE)\.md\b	-	-
host-path	c	/data/(projects|tmp)\b|/home/[[:alnum:]_.-]+|/Users/[[:alnum:]_.-]+|\.worktrees\b	-	-
ip-address	c	(^|[^[:alnum:].])(25[0-5]|2[0-4][0-9]|1?[0-9]?[0-9])(\.(25[0-5]|2[0-4][0-9]|1?[0-9]?[0-9])){3}([^[:alnum:].]|\.?$|\.[^[:alnum:]])	\b127(\.[0-9]{1,3}){3}\b|\b0\.0\.0\.0\b|\b10\.0\.2\.[0-9]{1,3}\b|\b(192\.0\.2|198\.51\.100|203\.0\.113)\.[0-9]{1,3}\b|(download/|perl )[0-9]+(\.[0-9]+){3}	-
tailscale	i	\.ts\.net\b|\bfd7a:115c:a1e0:	-	-
email	i	[[:alnum:]._%+-]+@[[:alnum:].-]+\.[[:alpha:]]{2,}	[[:alnum:]._%+-]*noreply[[:alnum:]._%+-]*@[[:alnum:].-]+|[[:alnum:]._%+-]+@users\.noreply\.github\.com|\bgit@github\.com\b	THIRD_PARTY_LICENSES */LICENSE-*
owner	i	\bowners?\b	[$.|[-]owners?\b|"owners?\b|\bowners?(\.[[:alnum:]_]|\(|\)|\]|\||=|[[:space:]]*(!=|==)|:[[:space:]]*(u32|PathBuf|\())|^[[:space:]]*owners?[[:space:]]*$|\b(file|photo|folder|original|copyright|its|another|same|any|different|other|whose)('s)? owners?\b|\bowners? (of (the|a|an|this|that|every|each|its) (file|photo|folder|directory|original|prepared)|of \$|and group|or group|SID|at offset|that (this account|cannot)|cannot be kept|on\b)|\bowners?, (group|permissions|extended|the group)|\bowners? or contributors\b|\bothers than the owner\b|\bchange of the owner\b|\bwithout owners\b|\b(let|fn) owners?\b	-
EOF

rules=()
add_rules() {   # add_rules <label> <text>
  local line name case regex allow skip
  while IFS= read -r line; do
    [[ -z $line || $line == \#* ]] && continue
    IFS=$'\t' read -r name case regex allow skip <<<"$line"
    if [[ -z $name || ! $case =~ ^[ic]$ || -z $regex || -z ${allow:-} ]]; then
      echo "check_public_text: a bad rule in $1: $line" >&2
      exit 2
    fi
    rules+=("$name"$'\t'"$case"$'\t'"$regex"$'\t'"$allow"$'\t'"${skip:--}")
  done <<<"$2"
}
add_rules "$self" "$generic"

dir=''
while (( $# )); do
  case $1 in
    --patterns)
      [[ $# -ge 2 && -r $2 ]] || { echo "check_public_text: --patterns needs a readable file" >&2; exit 2; }
      add_rules "$2" "$(cat -- "$2")"
      shift 2
      ;;
    -*)
      echo "usage: tools/check_public_text.sh [--patterns FILE]... [DIR]" >&2
      exit 2
      ;;
    *)
      [[ -z $dir ]] || { echo "usage: tools/check_public_text.sh [--patterns FILE]... [DIR]" >&2; exit 2; }
      dir=$1
      shift
      ;;
  esac
done
if [[ -z $dir ]]; then
  dir=$(git rev-parse --show-toplevel 2>/dev/null) || dir=.
fi
cd -- "$dir" 2>/dev/null || { echo "check_public_text: no folder $dir" >&2; exit 2; }

# The files of the tree, as paths from its top.
files=()
if [[ $(git rev-parse --show-toplevel 2>/dev/null) == "$(pwd -P)" ]]; then
  while IFS= read -r -d '' path; do
    [[ ! -f $path || $path == "$self" || $path == "$own_test" ]] || files+=("$path")
  done < <(git ls-files -z --cached --others --exclude-standard -- . ':(exclude,attr:export-ignore)')
else
  while IFS= read -r -d '' path; do
    path=${path#./}
    [[ $path == "$self" || $path == "$own_test" ]] || files+=("$path")
  done < <(find . \( -path ./target -o -path ./.git \) -prune -o -type f -print0 | sort -z)
fi
(( ${#files[@]} )) || { echo "check_public_text: no file to check in $dir" >&2; exit 2; }

work=$(mktemp -d "${TMPDIR:-/tmp}/check_public_text.XXXXXX") || exit 2
trap 'rm -r -- "$work"' EXIT   # this run's own temporary folder

found=0
for rule in "${rules[@]}"; do
  IFS=$'\t' read -r name case regex allow skip <<<"$rule"
  flag=() sed_flag=''
  [[ $case == i ]] && flag=(-i) sed_flag=I
  read -r -a globs <<<"$skip"
  [[ $skip == - ]] && globs=()
  mine=()
  for path in "${files[@]}"; do
    for glob in "${globs[@]}"; do
      # shellcheck disable=SC2053 # the pattern is a glob
      [[ $path == $glob ]] && continue 2
    done
    mine+=("$path")
  done
  (( ${#mine[@]} )) || continue
  grep -HnI "${flag[@]}" -E -e "$regex" -- "${mine[@]}" >"$work/lines"
  (( $? > 1 )) && { echo "check_public_text: rule $name: grep failed" >&2; exit 2; }
  [[ -s $work/lines ]] || continue
  if [[ $allow == - ]]; then
    cp -- "$work/lines" "$work/found"
  else
    # The text of each line without the allowed matches; the lines that still break the rule.
    cut -d: -f3- "$work/lines" | sed -E "s"$'\001'"$allow"$'\001\001'"g$sed_flag" \
      | grep -n "${flag[@]}" -E -e "$regex" | cut -d: -f1 >"$work/numbers"
    awk 'NR == FNR { want[$1]; next } FNR in want' "$work/numbers" "$work/lines" >"$work/found"
  fi
  while IFS=: read -r path line text; do
    echo "check_public_text: $path:$line: $name: ${text:0:200}"
    found=1
  done <"$work/found"
done
if (( found )); then
  echo "check_public_text: the public tree holds text that it may not hold (tools/check_public_text.sh)"
  exit 1
fi
exit 0
