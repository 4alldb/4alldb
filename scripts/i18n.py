#!/usr/bin/env python3
"""Script i18n (en-US / pt-BR) shared by repository Python tools."""
import os
import pathlib
from functools import lru_cache

_DIR = pathlib.Path(__file__).resolve().parent / "i18n"


def script_lang():
    """Resolve FOURALLDB_LANG > LC_ALL > LC_MESSAGES > LANG; fallback en-US."""
    raw = (
        os.environ.get("FOURALLDB_LANG")
        or os.environ.get("LC_ALL")
        or os.environ.get("LC_MESSAGES")
        or os.environ.get("LANG")
        or ""
    )
    return "pt-BR" if raw.lower().startswith("pt") else "en-US"


@lru_cache(maxsize=None)
def _catalog(lang):
    values = {}
    try:
        lines = (_DIR / f"{lang}.tsv").read_text(encoding="utf-8").splitlines()
    except OSError:
        return values
    for line in lines:
        if not line or line.startswith("#"):
            continue
        key, sep, value = line.partition("\t")
        if sep and value:
            values[key] = value
    return values


def t(key, *args):
    """Translate key, falling back to en-US and then to the bracketed key."""
    lang = script_lang()
    text = _catalog(lang).get(key) or _catalog("en-US").get(key) or f"[{key}]"
    if args:
        return text % args
    return text
