#!/usr/bin/env python3
"""Extracts Mermaid blocks from the UP artifacts and renders them to SVG with mermaid-cli (mmdc)."""
import pathlib, re, subprocess, sys, json, tempfile
root = pathlib.Path(__file__).resolve().parent.parent
up = root / "docs/up"
out = up / "16-documentation/diagrams"
out.mkdir(parents=True, exist_ok=True)
sources = [up / "02-use-case-list.md", up / "05-conceptual-model.md", up / "07-dcp.md", up / "08-interface-design.md"]
sources += sorted((up / "04-dss").glob("*.md")) + sorted((up / "07-design-sequences").glob("*.md"))
tmp = pathlib.Path(tempfile.mkdtemp())
(tmp / "pp.json").write_text(json.dumps({"executablePath": "/usr/bin/google-chrome", "headless": "new", "args": ["--no-sandbox", "--disable-gpu", "--disable-dev-shm-usage"]}))
ok, failed = [], []
for src in sources:
    blocks = re.findall(r"```mermaid\n(.*?)```", src.read_text(), re.S)
    for i, b in enumerate(blocks):
        name = src.stem.lower() + (f"-{i + 1}" if len(blocks) > 1 else "")
        mmd = tmp / f"{name}.mmd"
        mmd.write_text(b)
        r = subprocess.run(["npx", "-y", "@mermaid-js/mermaid-cli", "-p", str(tmp / "pp.json"), "-t", "neutral", "-b", "transparent", "-i", str(mmd), "-o", str(out / f"{name}.svg")], capture_output=True, text=True, timeout=180)
        (ok if r.returncode == 0 and (out / f"{name}.svg").exists() else failed).append((name, src.relative_to(root), r.stderr.strip().splitlines()[-1:] if r.returncode else []))
for n, s, _ in ok:
    print(f"rendered {n}.svg <- {s}")
for n, s, e in failed:
    print(f"FAILED {n} <- {s}: {e}")
sys.exit(1 if failed else 0)
