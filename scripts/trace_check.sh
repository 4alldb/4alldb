#!/usr/bin/env bash
# Fails when a requirement or battery test ID has no Rust test marker (ADR-0004).
set -euo pipefail
cd "$(dirname "$0")/.."
# Requirements are maintainer-only and absent from public clones.
[ -f docs/up/02-requirements.md ] || { echo "trace_check: SKIPPED (docs/up absent)"; exit 0; }
markers=$( { grep -rhoE "@(id|fr) [A-Za-z0-9.-]+" --include="*.rs" --include="*.sh" crates fuzz scripts 2>/dev/null | awk '{print $2}'; grep -hoE "^\| (N?FR|OR|TEST)-[A-Za-z0-9.-]+ \|" docs/up/10-tests/EXEMPTIONS.md | awk '{print $2}'; } | sort -u || true)
missing=0
for id in $(grep -oE '\b(N?FR|OR)-[0-9]{2}\b' docs/up/02-requirements.md | sort -u) \
          $(grep -hoE '^\| (TEST-[A-Za-z0-9-]+)' docs/up/10-tests/*.md | awk '{print $2}' | sort -u); do
  grep -qx -- "$id" <<<"$markers" || { echo "missing: $id"; missing=$((missing+1)); }
done
echo "trace_check: $missing missing"
[ "$missing" -eq 0 ]
