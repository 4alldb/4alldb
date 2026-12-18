#!/bin/sh
# Script i18n (en-US / pt-BR). Source after changing to the repository root.
# Language priority: FOURALLDB_LANG, LC_ALL, LC_MESSAGES, LANG; fallback en-US.
# Usage: msg <key> [printf-args...]

FOURALLDB_I18N_DIR="${FOURALLDB_I18N_DIR:-scripts/i18n}"

fouralldb_script_lang() {
  case "${FOURALLDB_LANG:-${LC_ALL:-${LC_MESSAGES:-${LANG:-}}}}" in
    pt*|PT*) printf '%s\n' "pt-BR" ;;
    *) printf '%s\n' "en-US" ;;
  esac
}

FOURALLDB_SCRIPT_LANG=$(fouralldb_script_lang)

msg() {
  _fouralldb_key=$1
  shift
  _fouralldb_fmt=$(awk -F '\t' -v k="$_fouralldb_key" '$1 == k { print $2; exit }' \
    "$FOURALLDB_I18N_DIR/$FOURALLDB_SCRIPT_LANG.tsv" 2>/dev/null || true)
  if [ -z "$_fouralldb_fmt" ]; then
    _fouralldb_fmt=$(awk -F '\t' -v k="$_fouralldb_key" '$1 == k { print $2; exit }' \
      "$FOURALLDB_I18N_DIR/en-US.tsv" 2>/dev/null || true)
  fi
  [ -n "$_fouralldb_fmt" ] || _fouralldb_fmt="[$_fouralldb_key]"
  # shellcheck disable=SC2059
  printf "$_fouralldb_fmt\n" "$@"
}
