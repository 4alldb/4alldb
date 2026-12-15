#!/usr/bin/env bash
# @id TEST-PERF-size-001 @fr NFR-01
# NFR-01: one server executable under 150 MB (ADR-0031), embedding table included, no runtime dependency
# beyond the operating system (only libc/libm/libgcc_s from the system).
set -euo pipefail
cd "$(dirname "$0")/.."
cargo build -q --release -p fouralldb-server -p fouralldb-cli
size=$(stat -c %s target/release/4alldbd)
echo "4alldbd: $size bytes; 4alldb: $(stat -c %s target/release/4alldb) bytes"
[ "$size" -lt $((150 * 1024 * 1024)) ] || { echo "release: too large"; exit 1; }
libs=$(ldd target/release/4alldbd | awk '{print $1}' | grep -vE '^(linux-vdso|/lib64/ld-linux|libc\.so|libm\.so|libgcc_s\.so)' || true)
[ -z "$libs" ] || { echo "release: unexpected shared libraries: $libs"; exit 1; }
echo "release: ok"
