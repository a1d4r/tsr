#!/bin/sh
# baseline.sh WORKDIR OUT.jsonl    about 40 minutes
# Both servers run in turns on purpose: the same binary moved by 1.6x between sessions, so only
# numbers of one session compare.
set -e
here=$(cd "$(dirname "$0")" && pwd)
r() { python3 "$here/run.py" --work "$1" --out "$2" --target ts,new --scenarios "$3" --pieces "$4" --runs "$5"; }
r "$1" "$2" idle,full 4 3
r "$1" "$2" fullq 1,4,16 5
r "$1" "$2" full1,par4,seek,swarm-seek,swarm-paced 4 5
r "$1" "$2" paced 4 3
r "$1" "$2" swarm-tight 4,16 3
python3 "$here/summary.py" "$2"
