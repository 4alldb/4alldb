#!/bin/sh
# 4allDB — one-command installer. Usage: curl -fsSL https://4alldb.com/install.sh | sh
# Script i18n: en-US / pt-BR; FOURALLDB_LANG > LC_ALL > LC_MESSAGES > LANG; fallback en-US.
set -eu
I18N_RAW="${FOURALLDB_LANG:-${LC_ALL:-${LC_MESSAGES:-${LANG:-}}}}"
case "$I18N_RAW" in
  pt*|PT*) FOURALLDB_SCRIPT_LANG=pt-BR ;;
  *) FOURALLDB_SCRIPT_LANG=en-US ;;
esac
say() {
  _key=$1
  shift
  case "$FOURALLDB_SCRIPT_LANG:$_key" in
    en-US:linux_only) _fmt='4allDB: only Linux is supported' ;;
    pt-BR:linux_only) _fmt='4allDB: somente Linux é suportado' ;;
    en-US:unsupported_arch) _fmt='4allDB: architecture %s is not supported' ;;
    pt-BR:unsupported_arch) _fmt='4allDB: arquitetura %s não suportada' ;;
    en-US:installed) _fmt='4allDB installed. Initial password: sudo cat /etc/4alldb/4alldbd.env' ;;
    pt-BR:installed) _fmt='4allDB instalado. Senha inicial: sudo cat /etc/4alldb/4alldbd.env' ;;
    en-US:next_steps) _fmt='Next steps: %s/docs/start' ;;
    pt-BR:next_steps) _fmt='Próximos passos: %s/docs/start' ;;
    *) _fmt="[$_key]" ;;
  esac
  # shellcheck disable=SC2059
  printf "$_fmt\n" "$@"
}
err() { say "$@" >&2; }
BASE="${FOURALLDB_INSTALL_BASE:-https://4alldb.com}"
VERSION="${FOURALLDB_INSTALL_VERSION:-0.4.3}"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
case "$(uname -s)" in Linux) ;; *) err linux_only; exit 1 ;; esac
case "$(uname -m)" in x86_64|aarch64|arm64) ;; *) err unsupported_arch "$(uname -m)"; exit 1 ;; esac
if [ "$(id -u)" -ne 0 ]; then exec sudo "$0" "$@"; fi
curl -fsSL "$BASE/download/$(uname -m)/$VERSION/tar.gz" -o "$TMP/4alldb.tar.gz"
curl -fsSL "$BASE/download/$(uname -m)/$VERSION/sha256" -o "$TMP/SHA256SUMS"
(cd "$TMP" && sha256sum -c SHA256SUMS)
tar -xzf "$TMP/4alldb.tar.gz" -C "$TMP"
install -m 0755 "$TMP/4alldbd" /usr/local/bin/4alldbd
install -m 0755 "$TMP/4alldb" /usr/local/bin/4alldb
id 4alldb >/dev/null 2>&1 || useradd --system --home /var/lib/4alldb --shell /usr/sbin/nologin 4alldb
install -d -o 4alldb -g 4alldb -m 0750 /var/lib/4alldb /etc/4alldb
[ -f /etc/4alldb.conf ] || install -m 0644 "$TMP/4alldb.conf" /etc/4alldb.conf
[ -f /etc/4alldb/4alldbd.env ] || { umask 077; install -m 0600 "$TMP/4alldbd.env" /etc/4alldb/4alldbd.env; }
install -m 0644 "$TMP/4alldbd.service" /etc/systemd/system/4alldbd.service
systemctl daemon-reload
systemctl enable --now 4alldbd
systemctl is-active 4alldbd
4alldb -c "SHOW COLLECTIONS" >/dev/null
say installed
say next_steps "$BASE"
