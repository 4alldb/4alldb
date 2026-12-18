#!/usr/bin/env bash
# @id TEST-SEC-secrets-013 @fr NFR-10
# No hardcoded secrets in tracked files (AGENTS.md §9). Test fixtures use obviously fake values.
# The object_store option NAME `aws_secret_access_key` (ADR-0021) is plumbing, not a secret: only a
# long literal value assigned to it counts.
set -uo pipefail
cd "$(dirname "$0")/.."
. scripts/i18n.sh
PATTERN='(BEGIN (RSA |EC )?PRIVATE KEY|aws_secret_access_key["[:space:]]*[=:]["[:space:]]*[A-Za-z0-9/+]{20,}|AKIA[0-9A-Z]{16}|ghp_[0-9A-Za-z]{30,}|xox[bp]-[0-9A-Za-z-]+|4adb_[0-9A-Z]{26}_[0-9a-f]{48})'
hits=""
while read -r f; do
  [ -f "$f" ] || continue
  case "$f" in docs/*|fuzz/*|*.md|crates/fouralldb-core/assets/*|scripts/check_secrets.sh) continue ;; esac
  h=$(grep -nIE "$PATTERN" "$f" || true)
  [ -n "$h" ] && hits="$hits$f: $h"$'\n'
done < <(git ls-files)
if [ -n "$hits" ]; then printf '%s' "$hits"; msg secrets.found; exit 1; fi
msg secrets.ok
