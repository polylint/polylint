#!/usr/bin/env bash
#MISE description="Run cargo-semver-checks on polylint-sdk against a published baseline (SDK_SEMVER_BASELINE=<version>)"
# The facade's surface is only comparable against a published version, and `polylint-sdk` is
# `publish = false` until its dependency chain is publishable (ADR 0110). Refusing to report a
# pass without a baseline is deliberate: a check that compared nothing must not look green.
set -euo pipefail

baseline="${SDK_SEMVER_BASELINE:-}"
if [ -z "$baseline" ]; then
  cat >&2 <<'EOF'
check:semver-sdk: no baseline to compare against.

  polylint-sdk is not published yet (ADR 0110), so cargo-semver-checks has nothing to diff the
  current surface against. Once a release is on crates.io, run:

      SDK_SEMVER_BASELINE=<version> mise run check:semver-sdk

  and add it to CI then, not before.
EOF
  exit 2
fi

command -v cargo-semver-checks >/dev/null 2>&1 || {
  echo "check:semver-sdk: cargo-semver-checks is not on PATH and is not pinned in mise.toml;" >&2
  echo "  install it (cargo install cargo-semver-checks) before running this check" >&2
  exit 2
}

exec cargo semver-checks check-release -p polylint-sdk --baseline-version "$baseline"
