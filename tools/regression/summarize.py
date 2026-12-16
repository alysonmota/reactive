#!/usr/bin/env python3
"""Turns Criterion's output into a table of median times per engine.

  summarize.py TARGET_CRITERION_DIR [OUT.md]

Wall time on shared runners is noisy, so this is a report, not a gate; the
gate is the instruction count in `check.py`.
"""
import glob, json, os, sys

ENGINES = ["reactive", "sycamore", "leptos"]


def fmt(ns):
    for unit, scale in (("s", 1e9), ("ms", 1e6), ("µs", 1e3)):
        if ns >= scale:
            return f"{ns / scale:.2f} {unit}"
    return f"{ns:.1f} ns"


def main(root, out):
    rows = {}
    for path in glob.glob(os.path.join(root, "**", "new", "benchmark.json"), recursive=True):
        full = json.load(open(path))["full_id"]
        median = json.load(open(path.replace("benchmark.json", "estimates.json")))["median"]["point_estimate"]
        parts = full.split("/")
        engine = next((p for p in parts if p in ENGINES), None)
        if engine:
            key = "/".join(p for p in parts if p != engine)
            rows.setdefault(key, {})[engine] = median
    lines = [
        "### Time against Sycamore and Leptos (median, lower is better)",
        "",
        "| Scenario | reactive | sycamore | leptos | reactive vs fastest other |",
        "|---|---|---|---|---|",
    ]
    for key in sorted(rows):
        r = rows[key]
        others = [r[e] for e in ENGINES[1:] if e in r]
        ratio = f"{r['reactive'] / min(others):.2f}x" if "reactive" in r and others else "-"
        cells = [fmt(r[e]) if e in r else "-" for e in ENGINES]
        lines.append(f"| `{key}` | " + " | ".join(cells) + f" | {ratio} |")
    lines += ["", "Ratios below 1.00x mean `reactive` is faster. Shared runners add noise: read trends, not single digits."]
    text = "\n".join(lines) + "\n"
    print(text)
    if out:
        open(out, "a").write(text)


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2] if len(sys.argv) > 2 else None)
