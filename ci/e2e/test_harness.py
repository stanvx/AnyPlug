#!/usr/bin/env python3
"""Tests of the end-to-end harness itself: can it be fooled into passing?

Run with: python3 ci/e2e/test_harness.py
"""

import contextlib
import io
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import verify_results  # noqa: E402

GOOD_LOG = "=== E2E VM booted: 6.6.50 ===\nRESULT ok\nreboot: Power down\n"


class VerifierTest(unittest.TestCase):
    def setUp(self):
        self.dir = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.dir)
        self.expected = self.dir / "expected.txt"
        self.expected.write_text("# comment\n\nalpha\nbeta\n")
        self.results = self.dir / "results"
        self.results.mkdir()
        self.write_results([("alpha", "pass"), ("beta", "pass")])
        (self.results / "suite-done").write_text("done\n")
        (self.results / "serial.log").write_text(GOOD_LOG)

    def write_results(self, pairs):
        lines = [
            json.dumps({"test": t, "status": s, "duration_ms": 1, "detail": ""})
            for t, s in pairs
        ]
        (self.results / "results.jsonl").write_text("\n".join(lines) + "\n")

    def verdict(self, vm_status=0):
        argv = ["--suite", "x", "--expected", str(self.expected)]
        argv += ["--results-dir", str(self.results), "--vm-status", str(vm_status)]
        out = io.StringIO()
        env = {"GITHUB_STEP_SUMMARY": str(self.dir / "summary.md")}
        with contextlib.redirect_stdout(out), mock.patch.dict(os.environ, env):
            code = verify_results.main(argv)
        self.output = out.getvalue()
        return code

    def test_all_passed(self):
        self.assertEqual(self.verdict(), 0)
        self.assertIn("passed", (self.dir / "summary.md").read_text())

    def test_failed_test(self):
        self.write_results([("alpha", "pass"), ("beta", "fail")])
        self.assertEqual(self.verdict(), 1)

    def test_skipped_status_is_not_a_pass(self):
        self.write_results([("alpha", "pass"), ("beta", "skip")])
        self.assertEqual(self.verdict(), 1)

    def test_missing_test(self):
        self.write_results([("alpha", "pass")])
        self.assertEqual(self.verdict(), 1)
        self.assertIn("beta: no result", self.output)

    def test_duplicate_result(self):
        self.write_results([("alpha", "pass"), ("beta", "fail"), ("beta", "pass")])
        self.assertEqual(self.verdict(), 1)

    def test_unexpected_test(self):
        self.write_results([("alpha", "pass"), ("beta", "pass"), ("setup", "pass")])
        self.assertEqual(self.verdict(), 1)

    def test_no_results_file(self):
        (self.results / "results.jsonl").unlink()
        self.assertEqual(self.verdict(), 1)

    def test_garbage_in_results_file(self):
        with (self.results / "results.jsonl").open("a") as handle:
            handle.write("not json\n")
        self.assertEqual(self.verdict(), 1)

    def test_no_end_marker(self):
        (self.results / "suite-done").unlink()
        self.assertEqual(self.verdict(), 1)

    def test_vm_timeout_and_qemu_failure(self):
        self.assertEqual(self.verdict(vm_status=124), 1)
        self.assertEqual(self.verdict(vm_status=1), 1)

    def test_empty_serial_log(self):
        (self.results / "serial.log").write_text("")
        self.assertEqual(self.verdict(), 1)

    def test_empty_expected_list(self):
        self.expected.write_text("# nothing\n")
        self.write_results([])
        self.assertEqual(self.verdict(), 1)

    def test_kernel_problems(self):
        for line in (
            "Kernel panic - not syncing: Fatal exception",
            "BUG: kernel NULL pointer dereference, address: 0000000000000000",
            "Oops: 0000 [#1] PREEMPT SMP",
            "WARNING: CPU: 1 PID: 12 at drivers/usb/usbip/vhci_hcd.c:700",
            "INFO: task usbip-client:99 blocked for more than 30 seconds.",
            "watchdog: BUG: soft lockup - CPU#0 stuck for 26s!",
            "BUG: sleeping function called from invalid context at mm/slab.h:306",
        ):
            with self.subTest(line=line):
                (self.results / "serial.log").write_text(GOOD_LOG + "[  9.1] " + line + "\n")
                self.assertEqual(self.verdict(), 1)
                self.assertIn(line, self.output)

    def write_latency(self, rows):
        self.expected.write_text("alpha\nbeta\nlatency_against_reference\n")
        self.write_results([(t, "pass") for t in ("alpha", "beta", "latency_against_reference")])
        lines = [json.dumps({"path": p, "kind": k, "p50_us": us}) for p, k, us in rows]
        (self.results / "latency.jsonl").write_text("\n".join(lines) + "\n")

    def test_latency_is_compared_with_the_reference(self):
        reference = [("reference", "input", 2000), ("reference", "roundtrip", 4000)]
        self.write_latency([*reference, ("anyplug", "input", 2500), ("anyplug", "roundtrip", 5000)])
        self.assertEqual(self.verdict(), 0)
        self.write_latency([*reference, ("anyplug", "input", 2500), ("anyplug", "roundtrip", 9000)])
        self.assertEqual(self.verdict(), 1)
        self.assertIn("roundtrip latency is 2.25 times", self.output)

    def test_missing_latency_is_a_failure(self):
        self.write_latency([("anyplug", "input", 2500), ("anyplug", "roundtrip", 5000)])
        self.assertEqual(self.verdict(), 1)
        self.write_latency([])
        self.assertEqual(self.verdict(), 1)


