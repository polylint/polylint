#!/usr/bin/env bash
#MISE description="Wall-time and peak-RSS scenarios for one or two poly binaries over a corpus, via hyperfine"
#USAGE arg "<corpus>" help="Directory to lint and format"
#USAGE arg "<out_dir>" help="Directory for the per-binary JSON exports and summary.md"
#USAGE flag "--old <poly>" help="Baseline poly binary"
#USAGE flag "--new <poly>" help="Candidate poly binary (the only binary when --old is absent)"
#USAGE flag "--warmup <n>" help="Warmup runs per scenario (env POLY_BENCH_WARMUP, default 3)"
#USAGE flag "--runs <n>" help="Timed runs per scenario (env POLY_BENCH_RUNS, default 30)"
#USAGE flag "--allow-missing-components" help="Benchmark even when the binary cannot load its downloadable components"
# Run poly under hyperfine: startup, cold lint, cold fmt, warm lint, warm fmt, touched-but-identical
# lint, pre-commit hooks (when the corpus has a [hooks] config) and thread scaling.
#
# Usage: mise run bench:hyperfine CORPUS OUT_DIR --new target/release/poly [--old /path/to/old/poly]
# Every run uses -N -i (lint findings exit non-zero) and a POLY_CACHE_HOME in a fresh temp dir, so the
# real cache is never read or written. With both binaries a side-by-side markdown table (mean, sigma,
# delta) is written to OUT_DIR/summary.md. The corpus is scratch: the touched scenario rewrites every
# file's mtime.
#
# Before timing, each binary lints and formats the corpus once in the same environment. The run is refused when that
# errors on a file (a missing grammar or formatter), checks none, or cannot load its components (a core build with no
# embedded lock, a missing dev lock) without --allow-missing-components. Afterwards a recorded exit code other than 0
# or 1 (findings) fails the run. Build a binary with every engine linked: docs/benchmarking.md.
set -euo pipefail
shopt -s inherit_errexit

usage="usage: hyperfine.sh CORPUS OUT_DIR [--old POLY] --new POLY [--warmup N] [--runs N] [--allow-missing-components]"
old="" new="" corpus="" out="" allow_missing=false
warmup="${POLY_BENCH_WARMUP:-3}"
runs="${POLY_BENCH_RUNS:-30}"
positional=()
while (($#)); do
  case "$1" in
  --old)
    old="${2:?--old needs a path}"
    shift
    ;;
  --new)
    new="${2:?--new needs a path}"
    shift
    ;;
  --warmup)
    warmup="${2:?--warmup needs a number}"
    shift
    ;;
  --runs)
    runs="${2:?--runs needs a number}"
    shift
    ;;
  --allow-missing-components) allow_missing=true ;;
  -*)
    echo "unknown flag: $1 ($usage)" >&2
    exit 2
    ;;
  *) positional+=("$1") ;;
  esac
  shift
