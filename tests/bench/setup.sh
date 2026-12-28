#!/bin/sh
# setup.sh WORKDIR TORRSERVER_DIR: builds the stand and TorrServer in WORKDIR; the sources stay untouched.
set -e
[ $# -eq 2 ] || { echo "usage: setup.sh WORKDIR TORRSERVER_DIR"; exit 1; }
here=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$1/bin" "$1/data" "$1/src"
work=$(cd "$1" && pwd)
(cd "$here/btbench" && go build -o "$work/bin/btbench" .)
cp -r "$2/server" "$work/src/torrserver"
(cd "$work/src/torrserver" && go build -ldflags=-checklinkname=0 -tags=nosqlite -trimpath -o "$work/bin/torrserver" ./cmd)
"$work/bin/btbench" gen -file "$work/data/test.mkv"
