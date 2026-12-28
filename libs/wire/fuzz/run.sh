#!/bin/sh
# run.sh SECONDS [TARGET...]: fuzzes the targets, all by default, side by side. Needs cargo-fuzz.
set -e
cd "$(dirname "$0")/.."
seconds=$1
shift
[ $# -gt 0 ] || set -- $(cargo +nightly fuzz list)
cargo +nightly fuzz build
pids=
for target; do
	mkdir -p "fuzz/corpus/$target"
	cargo +nightly fuzz run "$target" "fuzz/corpus/$target" "fuzz/seeds/$target" -- \
		-max_total_time="$seconds" -max_len=4096 >"fuzz/corpus/$target.log" 2>&1 &
	pids="$pids $!:$target"
done
status=0
for pid in $pids; do
	if wait "${pid%%:*}"; then
		echo "${pid#*:}: $(grep '^Done' "fuzz/corpus/${pid#*:}.log")"
	else
		echo "${pid#*:}: FAILED, see libs/wire/fuzz/corpus/${pid#*:}.log"
		status=1
	fi
done
exit $status
