#!/usr/bin/env bash
# Every server attack against sppy-servers of its own, built from this checkout, on
# 127.0.0.1 (ports $PORT and the next, 18740 by default) with their data in a temporary
# directory. Used by CI; fails if an attack found a
# weakness or had nothing to judge, or if a server panicked or did not live through it.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
port=${PORT:-18740}
dir=$(mktemp -d)
servers=()
stop() {
  for pid in "${servers[@]}"; do kill "$pid" 2>/dev/null || true; done
  # A server asked to stop still saves its state: rm fails on a file that turns up meanwhile.
  for pid in "${servers[@]}"; do wait "$pid" 2>/dev/null || true; done
  rm -rf "$dir"
}
trap stop EXIT

(cd "$here/../.." && cargo build --locked -p sppy-server-cli)
(cd "$here" && cargo build --locked)
bin=${CARGO_TARGET_DIR:-$here/../../target}/debug/sppy-server
attack=${CARGO_TARGET_DIR:-$here/target}/debug/sppy-attack

# Some attacks need a library file; none looks inside it.
mkdir "$dir/movies"
head -c 3000000 /dev/urandom > "$dir/movies/film.mkv"

# start NAME PORT: a server with its data in $dir/NAME; sets $invite, $host and $pid.
start() {
  mkdir "$dir/$1"
  # A short stall_hold_secs, as some attacks wait it out several times.
  cat > "$dir/$1/server.toml" <<TOML
listen = "127.0.0.1:$2"
stall_hold_secs = 3
[[media]]
name = "Movies"
path = "$dir/movies"
TOML
  local run=("$bin" --config "$dir/$1/server.toml" --data-dir "$dir/$1/data") links
  links=$("${run[@]}" print-tokens)
  invite=$(sed -n 's/^Invite link[^:]*: *//p' <<<"$links")
  host=$(sed -n 's/^Host link[^:]*: *//p' <<<"$links")
  "${run[@]}" run > "$dir/$1/log" 2>&1 &
  pid=$!
  servers+=("$pid")
  for _ in $(seq 100); do
    if (exec 3<>"/dev/tcp/127.0.0.1/$2") 2>/dev/null; then return; fi
    sleep 0.1
  done
  echo "the server does not answer on port $2"
  cat "$dir/$1/log"
  exit 1
}

# check NAME PID STATUS: whether the server lived through it, too.
check() {
  local status=$3
  if ! kill -0 "$2" 2>/dev/null; then
    echo "the server ($1) is gone"
    status=1
  fi
  if grep -n "panicked" "$dir/$1/log"; then status=1; fi
  if [ "$status" != 0 ]; then
    echo "== the end of the server's log ($1)"
    tail -n 50 "$dir/$1/log"
  fi
  return "$status"
}

# Two servers at the same time: half of the attacks mostly wait.
waits() {
  local status=0
  "$attack" --strict all "$invite" --host-link "$host" --part waits || status=$?
  # Last: the invite link no longer works after it.
  "$attack" --strict new-link "$invite" --host-link "$host" || status=$?
  return "$status"
}
start waits "$port"
waits_pid=$pid
waits > "$dir/waits.out" 2>&1 &
waits_job=$!
start rest "$((port + 1))"
rest_pid=$pid

rest=0 waits=0
"$attack" --strict all "$invite" --host-link "$host" --part rest || rest=$?
wait "$waits_job" || waits=$?
cat "$dir/waits.out"
check rest "$rest_pid" "$rest" || rest=$?
check waits "$waits_pid" "$waits" || waits=$?
[ "$rest" = 0 ] && [ "$waits" = 0 ]
