"""Check the benchmark refuses timings of a poly that did not check the corpus.

The script runs for real against a stub poly and a stub hyperfine, which runs each command once and records its
exit code the way hyperfine does.
"""

import os
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "mise-tasks/bench/hyperfine.sh"

HYPERFINE = """#!/usr/bin/env python3
import json, shlex, subprocess, sys

out, commands, args = None, [], iter(sys.argv[1:])
for arg in args:
    if arg == "--export-json":
        out = next(args)
    elif arg == "--parameter-list":
        next(args), next(args)
    elif arg in ("--warmup", "--runs", "--prepare"):
        next(args)
    elif not arg.startswith("-"):
        commands.append(arg.replace("{jobs}", "1"))
results = []
for command in commands:
    code = subprocess.run(shlex.split(command), stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).returncode
    results.append({"command": command, "mean": 1, "stddev": 0, "min": 1, "max": 1, "exit_codes": [code]})
with open(out, "w") as file:
    json.dump({"results": results}, file)
"""

# A coverage run asks for JSON, a timed one does not; both answer from the environment.
POLY = """#!/usr/bin/env python3
import json, os, sys

kind = sys.argv[1]
if "json" in sys.argv:
    checked, errored = json.loads(os.environ[f"STUB_{kind.upper()}"])
    errors = [{"path": "src/lib.rs", "message": os.environ["STUB_ERROR"]}] * errored
    degraded = [{"tool": "rustfmt", "language": "rust", "reason": "not found on PATH", "files": ["src/lib.rs"]}]
    summary = {"checked": checked, "skipped": 0, "errored": errored}
    missing = [{"name": "web", "kind": "incompatible", "reason": "incompatible: web: no lock", "blocking": True}]
    document = {"results": [], "errors": errors, "degraded": degraded, "summary": summary}
    print(json.dumps({**document, "components": {"used": [], "installed_now": [], "missing": missing}}))
    sys.exit(2 if errored else 1)
if kind in ("lint", "fmt"):
    if "--no-cache" not in sys.argv:
        sys.exit(int(os.environ["STUB_CACHED_EXIT"]))
    sys.exit(int(os.environ.get("STUB_TIMED_EXIT", "1")))
"""


def bench(
    *flags: str,
    lint: str = "[3, 0]",
    fmt: str = "[3, 0]",
    timed_exit: str = "1",
    cached_exit: str = "1",
    error: str = "grammar 'rust' is unavailable",
) -> subprocess.CompletedProcess[str]:
    with tempfile.TemporaryDirectory() as directory:
        base = Path(directory)
        (base / "bin").mkdir()
        (base / "corpus").mkdir()
        for name, body in {"bin/hyperfine": HYPERFINE, "poly": POLY}.items():
            (base / name).write_text(body, encoding="utf-8")
            (base / name).chmod(0o755)
        return subprocess.run(
            ["bash", str(SCRIPT), str(base / "corpus"), str(base / "out"), "--new", str(base / "poly"), *flags],
            env={
                **os.environ,
                "PATH": f"{base / 'bin'}{os.pathsep}{os.environ['PATH']}",
                "STUB_LINT": lint,
                "STUB_FMT": fmt,
                "STUB_TIMED_EXIT": timed_exit,
                "STUB_CACHED_EXIT": cached_exit,
                "STUB_ERROR": error,
            },
            capture_output=True,
            text=True,
            check=False,
        )


class CoverageTests(unittest.TestCase):
    def test_complete_coverage_with_findings_is_timed(self) -> None:
        run = bench()
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertIn("summary.md written", run.stdout)
        self.assertIn("1 rust files handled without rustfmt", run.stderr)

    def test_a_missing_grammar_is_refused(self) -> None:
        run = bench(lint="[1, 2]")
        self.assertEqual(run.returncode, 1, run.stdout)
        self.assertIn("lint failed on 2 files", run.stderr)
        self.assertIn("grammar 'rust' is unavailable", run.stderr)
        self.assertNotIn("== startup", run.stdout)

    def test_allowing_missing_components_excuses_only_their_failures(self) -> None:
        flag, missing = "--allow-missing-components", "incompatible: web: no lock"
        run = bench(flag, lint="[1, 2]", error=missing)
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertIn("summary.md written", run.stdout)
        for error in ("grammar 'rust' is unavailable", f"{missing}; grammar 'rust' is unavailable"):
            run = bench(flag, lint="[1, 2]", error=error)
            self.assertEqual(run.returncode, 1, run.stdout)
            self.assertIn("lint failed on 2 files", run.stderr)
            self.assertNotIn("summary.md written", run.stdout)
        run = bench(lint="[1, 2]", error=missing)
        self.assertEqual(run.returncode, 1, run.stdout)

    def test_a_missing_formatter_is_refused(self) -> None:
        run = bench(fmt="[1, 2]")
        self.assertEqual(run.returncode, 1, run.stdout)
        self.assertIn("fmt failed on 2 files", run.stderr)

    def test_a_run_that_checks_nothing_is_refused(self) -> None:
        run = bench(lint="[0, 0]")
        self.assertEqual(run.returncode, 1, run.stdout)
        self.assertIn("checked no file", run.stderr)

    def test_a_failing_timed_run_is_refused(self) -> None:
        run = bench(timed_exit="2")
        self.assertEqual(run.returncode, 1, run.stdout)
        self.assertIn("exited 2", run.stderr)
        self.assertNotIn("summary.md written", run.stdout)

    def test_a_failed_warm_up_of_the_cache_is_refused(self) -> None:
        run = bench(cached_exit="2")
        self.assertEqual(run.returncode, 1, run.stdout)
        self.assertIn("priming the cache", run.stderr)
        self.assertNotIn("summary.md written", run.stdout)


if __name__ == "__main__":
    unittest.main()
