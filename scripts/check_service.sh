#!/usr/bin/env bash
# @id TEST-E2E-T1-svc-009 @fr OR-02 @fr OR-03 @type E2E-T1
# Checks the installed systemd service: active, smoke through the installed client, data kept
# across a restart, clean stop with SIGTERM. Run as root after scripts/install.sh.
set -euo pipefail
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
FOURALLDB_I18N_DIR="$ROOT/scripts/i18n"
. "$ROOT/scripts/i18n.sh"
[ "$(id -u)" -eq 0 ] || { msg service.run_as_root; exit 1; }
PW=$(sed -n 's/^FOURALLDB_ADMIN_PASSWORD=//p' /etc/4alldb/4alldbd.env)
export FOURALLDB_PASSWORD="$PW"
c() { /usr/local/bin/4alldb --user admin "$@"; }
for _ in $(seq 50); do systemctl is-active -q 4alldbd && ss -ltn | grep -q '127.0.0.1:16180' && break; sleep 0.2; done
systemctl is-active -q 4alldbd || { msg service.not_active; exit 1; }
ss -ltn | grep -q '127.0.0.1:16180' || { msg service.not_listening; exit 1; }
COLL="svc_check_$$"
c -c "CREATE COLLECTION $COLL" > /dev/null
WORK=$(mktemp -d); trap 'rm -rf "$WORK"' EXIT
head -c 300000 /dev/urandom > "$WORK/f.bin"; chmod 644 "$WORK/f.bin"; chmod 755 "$WORK"
ID=$(c --json -c "INSERT INTO $COLL DOC {\"t\": \"service\"} NOTE 'service smoke check' GRAPH 'SET self:Check' BINARY STREAM '$WORK/f.bin'" | sed -n 's/.*"ids":\["\([0-9A-Z]*\)".*/\1/p')
[ -n "$ID" ] || { msg service.insert_failed; exit 1; }
c --json -c "FIND IN $COLL WHERE NOTE NEAR 'smoke check' RETURN DOC.t" | grep -q '"DOC.t":"service"'
c -c "FETCH BINARY FROM $COLL ID '$ID' TO '$WORK/back.bin'" > /dev/null
cmp -s "$WORK/f.bin" "$WORK/back.bin" || { msg service.binary_differs; exit 1; }
systemctl restart 4alldbd
for _ in $(seq 50); do c -c "STATS" > /dev/null 2>&1 && break; sleep 0.2; done
c --json -c "GET FROM $COLL ID '$ID'" | grep -q '"returned":1' || { msg service.record_lost; exit 1; }
c -c "DROP COLLECTION $COLL" > /dev/null
SINCE=$(date '+%Y-%m-%d %H:%M:%S')
systemctl stop 4alldbd
journalctl -u 4alldbd --since "$SINCE" --no-pager | grep -q "4alldbd stopped" || { msg service.no_clean_stop; exit 1; }
systemctl show 4alldbd -p ExecMainStatus | grep -q 'ExecMainStatus=0' || { msg service.sigterm_status; exit 1; }
systemctl start 4alldbd
for _ in $(seq 50); do systemctl is-active -q 4alldbd && ss -ltn | grep -q "127.0.0.1:16180" && break; sleep 0.2; done
msg service.ok
