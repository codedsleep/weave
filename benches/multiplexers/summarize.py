"""Print a markdown summary of results.json: medians across runs, with spread."""
import json
import statistics as st
import sys

path = sys.argv[1] if len(sys.argv) > 1 else "results.json"
data = json.load(open(path))
runs = data["runs"]
MUXES = ["wv", "tmux", "zellij", "herdr"]


def ok(xs):
    return [x for x in xs if "error" not in x]


def pct(xs, p):
    xs = sorted(xs)
    k = (len(xs) - 1) * p
    lo, hi = int(k), min(int(k) + 1, len(xs) - 1)
    return xs[lo] + (xs[hi] - xs[lo]) * (k - lo)


def errors(test):
    out = []
    for m in MUXES:
        bad = [x["error"] for x in runs.get(test, {}).get(m, []) if "error" in x]
        if bad:
            out.append(f"  {m}: {len(bad)} failed ({bad[0][:80]})")
    return out


print(f"# {data['meta']}\n")

if "startup" in runs:
    print("## Startup (cold server → pane text on screen), ms\n")
    print("| mux | median | min | max | pane spawned at | pane size |")
    print("|---|---:|---:|---:|---:|---|")
    for m in MUXES:
        xs = ok(runs["startup"].get(m, []))
        if not xs:
            continue
        v = [x["visible_s"] * 1000 for x in xs]
        p = [x["pane_spawn_s"] * 1000 for x in xs]
        print(f"| {m} | {st.median(v):.1f} | {min(v):.1f} | {max(v):.1f} | {st.median(p):.1f} | {xs[0]['pane']} |")
    print(*errors("startup"), sep="\n")

if "idle" in runs:
    print("\n## Idle (10 s, one pane, nothing printing)\n")
    print("| mux | CPU % | bytes/s to terminal | PSS MB | procs |")
    print("|---|---:|---:|---:|---:|")
    for m in MUXES:
        xs = ok(runs["idle"].get(m, []))
        if not xs:
            continue
        print(f"| {m} | {st.median(x['cpu_pct'] for x in xs):.2f} | {st.median(x['bytes_per_s'] for x in xs):.0f} "
              f"| {st.median(x['pss_mb'] for x in xs):.1f} | {xs[0]['procs']} |")
    print(*errors("idle"), sep="\n")

for test in [t for t in runs if t.startswith("latency")]:
    label = "echo rewrites one line (typing)" if test == "latency-inline" else "echo on a new line (scrolls)"
    print(f"\n## Keystroke → echo on screen, {label}, ms (all samples pooled)\n")
    print("| mux | n | p50 | p90 | p99 | max | input leg p50 | output leg p50 |")
    print("|---|---:|---:|---:|---:|---:|---:|---:|")
    for m in MUXES:
        xs = ok(runs[test].get(m, []))
        if not xs:
            continue
        tot = [v for x in xs for v in x["total_ms"]]
        inp = [v for x in xs for v in x["input_ms"]]
        out = [v for x in xs for v in x["output_ms"]]
        print(f"| {m} | {len(tot)} | {pct(tot, .5):.2f} | {pct(tot, .9):.2f} | {pct(tot, .99):.2f} | {max(tot):.2f} "
              f"| {pct(inp, .5):.2f} | {pct(out, .5):.2f} |")
    print(*errors(test), sep="\n")

for test in [t for t in runs if t.startswith("flood:")]:
    kind = test.split(":")[1]
    print(f"\n## Flood: {kind}\n")
    print("| mux | e2e s (median) | min–max | MiB/s | pane write s | MiB sent to terminal | mux CPU s | PSS after MB | pane |")
    print("|---|---:|---|---:|---:|---:|---:|---:|---|")
    for m in MUXES:
        xs = ok(runs[test].get(m, []))
        if not xs:
            continue
        e = [x["e2e_s"] for x in xs]
        print(f"| {m} | {st.median(e):.3f} | {min(e):.3f}–{max(e):.3f} | {st.median(x['mb_per_s'] for x in xs):.0f} "
              f"| {st.median(x['pane_write_s'] for x in xs):.3f} | {st.median(x['out_mb'] for x in xs):.2f} "
              f"| {st.median(x['cpu_s'] for x in xs):.2f} | {st.median(x['pss_mb'] for x in xs):.1f} | {xs[0]['pane']} |")
    print(f"\n(payload {ok(runs[test]['wv'])[0]['payload_mb']:.1f} MiB)" if ok(runs[test].get("wv", [])) else "")
    print(*errors(test), sep="\n")
