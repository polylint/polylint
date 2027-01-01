#!/usr/bin/env bash
#MISE description="Write crates/poly-grammar/grammar-digests.json from the published tree-sitter-language-pack manifest of the locked version"
# The release digests poly verifies downloaded grammar bundles against (ADR 0098). Run it when
# tree-sitter-language-pack is upgraded; the test `embedded_lock_matches_the_locked_pack` fails until you do.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
# Cargo.lock can hold more than one copy (a dependency may pull another release); poly-grammar uses the
# workspace requirement, which is the highest version resolved in the lock.
version="$(awk '/^name = "tree-sitter-language-pack"$/ { getline; gsub(/[^0-9.]/, "", $3); print $3 }' "${root}/Cargo.lock" | sort -V | tail -1)"
if [[ -z "$version" ]]; then
  echo "grammars:digests: tree-sitter-language-pack is not in Cargo.lock" >&2
  exit 1
fi

base="${GRAMMAR_PACK_RELEASES:-https://github.com/xberg-io/tree-sitter-language-pack/releases/download}"
manifest="$(mktemp)"
trap 'rm -f "$manifest"' EXIT
curl --fail --silent --show-error --location "${base}/v${version}/parsers.json" --output "$manifest"

jq --arg version "$version" '
  if .version != $version then error("manifest is for \(.version), not \($version)") else . end
  | { schema_version: 1,
      pack_version: .version,
      platforms: (.platforms | map_values({ sha256, size })) }
' "$manifest" >"${root}/crates/poly-grammar/grammar-digests.json"
echo "grammars:digests: wrote digests for tree-sitter-language-pack ${version}"
