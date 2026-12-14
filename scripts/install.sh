#!/usr/bin/env bash
# Installs 4alldbd/4alldb and the systemd service (vision §12 Transition). Run as root.
#   sudo scripts/install.sh            build release, install, enable and start
#   sudo scripts/install.sh --no-start install only
set -euo pipefail
cd "$(dirname "$0")/.."
[ "$(id -u)" -eq 0 ] || { echo "run as root (sudo)"; exit 1; }
START=1; [ "${1:-}" = "--no-start" ] && START=0
BUILD_USER=${SUDO_USER:-root}
# Build as the invoking user, with that user's login environment (cargo is usually in ~/.cargo/bin).
if [ "$BUILD_USER" = root ]; then
  PATH="$PATH:/root/.cargo/bin" cargo build --release -p fouralldb-server -p fouralldb-cli
else
  sudo -u "$BUILD_USER" -H bash -lc 'cd "$0" && cargo build --release -p fouralldb-server -p fouralldb-cli' "$PWD"
fi
install -m 0755 target/release/4alldbd target/release/4alldb /usr/local/bin/
install -d -m 0755 /etc/4alldb /usr/local/share/doc/4alldb
# Configuration lives in /etc/4alldb.conf (ADR-0021); an older /etc/4alldb/4alldbd.toml is kept as its start.
if [ ! -f /etc/4alldb.conf ]; then
  if [ -f /etc/4alldb/4alldbd.toml ]; then install -m 0644 /etc/4alldb/4alldbd.toml /etc/4alldb.conf
  else install -m 0644 deploy/4alldb.conf /etc/4alldb.conf; fi
fi
cp -r README.md README.pt-BR.md docs/guide docs/spec /usr/local/share/doc/4alldb/ 2>/dev/null || true
id 4alldb >/dev/null 2>&1 || useradd --system --home /var/lib/4alldb --shell /usr/sbin/nologin 4alldb
install -d -o 4alldb -g 4alldb -m 0750 /var/lib/4alldb
if [ ! -f /etc/4alldb/4alldbd.env ]; then
  PW=$(head -c 24 /dev/urandom | base64 | tr -d '/+=' | head -c 24)
  printf 'FOURALLDB_ADMIN_USER=admin\nFOURALLDB_ADMIN_PASSWORD=%s\n' "$PW" > /etc/4alldb/4alldbd.env
  chmod 0600 /etc/4alldb/4alldbd.env
  echo "First administrator: admin / password in /etc/4alldb/4alldbd.env (root only)."
fi
install -m 0644 deploy/4alldbd.service /etc/systemd/system/4alldbd.service
systemctl daemon-reload
if [ "$START" -eq 1 ]; then systemctl enable 4alldbd; systemctl restart 4alldbd; systemctl --no-pager status 4alldbd | head -5; fi
echo "installed: /usr/local/bin/4alldbd /usr/local/bin/4alldb"
