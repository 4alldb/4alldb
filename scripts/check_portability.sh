#!/usr/bin/env bash
# @id TEST-PERF-port-020 @fr NFR-08
# NFR-08: Linux x86_64 and aarch64 must build. Needs the aarch64 target and a C cross compiler
# (zstd and ring compile C code). Prints what is missing instead of failing silently.
set -uo pipefail
cd "$(dirname "$0")/.."
. scripts/i18n.sh
rustup target list --installed | grep -q aarch64-unknown-linux-gnu || rustup target add aarch64-unknown-linux-gnu
if ! command -v aarch64-linux-gnu-gcc >/dev/null; then
  msg portability.missing_cc
  exit 2
fi
CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc cargo check --workspace --target aarch64-unknown-linux-gnu && msg portability.ok
