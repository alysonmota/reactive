#!/usr/bin/env python3
"""Instruction-count regression guard for the public `reactive` API.

  check.py measure CRATE_DIR OUT.json   build CRATE_DIR and run every scenario under Callgrind
  check.py compare BASE.json HEAD.json  compare two measurements, exit 1 on a regression

Instructions executed are deterministic for a given toolchain and machine
image, unlike wall time on shared runners, so CI measures the commit before
and after a change in the same job and compares the two.
"""
import argparse, concurrent.futures, json, os, re, subprocess, sys, tempfile

N = 256  # nodes per graph in the harness
# scenario: (iterations, units of work per iteration)
SCENARIOS = {
    "sig_read": (100_000, 1),
    "sig_read_hook": (100_000, 1),
    "memo_read": (100_000, 1),
    "sig_write": (100_000, 1),
    "sig_write_eq": (100_000, 1),
    "chain": (2_000, N),
    "lazy": (2_000, N),
    "cut": (2_000, N),
    "diamond": (2_000, N),
    "conditional": (2_000, N),
    "fanout": (1_000, N),
    "create_dispose": (200, N),
    # Eight nodes (the chain plus its effect) or one effect: fixed costs show.
    "create_dispose_small": (2_000, 8),
    "owner_effect": (5_000, 1),
    # A new runtime per iteration with a chain of eight memos and an effect.
    "fresh_graph": (2_000, 8),
}
UNITS = {
    s: "instructions per operation" if work == 1 else "instructions per node"
    for s, (_, work) in SCENARIOS.items()
}


def measure(crate, out):
    env = dict(os.environ, RUSTC_WRAPPER="")
    subprocess.run(["cargo", "build", "--release", "-q"], cwd=crate, env=env, check=True)
    exe = os.path.join(crate, "target", "release", "regression")
    tmp = tempfile.mkdtemp()

    def run(item):
        name, (iters, work) = item
        cg = os.path.join(tmp, name)
        subprocess.run(
            ["valgrind", "--tool=callgrind", "--collect-atstart=no", "--toggle-collect=roi",
             f"--callgrind-out-file={cg}", exe, name, str(iters)],
            check=True, capture_output=True,
        )
        text = open(cg).read()
        total = int(re.search(r"^(?:summary|totals):\s+(\d+)", text, re.M).group(1))
        return name, total / (iters * work)

    with concurrent.futures.ThreadPoolExecutor(max_workers=os.cpu_count() or 1) as pool:
        results = dict(pool.map(run, SCENARIOS.items()))
    json.dump({k: round(v, 2) for k, v in results.items()}, open(out, "w"), indent=2)
    for k, v in results.items():
        print(f"{k:16} {v:10.1f}")


def compare(base, head, threshold, markdown):
    b, h = json.load(open(base)), json.load(open(head))
    rows, failed = [], []
    for name in SCENARIOS:
        if name not in b or name not in h:
            rows.append(f"| `{name}` | {b.get(name, '-')} | {h.get(name, '-')} | new or removed |")
            continue
        change = (h[name] - b[name]) / b[name] * 100
        flag = "regression" if change > threshold else ("faster" if change < -threshold else "")
        if flag == "regression":
            failed.append(name)
        rows.append(f"| `{name}` | {b[name]:.1f} | {h[name]:.1f} | {change:+.1f}% {flag} |".rstrip())
    out = [
        f"### Instructions, base against head (limit +{threshold:g}%)",
        "",
        "| Scenario | Base | Head | Change |",
        "|---|---|---|---|",
        *rows,
        "",
        "Graph scenarios count instructions per node, the others per operation.",
    ]
    if failed:
        out += ["", "**Regression in:** " + ", ".join(f"`{n}`" for n in failed)]
    text = "\n".join(out) + "\n"
    print(text)
    if markdown:
        open(markdown, "a").write(text)
    return 1 if failed else 0


if __name__ == "__main__":
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    m = sub.add_parser("measure")
    m.add_argument("crate")
    m.add_argument("out")
    c = sub.add_parser("compare")
    c.add_argument("base")
    c.add_argument("head")
    c.add_argument("--threshold", type=float, default=5.0)
    c.add_argument("--markdown", default=os.environ.get("GITHUB_STEP_SUMMARY"))
    a = ap.parse_args()
    if a.cmd == "measure":
        measure(a.crate, a.out)
    else:
        sys.exit(compare(a.base, a.head, a.threshold, a.markdown))
