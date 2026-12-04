#!/usr/bin/env bash
#MISE description="Gate: the SDK and its tower adapter pass their tests and clippy in both reduced build shapes"
# `polylint-sdk` documents three shapes (ADR 0110): `all-engines` (the default), no engine family at
# all, and `core`, the released binary's linked set. `cargo test -p polylint-sdk` exercises only the
# default, and a reduced build is where an engine-conditional item nothing calls becomes dead code,
# so both reduced shapes run their tests and clippy here. `polylint-service` (ADR 0112) mirrors the
# SDK's feature set; its engine-driving integration tests are gated on `all-engines`, so its
# shape-independent tests are what these runs exercise.
set -euo pipefail
shopt -s inherit_errexit

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$root"

cargo test -p polylint-sdk --no-default-features
cargo clippy -p polylint-sdk --no-default-features --all-targets -- -D warnings
cargo test -p polylint-sdk --no-default-features --features core
cargo clippy -p polylint-sdk --no-default-features --features core --all-targets -- -D warnings

cargo test -p polylint-service --no-default-features
cargo clippy -p polylint-service --no-default-features --all-targets -- -D warnings
cargo test -p polylint-service --no-default-features --features core
cargo clippy -p polylint-service --no-default-features --features core --all-targets -- -D warnings

echo "check:sdk-shapes: both reduced shapes pass their tests and clippy"
