#!/usr/bin/env python3
"""Decide whether an end-to-end run passed.

The VM only reports; this script, on the host, is the judge. A run passes only
if the VM ended by itself, wrote its end marker, reported exactly one "pass"
for every test in the expected list and nothing else, and left no trace of a
kernel problem in the serial log. Anything missing is a failure.
"""

import argparse
import json
import os
import re
import statistics
import sys
from pathlib import Path

KERNEL_PROBLEMS = re.compile(
    r"Kernel panic|Oops|BUG:|kernel BUG at|general protection fault|WARNING: CPU"
    r"|Call Trace:|soft lockup|hard LOCKUP|rcu.*detected stalls"
    r"|blocked for more than \d+ seconds|list_(?:add|del) corruption"
)
# The test that measures AnyPlug and the reference in one boot, and how much
# longer than the reference AnyPlug may take (ratio of the median latencies).
# Emulated without KVM, 28 rounds of 300 samples gave ratios of 1.0 to 1.34,
# and up to 1.53 for the server before its write path was reworked. 2.0 leaves
# room for busy runners and still catches what matters: a delayed or batched
# reply. Absolute numbers depend on the host and
# are not checked.
LATENCY_TEST = "latency_against_reference"
LATENCY_LIMIT = 2.0
SERIAL_TAIL_LINES = 3000
SUMMARY_TAIL_LINES = 80


def read_expected(path):
    lines = (line.strip() for line in path.read_text().splitlines())
    return [line for line in lines if line and not line.startswith("#")]


def read_jsonl(path, problems, required=True):
    if not path.is_file():
        if required:
            problems.append(f"{path.name} is missing: the VM never reported")
        return []
    rows = []
    for number, line in enumerate(path.read_text(errors="replace").splitlines(), 1):
        if not line.strip():
            continue
        try:
            row = json.loads(line)
        except ValueError:
            row = None
        if isinstance(row, dict):
            rows.append(row)
        else:
            problems.append(f"{path.name}:{number} is not a JSON object: {line[:120]}")
    return rows


def latency_problems(latency):
    """Compare AnyPlug with the reference implementation of the same run."""
    problems = []
    for kind in ("input", "roundtrip"):
        medians = {}
        for path in ("anyplug", "reference"):
            values = [r.get("p50_us") for r in latency
                      if r.get("path") == path and r.get("kind") == kind]
            if not values or not all(isinstance(v, int) and v > 0 for v in values):
                problems.append(f"no usable {kind} latency for {path}")
            else:
                medians[path] = statistics.median(values)
        if len(medians) == 2:
            ratio = medians["anyplug"] / medians["reference"]
            print(f"latency, {kind}: {ratio:.2f} times the reference (limit {LATENCY_LIMIT})")
            if ratio > LATENCY_LIMIT:
                problems.append(f"{kind} latency is {ratio:.2f} times the reference, "
                                f"more than {LATENCY_LIMIT}")
    return problems


def judge(expected, results_dir, vm_status):
    """Return (rows for the table, list of problems, latency rows)."""
    problems = []
    if not expected:
        problems.append("the list of expected tests is empty")
    if vm_status in (124, 137):
        problems.append(f"the VM was killed by the timeout (status {vm_status})")
    elif vm_status != 0:
        problems.append(f"QEMU exited with status {vm_status}")

    results = read_jsonl(results_dir / "results.jsonl", problems)
    latency = read_jsonl(results_dir / "latency.jsonl", problems, required=False)
    if not (results_dir / "suite-done").is_file():
        problems.append("the suite did not reach its end (suite-done is missing)")

    rows = []
    for name in expected:
        found = [r for r in results if r.get("test") == name]
        if len(found) != 1:
            why = "no result" if not found else f"{len(found)} results"
            problems.append(f"{name}: {why}")
            rows.append((name, "MISSING" if not found else "DUPLICATE", 0, why))
            continue
        status = found[0].get("status")
        detail = str(found[0].get("detail", ""))
        rows.append((name, str(status).upper(), found[0].get("duration_ms", 0), detail))
        if status != "pass":
            problems.append(f"{name}: {status}: {detail}")
    for row in results:
        if row.get("test") not in expected:
            name, detail = str(row.get("test")), str(row.get("detail", ""))
            problems.append(f"{name}: not an expected test: {detail}")
            rows.append((name, "UNEXPECTED", row.get("duration_ms", 0), detail))

    if LATENCY_TEST in expected:
        problems += latency_problems(latency)

    serial = results_dir / "serial.log"
    text = serial.read_text(errors="replace") if serial.is_file() else ""
    if not text.strip():
        problems.append("the serial log is empty: the VM did not boot")
    hits = [line.strip() for line in text.splitlines() if KERNEL_PROBLEMS.search(line)]
    if hits:
        problems.append(f"kernel problem in the serial log ({len(hits)} lines), first: {hits[0][:200]}")
    return rows, problems, latency


def markdown(suite, rows, problems, latency, serial_tail):
    def cell(value):
        return str(value).replace("|", "\\|").replace("\n", " ")

    out = [f"## USB/IP end to end: {suite} {'FAILED' if problems else 'passed'}", ""]
    out += ["| Test | Result | Duration | Detail |", "|---|---|---|---|"]
    out += [f"| {cell(n)} | {cell(s)} | {cell(d)} ms | {cell(t)} |" for n, s, d, t in rows]
    if latency:
        keys = ["path", "kind", "count", "min_us", "p50_us", "p95_us", "p99_us", "max_us"]
        out += ["", "### HID latency in the VM, microseconds", ""]
        out += ["| " + " | ".join(keys) + " |", "|" + "---|" * len(keys)]
        out += ["| " + " | ".join(cell(r.get(k, "")) for k in keys) + " |" for r in latency]
    if problems:
        out += ["", "### Problems", ""] + [f"- {cell(p)}" for p in problems]
        out += ["", "<details><summary>End of the serial log</summary>", "", "```"]
        out += serial_tail[-SUMMARY_TAIL_LINES:] + ["```", "", "</details>"]
    return "\n".join(out) + "\n"


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--suite", required=True)
    parser.add_argument("--expected", required=True, type=Path)
    parser.add_argument("--results-dir", required=True, type=Path)
    parser.add_argument("--vm-status", required=True, type=int)
    args = parser.parse_args(argv)

    rows, problems, latency = judge(
        read_expected(args.expected), args.results_dir, args.vm_status
    )
    serial = args.results_dir / "serial.log"
    tail = []
    if serial.is_file():
        tail = serial.read_text(errors="replace").splitlines()[-SERIAL_TAIL_LINES:]

    in_actions = os.environ.get("GITHUB_ACTIONS") == "true"
    print(f"{'::group::' if in_actions else '--- '}serial log, last {len(tail)} lines")
    print("\n".join(tail))
    if in_actions:
        print("::endgroup::")
    print(f"--- results of suite {args.suite}")
    for name, status, duration, detail in rows:
        print(f"{status:<10} {name:<40} {duration:>7} ms  {detail}")
    for row in latency:
        print(json.dumps(row))

    for problem in problems:
        print(f"::error title=E2E {args.suite}::{problem}" if in_actions else f"PROBLEM: {problem}")
    if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(summary, "a", encoding="utf-8") as handle:
            handle.write(markdown(args.suite, rows, problems, latency, tail))
    print(f"E2E {args.suite}: {'FAILED' if problems else 'PASSED'}")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
