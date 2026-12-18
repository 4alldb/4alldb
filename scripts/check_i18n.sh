#!/usr/bin/env bash
# Checks en-US/pt-BR script catalogs, language resolution and script i18n wiring.
set -euo pipefail
cd "$(dirname "$0")/.."
. scripts/i18n.sh

en=scripts/i18n/en-US.tsv
pt=scripts/i18n/pt-BR.tsv
[ -f "$en" ] && [ -f "$pt" ] || { msg i18n.catalogs_missing; exit 1; }
keys_en=$(grep -v '^#' "$en" | grep -v '^$' | cut -f1 | sort)
keys_pt=$(grep -v '^#' "$pt" | grep -v '^$' | cut -f1 | sort)
[ "$keys_en" = "$keys_pt" ] || { msg i18n.catalogs_differ; diff <(printf '%s\n' "$keys_en") <(printf '%s\n' "$keys_pt"); exit 1; }
miss=$(grep -v '^#' "$en" "$pt" | grep -v '^$' | awk -F '\t' 'NF < 2 || $2 == "" {print}' || true)
[ -z "$miss" ] || { msg i18n.empty_message; echo "$miss"; exit 1; }

check_lang() { # label, expected, raw...
  local label=$1 expected=$2; shift 2
  local got
  got=$("$@" 2>&1) || true
  [ "$got" = "$expected" ] || { msg i18n.failed "$label" "$got"; exit 1; }
}
check_lang "shell pt-BR" "auditoria: ok" env FOURALLDB_LANG=pt-BR bash -c '. scripts/i18n.sh; msg audit.ok'
check_lang "shell en-US" "audit: ok" env FOURALLDB_LANG=en-US bash -c '. scripts/i18n.sh; msg audit.ok'
check_lang "shell fallback" "audit: ok" env FOURALLDB_LANG=fr-FR bash -c '. scripts/i18n.sh; msg audit.ok'
check_lang "locale pt_BR" "auditoria: ok" env LANG=pt_BR.UTF-8 bash -c '. scripts/i18n.sh; msg audit.ok'
check_lang "language override" "audit: ok" env FOURALLDB_LANG=en-US LANG=pt_BR.UTF-8 bash -c '. scripts/i18n.sh; msg audit.ok'

if [ -f scripts/i18n.py ] && [ -f scripts/check_links.py ]; then
  py_pt=$(FOURALLDB_LANG=pt-BR python3 -I -c 'import sys; sys.path.insert(0, "scripts"); from i18n import t; print(t("audit.ok"))')
  py_en=$(FOURALLDB_LANG=en-US python3 -I -c 'import sys; sys.path.insert(0, "scripts"); from i18n import t; print(t("audit.ok"))')
  [ "$py_pt" = "auditoria: ok" ] || { msg i18n.failed "python pt-BR" "$py_pt"; exit 1; }
  [ "$py_en" = "audit: ok" ] || { msg i18n.failed "python en-US" "$py_en"; exit 1; }
  links_pt=$(FOURALLDB_LANG=pt-BR python3 -I scripts/check_links.py)
  links_en=$(FOURALLDB_LANG=en-US python3 -I scripts/check_links.py)
  case "$links_pt" in *"links: ok ("*" arquivos)"*) ;; *) msg i18n.failed "check_links.py pt-BR" "$links_pt"; exit 1;; esac
  case "$links_en" in *"links: ok ("*" files)"*) ;; *) msg i18n.failed "check_links.py en-US" "$links_en"; exit 1;; esac
fi

if [ -x scripts/check_maintenance.sh ]; then
  maint_pt=$(FOURALLDB_LANG=pt-BR scripts/check_maintenance.sh)
  maint_en=$(FOURALLDB_LANG=en-US scripts/check_maintenance.sh)
  [ "$maint_pt" = "manutenção: ok" ] || { msg i18n.failed "check_maintenance pt-BR" "$maint_pt"; exit 1; }
  [ "$maint_en" = "maintenance: ok" ] || { msg i18n.failed "check_maintenance en-US" "$maint_en"; exit 1; }
fi

if [ -f deploy/install.sh ]; then
  sh -n deploy/install.sh
  grep -q 'only Linux is supported' deploy/install.sh
  grep -q 'somente Linux é suportado' deploy/install.sh
fi
if [ -f scripts/release.sh ]; then
  bash -n scripts/release.sh
fi
msg i18n.ok
