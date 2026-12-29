"""Synthetic Cargo logs. These tests do not require or exercise a GPU."""

import contextlib
import io
import unittest
from pathlib import Path
from unittest import mock

from metal_test_summary import GPU_SUITES, counts, main


METAL = "[wolf-render] selected backend=Metal adapter=mock device_type=IntegratedGpu\nok"
SKIP = "skipping GPU test: no adapter\nok"


def run(suite, *results):
    ignored = sum(result.startswith("ignored") for result in results)
    cases = "".join(f"test case_{i} ... {result}\n" for i, result in enumerate(results))
    return (
        f"     Running tests/{suite}.rs (target/debug/deps/{suite}-000)\n\n"
        f"running {len(results)} tests\n{cases}\n"
        f"test result: ok. {len(results) - ignored} passed; 0 failed; {ignored} ignored; "
        "0 measured; 0 filtered out; finished in 0.00s\n\n"
    )


def fixture(*first):
    return run(GPU_SUITES[0], *first) + "".join(run(s, METAL) for s in GPU_SUITES[1:])


class MetalSummaryTests(unittest.TestCase):
    def summary(self, log):
        with mock.patch.object(Path, "read_text", return_value=log), \
                contextlib.redirect_stdout(io.StringIO()) as output:
            status = main(Path("fixture.log"))
        return status, output.getvalue()

    def test_only_gpu_suites_contribute_to_execution_totals(self):
        log = run("imgdiff", "ok") + fixture(METAL, METAL) + "   Doc-tests wolf_render\n" + run("other")
        self.assertEqual(counts(log)[GPU_SUITES[0]], (2, 0))
        status, output = self.summary(log)
        self.assertEqual(status, 0)
        self.assertIn("5 executed, 0 skipped", output)

    def test_zero_passes_ignored_and_early_returns_always_block_build(self):
        for outputs, expected in (
            ([], (0, 0)),
            (["ignored, requires hardware"], (0, 1)),
            ([SKIP, SKIP], (0, 2)),
            ([METAL, SKIP], (1, 1)),
            ([METAL, "skipping Metal adapter check: unavailable\nok"], (1, 1)),
            ([METAL.replace("\nok", "\nskipping font-dependent test: unavailable\nok")], (0, 1)),
        ):
            with self.subTest(expected=expected):
                log = fixture(*outputs)
                self.assertEqual(counts(log)[GPU_SUITES[0]], expected)
                status, output = self.summary(log)
                self.assertNotEqual(status, 0)
                self.assertIn(f"{expected[0]} executed, {expected[1]} skipped", output)
        status, output = self.summary("".join(run(s, SKIP) for s in GPU_SUITES))
        self.assertNotEqual(status, 0)
        self.assertIn("0 executed, 4 skipped", output)

    def test_unverified_backend_or_incomplete_cargo_log_fails(self):
        log = fixture(METAL, METAL)
        for bad in (
            "", log + log, fixture("ok"), fixture("not run\nok"),
            log.replace("backend=Metal", "backend=Vulkan", 1),
            log.replace("2 passed", "0 passed", 1),
            log.replace("0 filtered out", "1 filtered out", 1),
            log.replace("test result: ok", "test result: FAILED", 1),
            log.replace("case_1", "case_0", 1),
            log.replace("running 2 tests", "running 0 tests", 1),
            log.rsplit("test result:", 1)[0],
        ):
            with self.subTest(log=bad[:80]):
                self.assertNotEqual(self.summary(bad)[0], 0)


if __name__ == "__main__":
    unittest.main()
