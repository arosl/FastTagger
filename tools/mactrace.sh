#!/bin/bash
# The trace of the file operations of a measurement on macOS: fs_usage, which only root may run, for
# the test process that asks for it. The test reads what fs_usage printed. The Gate A measurement
# (SPEC.md §19 check A, "no I/O on the UI thread") judges it: IoTrace and fs_usage_phases in
# crates/fasttagger/tests/scale.rs. The writes on a share sum every call by the step of the transaction
# that it belongs to, with the time it took: CallTrace and fs_usage_calls in
# crates/fasttagger/tests/perf.rs.
#
#   sudo tools/mactrace.sh DIR [SECONDS]
#
# DIR is a folder of the user who runs the test, who gives it to the test as FASTTAGGER_SCALE_IO_TRACE
# or FASTTAGGER_PERF_IO_TRACE. In a second terminal:
#
#   mkdir -p ~/fasttagger-io-trace && sudo tools/mactrace.sh ~/fasttagger-io-trace
#   FASTTAGGER_SCALE_IO_TRACE=~/fasttagger-io-trace FASTTAGGER_SCALE_COUNT=10000 cargo test --release -p fasttagger --test scale
#   FASTTAGGER_PERF_IO_TRACE=~/fasttagger-io-trace FASTTAGGER_PERF_WRITES=1,10 FASTTAGGER_PERF_PHOTOS_IN=<a folder on the share> \
#     cargo test --release -p fasttagger --test perf
#
# It serves the processes that ask, one after the other, until DIR/quit is there or SECONDS (default
# 7200) have passed. A test asks with DIR/<process>.start and gets DIR/<process>.started once fs_usage
# shows its events; DIR/<process>.stop ends the trace, and DIR/<process>.stopped says that fs_usage has
# ended, with what it printed in DIR/<process>.trace and DIR/<process>.errors (the user's files, which
# the test removes). DIR/<process>.failed says what went wrong instead. Written for the bash of macOS
# (3.2).
set -u

# Its own PATH: sudo's secure_path may leave out /usr/sbin, where macOS keeps chown.
PATH=/usr/bin:/bin:/usr/sbin:/sbin
export PATH

die() {
  echo "mactrace: $*" >&2
  exit 2
}

for tool in chown grep head id kill mv rm sleep stat tail uname; do
  command -v "$tool" >/dev/null 2>&1 || die "$tool is not found in $PATH"
done

[[ $# -ge 1 && $# -le 2 ]] || die "usage: sudo tools/mactrace.sh DIR [SECONDS]"
dir=$1
limit=${2:-7200}
[[ $limit =~ ^[1-9][0-9]*$ ]] || die "SECONDS is a whole number"
[[ $(uname -s) == Darwin ]] || die "this is for macOS (on Windows: tools/wintest.sh --scale)"
[[ $(id -u) == 0 ]] || die "fs_usage needs root: sudo tools/mactrace.sh DIR"
[[ -d $dir && ! -L $dir ]] || die "$dir is no folder"
command -v fs_usage >/dev/null || die "fs_usage is not there"
owner=$(stat -f %u "$dir") || die "the owner of $dir is not known"
[[ $owner != 0 ]] || die "$dir must be the folder of the user who runs the test, not root's"

# Root writes into a folder of the user's: every file that it makes is new (noclobber opens with
# O_EXCL, which also refuses a link put there in its place), and it is given to the user without
# following a link (chown -h).
set -o noclobber

answer() {
  local name=$1 text=$2
  rm -f "$dir/$name.part"
  if printf '%s' "$text" >"$dir/$name.part" && chown -h "$owner" "$dir/$name.part" && mv -f "$dir/$name.part" "$dir/$name"; then
    return 0
  fi
  # No root-owned file stays behind.
  rm -f "$dir/$name.part"
  echo "mactrace: the answer $name cannot be written" >&2
  return 1
}

# Gives the files to the user; when that fails, root removes them, so that none of its files stay
# in the user's folder.
give_away() {
  if chown -h "$owner" "$@"; then
    return 0
  fi
  rm -f "$@"
  echo "mactrace: cannot give $* to user $owner; removed" >&2
  return 1
}

tracer="" traced=""
stop_tracer() {
  if [[ -n $tracer ]]; then
    kill -INT "$tracer" 2>/dev/null
    wait "$tracer"
    local status=$?
    tracer=""
    return "$status"
  fi
  return 0
}
trap 'stop_tracer; exit 1' INT TERM
trap 'stop_tracer' EXIT

# Waits until the file holds the text, at most for so many tenths of a second; only its end is looked
# at, since the trace grows to gigabytes.
holds() {
  local file=$1 text=$2 tenths=$3
  while ((tenths > 0)); do
    tail -c 4000000 "$file" 2>/dev/null | grep -qF -- "$text" && return 0
    [[ -n $tracer ]] && ! kill -0 "$tracer" 2>/dev/null && return 1
    sleep 0.1
    tenths=$((tenths - 1))
  done
  return 1
}

start() {
  local process=$1
  stop_tracer
  traced=$process
  local trace="$dir/$process.trace" errors="$dir/$process.errors"
  if [[ -e $trace || -L $trace || -e $errors || -L $errors ]]; then
    answer "$process.failed" "$trace or $errors is there already"
    return
  fi
  # Wide lines have the thread of each call; filesys leaves out the network. The kernel's trace
  # itself keeps to the process. The two files are made new by the redirections (noclobber).
  fs_usage -w -f filesys "$process" >"$trace" 2>"$errors" &
  tracer=$!
  # While it waits, the test looks for DIR/<process>.failed every 100 ms: once fs_usage shows
  # that, it traces.
  if holds "$trace" "$process.failed" 600; then
    if give_away "$trace" "$errors" && answer "$process.started" ""; then
      echo "mactrace: tracing process $process"
    else
      stop_tracer
      rm -f "$trace" "$errors"
      traced=""
      answer "$process.failed" "mactrace could not start the trace of $process" || true
    fi
  else
    stop_tracer
    local message
    message="fs_usage did not start: $(head -c 2000 "$errors" 2>/dev/null)"
    give_away "$trace" "$errors" || true
    answer "$process.failed" "$message" || true
  fi
}

stop() {
  local process=$1
  if [[ $traced != "$process" || -z $tracer ]]; then
    answer "$process.failed" "process $process is not being traced"
    return
  fi
  # The request itself is in the trace once fs_usage has caught up with everything before it.
  holds "$dir/$process.trace" "$process.stop" 600
  stop_tracer
  local status=$?
  traced=""
  answer "$process.stopped" "fs_usage ended with exit status $status"
  echo "mactrace: the file operations of process $process were traced ($(stat -f %z "$dir/$process.trace") bytes)"
}

deadline=$((SECONDS + limit))
echo "mactrace: waiting for requests in $dir (until $dir/quit is there, at most $limit s)"
while ((SECONDS < deadline)) && [[ ! -e $dir/quit ]]; do
  for request in "$dir"/*.start "$dir"/*.stop; do
    [[ -f $request && ! -L $request ]] || continue
    name=${request##*/}
    process=${name%.*}
    what=${name##*.}
    [[ $process =~ ^[1-9][0-9]{0,8}$ ]] || continue
    rm -f "$request"
    case $what in
      start) start "$process" ;;
      stop) stop "$process" ;;
    esac
  done
  # A process that ended without asking to stop leaves its trace running.
  if [[ -n $traced ]] && ! kill -0 "$traced" 2>/dev/null; then
    stop_tracer
    answer "$traced.failed" "process $traced ended without asking to stop"
    traced=""
  fi
  sleep 0.1
done
