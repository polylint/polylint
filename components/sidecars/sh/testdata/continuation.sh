#!/usr/bin/env bash
# An escaped newline inside a quoted default value: shfmt 3.14.x re-indented it on every
# pass, so formatting was not idempotent. The token stream must come back unchanged.
WORDS="${WORDS:-\
alpha \
beta \
}"
export WORDS
