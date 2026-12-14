#!/usr/bin/env python3
"""Parity oracle (the cache by default, any other suite with ORACLE_ROOT): BoxLang 1.21 (snapshot until it is released) is the reference, MatchBox must print the same.

Each file in `cases/` is a `.bxs` script that prints deterministic lines. `record` runs every
case on JVM BoxLang (twice, to reject non deterministic output) and stores the output in
`expected/`. `check` runs every case on MatchBox and diffs it against `expected/`.

    python3 tests/cache_oracle/oracle.py fetch            # download the BoxLang jar
    python3 tests/cache_oracle/oracle.py record           # rewrite expected/ from BoxLang
    python3 tests/cache_oracle/oracle.py verify           # is expected/ still what BoxLang prints?
    python3 tests/cache_oracle/oracle.py check            # does MatchBox match expected/?
    python3 tests/cache_oracle/oracle.py check eviction   # only cases whose name contains "eviction"

Environment: BOXLANG_JAR (default ~/.cache/matchbox-oracle/boxlang-<version>.jar) and
MATCHBOX_BIN (default target/debug/matchbox). Standard library only.
"""

import difflib
import os
import pathlib
import re
import subprocess
import sys
import urllib.request

# ORACLE_ROOT points the harness at another suite, such as tests/scheduler_oracle: same layout, same commands.
ROOT = pathlib.Path(os.environ["ORACLE_ROOT"]).resolve() if "ORACLE_ROOT" in os.environ else pathlib.Path(__file__).resolve().parent
REPO = pathlib.Path(__file__).resolve().parent.parent.parent
CASES = ROOT / "cases"
CONFIG = ROOT / "config" if (ROOT / "config").is_dir() else ROOT  # the working directory of every run: matchbox.toml and boxlang.json declare the datasources
APP_CASES = ROOT / "app"  # cases that run inside an application: the folder has an Application.bx
EXPECTED = ROOT / "expected"
BOXLANG_VERSION = "1.21.0-snapshot"
JAR_URL = f"https://downloads.ortussolutions.com/ortussolutions/boxlang/{BOXLANG_VERSION}/boxlang-{BOXLANG_VERSION}.jar"
JAR = pathlib.Path(
    os.environ.get("BOXLANG_JAR", pathlib.Path.home() / ".cache" / "matchbox-oracle" / f"boxlang-{BOXLANG_VERSION}.jar")
)
MATCHBOX = pathlib.Path(os.environ.get("MATCHBOX_BIN", REPO / "target" / "debug" / "matchbox"))
TIMEOUT_SECONDS = 120


def fetch() -> int:
    """Download the pinned BoxLang jar unless it is already there."""
    if JAR.exists():
        print(f"already present: {JAR}")
        return 0
    JAR.parent.mkdir(parents=True, exist_ok=True)
    print(f"downloading {JAR_URL}")
    urllib.request.urlretrieve(JAR_URL, JAR)
    print(f"saved {JAR}")
    return 0


def selected(filters: list[str]) -> list[pathlib.Path]:
    """The case files whose name contains one of the filters (all of them when there are none)."""
    cases = sorted([*CASES.glob("*.bxs"), *CASES.glob("*.bxm"), *CASES.glob("c[0-9]*.bx"), *APP_CASES.glob("*.bxs")], key=lambda c: c.stem)
    if filters:
        cases = [c for c in cases if any(f in c.stem for f in filters)]
    return cases


def run(command: list[str], case: pathlib.Path) -> tuple[int, str]:
    """Run one case. Returns the exit code and stdout, with stderr appended after a marker line when it holds an error."""
    try:
        done = subprocess.run(
            command + [str(case)], capture_output=True, text=True, timeout=TIMEOUT_SECONDS, cwd=CONFIG
        )
    except subprocess.TimeoutExpired:
        return 124, "TIMEOUT\n"
    return done.returncode, done.stdout


LOG_LINE = re.compile(r"^\[\d{4}-\d\d-\d\dT[^\]]*\] \[[^\]]*\] \[(WARN|INFO|DEBUG)\s*\]")


def boxlang(case: pathlib.Path) -> tuple[int, str]:
    """Run one case on BoxLang. Its own log lines (a missing driver module, say) are not script output and are dropped."""
    code, output = run(["java", "-jar", str(JAR), *(["--bx-config", str(CONFIG / "boxlang.json")] if (CONFIG / "boxlang.json").exists() else [])], case)
    kept = [line for line in output.splitlines(keepends=True) if not LOG_LINE.match(line)]
    return code, "".join(kept)


def matchbox(case: pathlib.Path) -> tuple[int, str]:
    return run([str(MATCHBOX)], case)


def record(filters: list[str]) -> int:
    """Write expected/ from BoxLang. A case must print the same thing twice, or it is rejected."""
    EXPECTED.mkdir(exist_ok=True)
    bad = 0
    for case in selected(filters):
        code1, out1 = boxlang(case)
        code2, out2 = boxlang(case)
        if code1 != 0 or code2 != 0:
            print(f"FAIL   {case.stem}: BoxLang exited with {code1}/{code2}")
            bad += 1
        elif out1 != out2:
            print(f"FLAKY  {case.stem}: two BoxLang runs printed different output")
            for line in difflib.unified_diff(out1.splitlines(), out2.splitlines(), "run1", "run2", lineterm="", n=0):
                print("       " + line)
            bad += 1
        else:
            (EXPECTED / f"{case.stem}.out").write_text(out1)
            print(f"ok     {case.stem} ({len(out1.splitlines())} lines)")
    return 1 if bad else 0


def compare(engine, label: str, filters: list[str]) -> int:
    bad = 0
    for case in selected(filters):
        expected_file = EXPECTED / f"{case.stem}.out"
        if not expected_file.exists():
            print(f"MISSING {case.stem}: no expected/{expected_file.name}, run `record`")
            bad += 1
            continue
        code, out = engine(case)
        expected = expected_file.read_text()
        if code == 0 and out == expected:
            print(f"ok     {case.stem}")
            continue
        bad += 1
        print(f"DIFF   {case.stem} ({label} exit {code})")
        for line in difflib.unified_diff(
            expected.splitlines(), out.splitlines(), "boxlang", label, lineterm="", n=1
        ):
            print("       " + line)
    total = len(selected(filters))
    print(f"\n{total - bad}/{total} cases match")
    return 1 if bad else 0


def main(argv: list[str]) -> int:
    if not argv or argv[0] not in {"fetch", "record", "verify", "check"}:
        print(__doc__)
        return 2
    command, filters = argv[0], argv[1:]
    if command == "fetch":
        return fetch()
    if command in {"record", "verify"} and not JAR.exists():
        print(f"BoxLang jar not found at {JAR}; run `fetch` or set BOXLANG_JAR")
        return 2
    if command == "check" and not MATCHBOX.exists():
        print(f"MatchBox binary not found at {MATCHBOX}; run `cargo build` or set MATCHBOX_BIN")
        return 2
    if command == "record":
        return record(filters)
    if command == "verify":
        return compare(boxlang, "boxlang-now", filters)
    return compare(matchbox, "matchbox", filters)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
