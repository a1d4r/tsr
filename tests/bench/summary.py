#!/usr/bin/env python3
"""Median [min..max] per target and scenario from run.py output: summary.py x.jsonl"""
import collections, json, statistics, sys

groups = collections.OrderedDict()
for path in sys.argv[1:]:
    for line in open(path):
        r = json.loads(line)
        groups.setdefault((r["scenario"], r["piece_mib"], r["target"]), []).append(r)


def rng(rows, key):
    v = [r[key] for r in rows if r.get(key) is not None]
    return f"{statistics.median(v):.4g} [{min(v):.4g}..{max(v):.4g}]" if v else "-"


def pct(v, q):
    return sorted(v)[min(len(v) - 1, int(len(v) * q))]


COLS = [("cpu_per_gib", "CPU s/GiB"), ("cpu_per_gib_downloaded", "per GiB received"), ("user_s", "user s"),
        ("sys_s", "sys s"), ("mib_s", "MiB/s"), ("rss_steady", "RSS steady MiB"), ("hwm", "RSS peak MiB"),
        ("threads", "threads"), ("after_rss", "RSS after MiB"), ("after_cpu_pct", "CPU after, % core"),
        ("ready_s", "ready s"), ("calib_s", "calib s"), ("calib_net_s", "calib net s"), ("load1", "load1")]
for (sc, piece, target), rows in groups.items():
    errs = [r["error"] for r in rows if "error" in r]
    print(f"\n{sc}, {piece} MiB, {target}: runs {len(rows)}, failed runs {len(errs)} {errs[:1] or ''}")
    for key, title in COLS:
        if any(r.get(key) is not None for r in rows):
            print(f"  {title:18} {rng(rows, key)}")
    ratio = [r["downloaded"] / r["delivered"] for r in rows if r.get("delivered")]
    if ratio:
        print(f"  {'received/delivered':18} {statistics.median(ratio):.3g} [{min(ratio):.3g}..{max(ratio):.3g}]")
    streams = [s for r in rows for s in r.get("streams", [])]
    if not streams:
        continue
    bad = [s for s in streams if not s["ok"]]
    print(f"  streams {len(streams)}, wrong or broken {len(bad)}, stalls {sum(s['stalls'] for s in streams)}")
    for e in sorted({s["err"] for s in bad})[:4]:
        print("   ", e)
    parts = [("start", [r["streams"][0] for r in rows if r.get("streams")])]
    if "seek" in sc:
        parts.append(("seek", [s for r in rows for s in r.get("streams", [])[1:]]))
    for name, ss in parts:
        for key in ("ttfb_ms", "t1mib_ms"):
            v = [s[key] for s in ss if s["ok"]]
            if v:
                print(f"  {name + ' ' + key:18} median {statistics.median(v):.4g}, p90 {pct(v, .9):.4g}, max {max(v):.4g} (n={len(v)})")

# Only numbers taken side by side compare: the same binary moves by 1.6x between sessions.
for (sc, piece, target), rows in groups.items():
    base = {r["run"]: r for r in groups.get((sc, piece, "ts"), [])}
    pairs = [base[r["run"]]["cpu_per_gib"] / r["cpu_per_gib"] for r in rows
             if r.get("cpu_per_gib") and base.get(r["run"], {}).get("cpu_per_gib")]
    if target != "ts" and pairs:
        print(f"\n{sc}, {piece} MiB: {target} takes {statistics.median(pairs):.2f} times less CPU than ts "
              f"[{min(pairs):.2f}..{max(pairs):.2f}], {len(pairs)} pairs")
