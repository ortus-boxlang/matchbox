#!/usr/bin/env python3
"""Records and verifies the Application.bx parity cases.

Every directory in cases/ is a small application: an Application.bx, the files it maps, and an entry
script (t.bxs, or Launcher.bx when the case has one). expected/<case>.txt is what BoxLang printed when the
entry ran with the case directory as the working directory, and expected/<case>.exit its exit code when that
is not 0.

    python3 tests/application_oracle/oracle.py record   # rewrite expected/ from BoxLang
    python3 tests/application_oracle/oracle.py verify   # is expected/ still what BoxLang prints?

BOXLANG overrides the boxlang command. Standard library only.
"""
import os
import re
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
CASES = os.path.join(HERE, "cases")
EXPECTED = os.path.join(HERE, "expected")
BOXLANG = os.environ.get("BOXLANG", "boxlang")


def entry(case):
    return "Launcher.bx" if os.path.exists(os.path.join(CASES, case, "Launcher.bx")) else "t.bxs"


def run(case):
    """What BoxLang prints for a case, without the stack trace it logs for an uncaught error, and its exit code."""
    result = subprocess.run([BOXLANG, entry(case)], cwd=os.path.join(CASES, case), capture_output=True, text=True)
    out = result.stdout
    # BoxLang logs `[timestamp] [thread] [ERROR] ...` and a stack, up to a blank line, before it calls onError.
    out = re.sub(r"^\[\d{4}-\d\d-\d\dT[^\n]*\n(?:\t[^\n]*\n)*\n", "", out, flags=re.M)
    return "\n".join(line for line in out.split("\n") if not line.startswith("Picked up ")), result.returncode


def main():
    mode = sys.argv[1] if len(sys.argv) > 1 else "verify"
    failed = False
    for case in sorted(os.listdir(CASES)):
        path = os.path.join(EXPECTED, case + ".txt")
        got, code = run(case)
        exit_path = os.path.join(EXPECTED, case + ".exit")
        if mode == "record":
            open(path, "w").write(got)
            if code:
                open(exit_path, "w").write(str(code))
            elif os.path.exists(exit_path):
                os.remove(exit_path)
        elif got != open(path).read() or code != (int(open(exit_path).read()) if os.path.exists(exit_path) else 0):
            print("differs:", case)
            failed = True
    sys.exit(1 if failed else 0)


main()