done
[[ ${#positional[@]} -eq 2 ]] || {
  echo "$usage" >&2
  exit 2
}
corpus="${positional[0]}"
out="${positional[1]}"
[[ -n "$new" ]] || {
  echo "--new is required ($usage)" >&2
  exit 2
}

command -v hyperfine >/dev/null || {
  echo "hyperfine is not installed" >&2
  exit 1
}
for bin in $old $new; do
  [[ -x "$bin" ]] || {
    echo "not an executable: $bin" >&2
    exit 1
  }
done
[[ -d "$corpus" ]] || {
  echo "not a directory: $corpus" >&2
  exit 1
}
corpus="$(cd "$corpus" && pwd)"
mkdir -p "$out"
out="$(cd "$out" && pwd)"

cache_home="$(mktemp -d)"
trap 'rm -rf "$cache_home"' EXIT
export POLY_CACHE_HOME="$cache_home"

if [[ "$(uname -s)" == Darwin ]]; then
  time_cmd=(/usr/bin/time -l)
  cpus="$(sysctl -n hw.ncpu)"
else
  time_cmd=(/usr/bin/time -v)
  cpus="$(nproc)"
fi
jobs_list="1,2,4,8,$cpus"

hf=(hyperfine -N -i --warmup "$warmup" --runs "$runs")

# Lint and format the corpus once, in the environment the timed runs get, and refuse a binary that errors on a
# file or checks none: its timings would measure the failure.
check_coverage() {
  local poly="$1" kind code document log
  document="$(mktemp)"
  log="$(mktemp)"
  local -a command
  for kind in lint fmt; do
    command=("$poly" "$kind" --no-cache --format json)
    [[ "$kind" == fmt ]] || command+=(--workspace never)
    code=0
    "${command[@]}" "$corpus" >"$document" 2>"$log" || code=$?
    if grep -q "embeds no component lock" "$log"; then
      if [[ "$allow_missing" == true ]]; then
        echo "warning: $poly embeds no component lock; tier-1 engines are not exercised" >&2
      else
        echo "error: $poly prints 'embeds no component lock' for $corpus: its downloadable engines cannot load," >&2
        echo "so the numbers would skip them. Build a component-enabled binary (docs/benchmarking.md) or" >&2
        echo "pass --allow-missing-components." >&2
        rm -f "$document" "$log"
        exit 1
      fi
    fi
    if ! python3 -I - "$document" "$poly $kind" "$code" "$allow_missing" <<'PY'
import json, sys

path, label, code, allow_missing = sys.argv[1], sys.argv[2], int(sys.argv[3]), sys.argv[4] == "true"
try:
    with open(path, encoding="utf-8") as file:
        document = json.load(file)
    checked, errored = document["summary"]["checked"], document["summary"]["errored"]
except (ValueError, KeyError, TypeError):
    sys.exit(f"error: {label} exited {code} without a coverage summary")
print(f"{label}: {checked} files checked, {errored} errored, exit {code}")
for tool in document.get("degraded") or []:
    print(f"warning: {label}: {len(tool['files'])} {tool['language']} files handled without {tool['tool']}", file=sys.stderr)

# A file's message joins the reasons of every engine that failed on it, so one is excused only when nothing but
# missing components is left in it.
missing = [component["reason"] for component in (document.get("components") or {}).get("missing", [])]


def excused(message):
    for reason in missing:
        message = message.replace(reason, "")
    return allow_missing and not message.strip("; ")


failures = [error for error in document["errors"] if not excused(error["message"])]
if failures:
    for error in failures[:3]:
        print(f"  {error['path']}: {error['message']}", file=sys.stderr)
    sys.exit(f"error: {label} failed on {len(failures)} files; the timings would measure the failures")
if not checked:
    sys.exit(f"error: {label} checked no file")
if code not in ((0, 1, 2) if allow_missing and missing else (0, 1)):
    sys.exit(f"error: {label} exited {code}: 0 and 1 (findings) are the only complete runs")
PY
    then
      cat "$log" >&2
      rm -f "$document" "$log"
      exit 1
    fi
  done
  rm -f "$document" "$log"
}

# Refuse recorded runs that did not complete: hyperfine's -i lets ordinary findings (exit 1) through, and with them
# every other failure.
check_exit_codes() {
  python3 -I - "$allow_missing" "$@" <<'PY'
import json, sys

allowed = {0, 1, 2} if sys.argv[1] == "true" else {0, 1}
failed = False


def exit_codes(node):
    """Every exit code under a result: hyperfine 1 keeps one `exit_codes` list, hyperfine 2 a code per measurement.
    A null is a run ended by a signal."""
    if isinstance(node, list):
        return [code for item in node for code in exit_codes(item)]
    if not isinstance(node, dict):
        return []
    codes = list(node.get("exit_codes") or [])
    if "exit_code" in node:
        codes.append(node["exit_code"])
    return codes + [code for value in node.values() if isinstance(value, (dict, list)) for code in exit_codes(value)]


for path in sys.argv[2:]:
    with open(path, encoding="utf-8") as file:
        results = json.load(file)["results"]
    for result in results:
        bad = [code for code in exit_codes(result) if code not in allowed]
        if bad:
            failed = True
            codes = ", ".join(sorted({str(code) for code in bad}))
            print(f"error: {path}: {len(bad)} runs of `{result['command']}` exited {codes}", file=sys.stderr)
sys.exit(failed)
PY
}

# Fill the cache for a warm scenario. A run that did not complete leaves it cold, and the timings would say so nowhere.
prime() {
  local code=0
  "$@" >/dev/null 2>&1 || code=$?
  ((code <= 1)) || [[ "$allow_missing" == true && $code -eq 2 ]] || {
    echo "error: priming the cache with '$*' exited $code" >&2
    exit 1
  }
}

peak_rss() {
  local file="$1" label="$2"
  shift 2
  local log
  log="$(mktemp)"
  "${time_cmd[@]}" "$@" >/dev/null 2>"$log" || true
  echo "peak RSS [$label]: $(grep -E 'maximum resident set size|Maximum resident set size' "$log" | sed 's/^[[:space:]]*//')" |
    tee -a "$file"
  rm -f "$log"
}

run_binary() {
  local label="$1" poly="$2" dir="$out/$1"
  mkdir -p "$dir"
  rm -f "$dir"/*.json
  : >"$dir/rss.txt"
  echo "######## $label: $poly"
  check_coverage "$poly"

  echo "== startup"
  "${hf[@]}" --export-json "$dir/startup.json" "$poly --version" "$poly config show"
  peak_rss "$dir/rss.txt" startup "$poly" --version

  echo "== cold lint"
  "${hf[@]}" --export-json "$dir/cold-lint.json" "$poly lint --no-cache --workspace never $corpus"
  peak_rss "$dir/rss.txt" cold-lint "$poly" lint --no-cache --workspace never "$corpus"

  echo "== cold fmt"
  "${hf[@]}" --export-json "$dir/cold-fmt.json" "$poly fmt --no-cache $corpus"
  peak_rss "$dir/rss.txt" cold-fmt "$poly" fmt --no-cache "$corpus"

  echo "== warm lint"
  # Keep the grammars and components the coverage check loaded; only the results have to go.
  find "${cache_home:?}" -mindepth 1 -maxdepth 1 ! -name grammars ! -name components -exec rm -rf {} +
  prime "$poly" lint --workspace never "$corpus"
  "${hf[@]}" --export-json "$dir/warm-lint.json" "$poly lint --workspace never $corpus"
  peak_rss "$dir/rss.txt" warm-lint "$poly" lint --workspace never "$corpus"

  echo "== warm fmt"
  prime "$poly" fmt "$corpus"
  "${hf[@]}" --export-json "$dir/warm-fmt.json" "$poly fmt $corpus"
  peak_rss "$dir/rss.txt" warm-fmt "$poly" fmt "$corpus"

  # Same bytes, new mtime on every file: the stat fast path misses and the content digest decides.
  echo "== touched-but-identical lint"
  prime "$poly" lint --workspace never "$corpus"
  "${hf[@]}" --prepare "find $corpus -type f -not -path '*/.git/*' -exec touch {} +" \
    --export-json "$dir/touched-lint.json" "$poly lint --workspace never $corpus"

  if [[ -f "$corpus/poly.toml" ]] && grep -q '^\[hooks' "$corpus/poly.toml"; then
    echo "== pre-commit hooks"
    "${hf[@]}" --export-json "$dir/hooks.json" \
      "bash -c 'cd $corpus && POLY_TRUST=1 $poly hooks run pre-commit --all-files'"
  else
    echo "== pre-commit hooks: skipped, $corpus/poly.toml has no [hooks]"
  fi

  echo "== thread scaling"
  "${hf[@]}" --parameter-list jobs "$jobs_list" --export-json "$dir/threads.json" \
    "$poly lint --no-cache --workspace never -j {jobs} $corpus"
  peak_rss "$dir/rss.txt" "threads-$cpus" "$poly" lint --no-cache --workspace never -j "$cpus" "$corpus"

  check_exit_codes "$dir"/*.json
}

[[ -z "$old" ]] || run_binary old "$old"
run_binary new "$new"

summarize() {
  python3 -I - "$out" "${old:-}" "$new" "$corpus" <<'PY'
import json, math, pathlib, sys

out, old_bin, new_bin, corpus = pathlib.Path(sys.argv[1]), sys.argv[2], sys.argv[3], sys.argv[4]


def stats(r):
    """Wall-clock stats of one result: hyperfine 2 nests them under `summary`, 1.x keeps them flat."""
    wall = r.get("summary", {}).get("time_wall_clock", r)
    inst = r.get("summary", {}).get("instructions") or {}
    return {
        "mean": wall["mean"],
        "stddev": wall["stddev"],
        "min": wall["min"],
        "max": wall["max"],
        "instr": inst.get("mean"),
    }


def load(label, binary):
    rows = {}
    for path in sorted((out / label).glob("*.json")):
        for r in json.loads(path.read_text())["results"]:
            name = r["command"].replace(binary, "poly").replace(corpus, "<corpus>")
            if r.get("parameters"):
                jobs = r["parameters"]["jobs"]
                name = "threads -j " + str(jobs["value"] if isinstance(jobs, dict) else jobs)
            rows[f"{path.stem}: {name}"] = stats(r)
    return rows


def cell(r):
    return f"{r['mean'] * 1000:.1f} ± {r['stddev'] * 1000:.1f} ms"


def instr_delta(o, n):
    if o["instr"] and n["instr"]:
        return f"{(n['instr'] - o['instr']) / o['instr'] * 100:+.1f}%"
    return "n/a"


new = load("new", new_bin)
lines = []
if old_bin:
    old = load("old", old_bin)
    lines += [
        "| scenario | old (mean ± σ) | new (mean ± σ) | wall delta | | instructions delta |",
        "|---|---|---|---|---|---|",
    ]
    for key in new:
        if key not in old:
            continue
        o, n = old[key], new[key]
        delta = (n["mean"] - o["mean"]) / o["mean"] * 100
        noise = math.hypot(o["stddev"], n["stddev"])
        mark = "within noise" if abs(n["mean"] - o["mean"]) < noise else ("faster" if delta < 0 else "slower")
        lines.append(f"| {key} | {cell(o)} | {cell(n)} | {delta:+.1f}% | {mark} | {instr_delta(o, n)} |")
else:
    lines += ["| scenario | mean ± σ | min | max |", "|---|---|---|---|"]
    for key, n in new.items():
        lines.append(f"| {key} | {cell(n)} | {n['min'] * 1000:.1f} ms | {n['max'] * 1000:.1f} ms |")
text = "\n".join(lines) + "\n"
(out / "summary.md").write_text(text)
print(text)
PY
}
summarize
echo "JSON exports and summary.md written to $out"
