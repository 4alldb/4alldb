#!/usr/bin/env bash
# @id TEST-PERF-maint-021 @fr NFR-09
# NFR-09: fmt + clippy -D warnings are in ci.sh; here: docs on public items and no unsafe code.
set -euo pipefail
cd "$(dirname "$0")/.."
fail=0
# unsafe is denied workspace-wide (Cargo.toml [workspace.lints]); any use must carry a SAFETY comment.
if grep -rn "unsafe " --include=*.rs crates | grep -v "SAFETY:" | grep -v "unsafe_code" ; then echo "unsafe without SAFETY comment"; fail=1; fi
# missing_docs is a workspace lint; clippy -D warnings turns it into an error.
grep -q 'missing_docs = "warn"' Cargo.toml || { echo "missing_docs lint not enabled"; fail=1; }
grep -q 'unsafe_code = "deny"' Cargo.toml || { echo "unsafe_code lint not enabled"; fail=1; }
[ "$fail" -eq 0 ] && echo "maintenance: ok"
exit $fail
