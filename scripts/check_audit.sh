#!/usr/bin/env bash
# @id TEST-SEC-audit-012 @fr NFR-10
# Supply chain: no known vulnerability in Cargo.lock (cargo-audit). "Unmaintained" notices are
# reported but do not fail: chrono (via lopdf) and paste (via lofty) as of 2026-12-09.
set -euo pipefail
cd "$(dirname "$0")/.."
. scripts/i18n.sh
cargo audit --deny yanked
msg audit.ok
