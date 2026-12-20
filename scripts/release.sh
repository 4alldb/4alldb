#!/bin/sh
# Build release artifacts for 4allDB (x86_64 and aarch64, glibc >= 2.31).
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
FOURALLDB_I18N_DIR="$ROOT/scripts/i18n"
. "$ROOT/scripts/i18n.sh"
VERSION="${1:-0.6.3}"
OUT="${2:-releases/$VERSION}"
mkdir -p "$OUT"
for target in x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu; do
  if command -v cargo-zigbuild >/dev/null 2>&1; then
    cargo zigbuild --release --target "$target" -p 4alldbd -p 4alldb
  else
    cargo build --release --target "$target" -p 4alldbd -p 4alldb
  fi
  platform=$(printf '%s' "$target" | cut -d- -f1)
  tar -czf "$OUT/4alldb-$VERSION-$platform.tar.gz" \
    -C "target/$target/release" 4alldbd 4alldb
done
(cd "$OUT" && sha256sum *.tar.gz > SHA256SUMS)
if command -v minisign >/dev/null 2>&1; then
  minisign -S -m "$OUT/SHA256SUMS" -s "${MINISIGN_KEY:-$HOME/.minisign/4alldb.key}"
fi
cat > "$OUT/manifest.json" <<EOF
{"version":"$VERSION","artifacts":$(cd "$OUT" && ls *.tar.gz | jq -R -s 'split("\n")[:-1]'),"sha256":"SHA256SUMS"}
EOF
msg release.done "$VERSION" "$OUT"
