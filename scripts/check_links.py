#!/usr/bin/env python3
"""Checks that relative Markdown links in the docs point to existing files."""
import pathlib, re, sys
sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from i18n import t as tr

root = pathlib.Path(__file__).resolve().parent.parent
files = [root / "README.md", root / "README.pt-BR.md"] + list((root / "docs").rglob("*.md"))
bad = []
for f in files:
    for target in re.findall(r"\]\(([^)#\s]+)(?:#[^)]*)?\)", f.read_text(errors="ignore")):
        if re.match(r"^[a-z]+:", target):
            continue
        if not (f.parent / target).resolve().exists():
            bad.append(f"{f.relative_to(root)} -> {target}")
print("\n".join(bad) if bad else tr("links.ok", len(files)))
sys.exit(1 if bad else 0)
