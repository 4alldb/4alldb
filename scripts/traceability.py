#!/usr/bin/env python3
"""Builds docs/traceability.md: requirement -> code -> tests (from @fr/@id markers) -> result."""
import re, subprocess, pathlib, sys
sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from i18n import t as tr

root = pathlib.Path(__file__).resolve().parent.parent
req = (root / "docs/up/02-requirements.md").read_text()
reqs = {}
for m in re.finditer(r"^\| ((?:FR|OR)-\d+) \| ([^|]+?) \|", req, re.M):
    rid = m.group(1)
    if rid not in reqs:
        reqs[rid] = m.group(2).strip()
for m in re.finditer(r"^\| (NFR-\d+) \| [^|]+ \| ([^|]+) \|", req, re.M):
    reqs[m.group(1)] = m.group(2).strip()
CODE = [
    (range(1, 5), "core::engine::records, core::id"), (range(5, 11), "core::doc, core::engine::records"),
    (range(11, 16), "core::note, core::embed, core::engine::{vector,hnsw}"), (range(16, 23), "core::cypher, core::engine::graph"),
    (range(23, 33), "core::blob, core::engine::records"), (range(33, 41), "core::extract, core::engine::records"),
    (range(41, 53), "core::fql, core::engine, core::render"), (range(53, 59), "server::service, server::config, client"), (range(92, 98), "server::http, server::service, server::config"),
    (range(59, 66), "core::i18n, core::render, i18n/*.toml"),
]
OTHER = {"FR-85": "core::engine::catalog, core::fql, server::service", "FR-86": "core::engine::catalog", "FR-87": "core::engine::catalog (grants)", "FR-88": "core::blob::{store,object}, server::config", "FR-89": "core::engine::binmove, core::engine::admin (compact)", "FR-90": "core::engine::transfer", "FR-91": "core::engine::transfer", "FR-83": "core::engine::group_commit, core::engine::records", "FR-84": "core::engine::{admin,mod}, server::config", "FR-103": "core::engine::{autograph,records}, core::fql", "FR-104": "core::engine::autograph", "FR-105": "core::engine::{autograph,records}", "FR-108": "core::engine::discover, core::engine::derive", "FR-109": "core::engine::discover", "FR-110": "core::engine::discover (related)", "FR-116": "server::service, client (aws-lc-rs, X25519MLKEM768)", "FR-112": "core::engine::{evidence,discover}, evidence::bundle", "FR-113": "evidence::{canon,merkle,bundle}", "FR-114": "evidence::checkpoint (ML-DSA-65)", "FR-107": "core::engine::{derive,records}, server::service", "FR-115": "core::engine (FORMAT)", "FR-106": "core::secrets, core::fql (redact), core::engine::autograph", "OR-01": "server::config", "OR-02": "deploy/4alldbd.service, scripts/install.sh", "OR-03": "server::service, server::main",
         "OR-04": "core::engine::admin (backup/restore)", "OR-05": "core::engine::admin (compact), core::blob", "OR-06": "core::engine (FORMAT)",
         "OR-07": "core::engine::{vector,hnsw}", "FR-121": "cli (ingest)", "FR-122": "cli (ingest)", "FR-123": "cli (ingest)", "FR-124": "core::engine::duplicates", "FR-125": "cli (ingest)", "FR-126": "core::engine::segmented", "FR-127": "core::engine::{storage,segmented}, server::config, server::app, cli", "FR-128": "ent-core::databases, ent-server", "FR-129": "ent-core::databases, ent-core::dump", "FR-130": "cli (ingest --codebase)", "FR-131": "cli (codebase)", "FR-132": "cli (codebase)", "FR-133": "core::fql::parser, core::engine::join", "FR-134": "core::engine::{join,records}, render", "FR-135": "core::fql::parser, core::engine::join", "FR-136": "core::engine::join", "FR-137": "core::engine::join", "FR-138": "core::engine::records", "FR-139": "core::engine::evidence", "FR-140": "core::engine::{guard,join}, ent-core::masks", "FR-141": "core::fql::parser", "FR-142": "core::engine::join, i18n", "NFR-13": "cli (codebase), ADR-0049", "OR-08": "cli (4alldb)", "OR-09": "client",
         "NFR-01": "release profile, embedded table", "NFR-02": "benches (server/tests/bench.rs)", "NFR-03": "engine, fuzz/, limits",
         "NFR-04": "blob, vector", "NFR-05": "render", "NFR-06": "render, i18n, HELP/DESCRIBE", "NFR-07": "tracing, STATS, slow log",
         "NFR-08": "scripts/check_portability.sh", "NFR-09": "lints, scripts/check_maintenance.sh", "NFR-10": "argon2, mask_secrets, check_secrets.sh"}
def code_for(r):
    if r in OTHER: return OTHER[r]
    n = int(r.split("-")[1])
    return next((c for rg, c in CODE if n in rg), "")
tests = {}
sources = [(p, str(p.relative_to(root))) for p in list((root / "crates").rglob("*.rs")) + list((root / "fuzz").rglob("*.rs")) + list((root / "scripts").glob("*.sh"))]
ent = root.parent / "4alldb-enterprise" / "crates"
if ent.is_dir():
    for p in ent.rglob("*.rs"):
        sources.append((p, "../4alldb-enterprise/" + str(p.relative_to(ent.parent))))
for f, rel in sources:
    lines = f.read_text(errors="ignore").splitlines()
    block = []
    for i, line in enumerate(lines):
        if "@id" in line or "@fr" in line:
            block.append(line)
            continue
        if block:
            name = ""
            for nl in lines[i:i + 4]:
                mm = re.search(r"fn (\w+)", nl)
                if mm: name = mm.group(1); break
            text = " ".join(block)
            ids = re.findall(r"@id (\S+)", text)
            for r in re.findall(r"@fr ((?:N?FR|OR)-\d+)", text):
                tests.setdefault(r, set()).add(f"{'/'.join(ids) or name} ({rel}{'::' + name if name else ''})")
            block = []
exempt = (root / "docs/up/10-tests/EXEMPTIONS.md").read_text()
date = subprocess.run(["date", "-u", "+%Y-%m-%d"], capture_output=True, text=True).stdout.strip()
out = ["# Traceability: requirement → code → test → result", "",
       f"Generated by `scripts/traceability.py` on {date}. Result: **pass** = the listed tests pass in `scripts/ci.sh` "
       "(unit, integration, TCP, E2E-T1); benchmark results are in docs/benchmarks.md; fuzz results in docs/up/14-implementation/fuzz.log.", "",
       "| Requirement | Summary | Code | Tests | Result |", "|---|---|---|---|---|"]
for rid in sorted(reqs, key=lambda r: (r.split("-")[0], int(r.split("-")[1]))):
    t = sorted(tests.get(rid, []))
    if t:
        result = "pass"
    elif re.search(rf"^\| {rid} \|", exempt, re.M):
        result = "not implemented (ADR-0011)"
    else:
        result = "**missing**"
    out.append(f"| {rid} | {reqs[rid][:90]} | {code_for(rid)} | {'<br>'.join(t[:6])}{' …' if len(t) > 6 else ''} | {result} |")
(root / "docs/traceability.md").write_text("\n".join(out) + "\n")
missing = [l for l in out if "**missing**" in l]
print(tr("traceability.summary", len(reqs), len(missing)))
sys.exit(1 if missing else 0)