class SuiteRunnerTest(unittest.TestCase):
    """run-suite.sh, run on the host with a made-up suite."""

    LIB = "fail() { echo \"$*\" > \"${T}/reason\"; exit 1; }\ncleanup() { :; }\n"

    def setUp(self):
        self.dir = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.dir)
        for name in ("expected", "share", "tmp"):
            (self.dir / name).mkdir()
        (self.dir / "lib.sh").write_text(self.LIB)

    def run_suite(self, listed, script, timeout="5"):
        (self.dir / "expected" / "x.txt").write_text("\n".join(listed) + "\n")
        (self.dir / "suite-x.sh").write_text(script)
        env = dict(os.environ, E2E_DIR=str(self.dir), SHARE=str(self.dir / "share"),
                   E2E_TMP=str(self.dir / "tmp"), TEST_TIMEOUT=timeout)
        subprocess.run(["sh", str(HERE / "run-suite.sh"), "x"], env=env, check=False,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        lines = (self.dir / "share" / "results.jsonl").read_text().splitlines()
        return {r["test"]: r for r in map(json.loads, lines)}

    def test_pass_fail_and_reason(self):
        got = self.run_suite(["good", "bad"], "test_good() { :; }\n"
                             "test_bad() { fail 'said \"no\" \\ here'; }\n")
        self.assertEqual(got["good"]["status"], "pass")
        self.assertEqual(got["bad"]["status"], "fail")
        self.assertEqual(got["bad"]["detail"], "said no  here")
        self.assertTrue((self.dir / "share" / "suite-done").exists())

    def test_listed_but_not_defined(self):
        got = self.run_suite(["ghost"], "")
        self.assertEqual(got["ghost"]["status"], "fail")

    def test_defined_but_not_listed(self):
        got = self.run_suite(["good"], "test_good() { :; }\ntest_forgotten() { :; }\n")
        self.assertEqual(got["forgotten"]["status"], "fail")

    def test_hang_is_a_failure_and_does_not_stop_the_suite(self):
        got = self.run_suite(["hang", "good"], "test_hang() { sleep 60; }\ntest_good() { :; }\n",
                             timeout="1")
        self.assertEqual(got["hang"]["status"], "fail")
        self.assertIn("timed out", got["hang"]["detail"])
        self.assertEqual(got["good"]["status"], "pass")


class ListsTest(unittest.TestCase):
    def test_expected_lists_match_the_suites(self):
        for listing in sorted((HERE / "expected").glob("*.txt")):
            script = (HERE / f"suite-{listing.stem}.sh").read_text()
            defined = {line[5:].split("(")[0] for line in script.splitlines()
                       if line.startswith("test_")}
            self.assertEqual(set(verify_results.read_expected(listing)), defined)

    def test_kernel_config_check_rejects_a_dropped_option(self):
        with tempfile.TemporaryDirectory() as tmp:
            final = Path(tmp) / "config.final"
            fragment = HERE.parent / "kernel" / "config"
            check = ["bash", str(HERE.parent / "build-kernel.sh"), "--verify-config",
                     str(fragment), str(final)]
            final.write_text(fragment.read_text())
            self.assertEqual(subprocess.run(check, capture_output=True).returncode, 0)
            final.write_text(fragment.read_text().replace(
                "CONFIG_USBIP_VHCI_HCD=y", "# CONFIG_USBIP_VHCI_HCD is not set"))
            bad = subprocess.run(check, capture_output=True, text=True)
            self.assertNotEqual(bad.returncode, 0)
            self.assertIn("CONFIG_USBIP_VHCI_HCD=y", bad.stderr)


if __name__ == "__main__":
    unittest.main()
