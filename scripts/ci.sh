#!/usr/bin/env bash
# Local CI (TDD plan §8): fmt, clippy, tests, traceability, maintenance and secret checks.
set -euo pipefail
cd "$(dirname "$0")/.."
. scripts/i18n.sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
# Tier-1 E2E measures startup time and drives a crash test: run it alone, one test at a time.
cargo test --workspace --exclude fouralldb-cli
cargo test -p fouralldb-cli -- --test-threads=1
scripts/check_maintenance.sh
scripts/check_secrets.sh
scripts/check_spdx.sh
scripts/check_i18n.sh
scripts/trace_check.sh
python3 -I scripts/check_links.py
msg ci.ok
