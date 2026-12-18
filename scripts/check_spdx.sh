#!/usr/bin/env bash
# Every Rust source carries the project license id on its first line (ADR-0025).
set -euo pipefail
cd "$(dirname "$0")/.."
. scripts/i18n.sh
missing=$(git ls-files -co --exclude-standard '*.rs' | while read -r f; do
  head -1 "$f" | grep -qx '// SPDX-License-Identifier: AGPL-3.0-only' || echo "$f"
done)
[ -z "$missing" ] || { msg spdx.missing; echo "$missing"; exit 1; }
