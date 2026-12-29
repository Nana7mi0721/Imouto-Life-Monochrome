"""Verify serial, uncaptured wolf-render integration tests on the Metal runner."""

from __future__ import annotations

import re
import sys
from pathlib import Path


GPU_SUITES = ("hidpi_game_text", "metal_contract", "offscreen", "paged_and_sdf")
RUN = re.compile(r"(?m)^[ \t]*(?:Running |Doc-tests )([^\n]+)")
SUMMARY = re.compile(
    r"(?m)^test result: ok\. (\d+) passed; 0 failed; (\d+) ignored; "
    r"0 measured; 0 filtered out(?:;.*)?$"
)
CASE = re.compile(r"(?m)^test ([\w:]+) \.\.\. ")
BACKEND = re.compile(r"\[wolf-render\] selected backend=(\w+) ")


def suite_counts(suite: str, body: str) -> tuple[int, int]:
    totals = list(SUMMARY.finditer(body))
    announced = re.findall(r"(?m)^running (\d+) tests?$", body)
    if len(totals) != 1 or len(announced) != 1:
        raise ValueError(f"Missing or ambiguous successful test summary for {suite}")
    passed, ignored = map(int, totals[0].groups())
    cases = list(CASE.finditer(body))
    if (len(cases) != passed + ignored or len(cases) != int(announced[0])
            or len({c[1] for c in cases}) != len(cases)):
        raise ValueError(f"Inconsistent test counts for {suite}")

    ran = skipped = libtest_ignored = 0
    for index, case in enumerate(cases):
        end = cases[index + 1].start() if index + 1 < len(cases) else totals[0].start()
        output = body[case.end():end].strip()
        if re.fullmatch(r"ignored(?:, .*)?", output):
            libtest_ignored += 1
        elif not re.search(r"(?:^|\n)ok$", output):
            raise ValueError(f"Missing test completion for {suite}::{case[1]}")
        elif re.search(r"\bskipp(?:ing|ed)\b", output, re.IGNORECASE):
            # Early returns for missing adapters or fonts still end with libtest's "ok".
            skipped += 1
        elif set(BACKEND.findall(output)) != {"Metal"}:
            raise ValueError(f"Missing or unexpected GPU backend for {suite}::{case[1]}")
        else:
            ran += 1
    if libtest_ignored != ignored:
        raise ValueError(f"Inconsistent ignored count for {suite}")
    return ran, skipped + ignored


def counts(log: str) -> dict[str, tuple[int, int]]:
    runs = list(RUN.finditer(log))
    results = {}
    for index, run in enumerate(runs):
        match = re.match(r"tests[\\/](\w+)\.rs\s", run[1])
        if not match or match[1] not in GPU_SUITES:
            continue
        suite = match[1]
        if suite in results:
            raise ValueError(f"Duplicate run for {suite}")
        end = runs[index + 1].start() if index + 1 < len(runs) else len(log)
        results[suite] = suite_counts(suite, log[run.end():end])
    missing = set(GPU_SUITES) - results.keys()
    if missing:
        raise ValueError(f"Missing GPU test suites: {', '.join(sorted(missing))}")
    return results


def main(path: Path) -> int:
    try:
        suites = counts(path.read_text(encoding="utf-8"))
    except (OSError, ValueError) as error:
        print(f"Metal verification failed — {error}")
        return 1
    for name, (ran, skipped) in suites.items():
        print(f"- {name} on Metal — {ran} executed, {skipped} skipped")
    print(f"\nMetal integration tests — {sum(n for n, _ in suites.values())} executed, "
          f"{sum(n for _, n in suites.values())} skipped")
    if any(not ran or skipped for ran, skipped in suites.values()):
        print("Metal verification failed — empty suite or skipped tests")
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(Path(sys.argv[1])))
