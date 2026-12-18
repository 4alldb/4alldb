#!/usr/bin/env python3
"""Discovery-quality bench (G-D2, G-D4, NFR-11): what the engine finds in planted data, and what
the passes cost. Development only; nothing here ships.

Usage: eval_discovery.py [--n N] [--skip-scale]
Spawns a real `4alldbd` on an ephemeral port, plants known patterns in a synthetic collection,
asks DISCOVER, and compares the answer against the ground truth. Prints one JSON document with
every measurement and its gate verdict. NMI is proxied by community purity + group coverage
(DISCOVER does not expose per-record membership).
"""
import argparse, json, os, re, subprocess, sys, tempfile, time
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "scripts"))
from i18n import t as tr

ROOT = Path(__file__).resolve().parent.parent
PW = "eval-discovery-password"
AUTHORS = ["Ana Lima", "Bruno Reis", "Carla Dias", "Davi Souza", "Eva Costa", "Fabio Melo",
           "Gina Alves", "Hugo Pinto", "Iara Rocha", "Joao Matos", "Lia Nunes", "Mario Cruz"]
CITIES = [("Goiania", "Brasil"), ("Lisboa", "Portugal"), ("Recife", "Brasil"), ("Porto", "Portugal")]


def build():
    # Release: the vector-heavy passes are ~30x slower in debug and hit the query timeout.
    subprocess.run(["cargo", "build", "-q", "--release", "-p", "fouralldb-server", "--bin", "4alldbd"], cwd=ROOT, check=True)
    subprocess.run(["cargo", "build", "-q", "--release", "-p", "fouralldb-cli", "--bin", "4alldb"], cwd=ROOT, check=True)
    target = Path(os.environ.get("CARGO_TARGET_DIR", str(ROOT / "target")))
    return target / "release" / "4alldbd", target / "release" / "4alldb"


class Server:
    def __init__(self):
        self.dir = tempfile.TemporaryDirectory(prefix="eval-disc-")
        self.data = Path(self.dir.name) / "data"
        env = {**os.environ, "FOURALLDB_ADMIN_PASSWORD": PW, "FOURALLDB_CONFIG": ""}
        self.proc = subprocess.Popen(
            [SERVER, "--port", "0", "--data-dir", str(self.data), "--workers", "2"],
            env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        self.port = None
        deadline = time.time() + 60
        for line in self.proc.stdout:
            m = re.search(r"is ready on (.+)", line)
            if m:
                self.port = int(m.group(1).rsplit(":", 1)[1].strip("."))
                break
            if time.time() > deadline:
                raise SystemExit(tr("eval.server_timeout"))

    def stop(self):
        self.proc.terminate()
        try:
            self.proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            self.proc.kill()


def cli(statements, port, timeout=900):
    with tempfile.NamedTemporaryFile("w", suffix=".4ql", delete=False) as f:
        f.write(statements)
        path = f.name
    t0 = time.monotonic()
    r = subprocess.run([CLI, "--json", "--port", str(port), "--user", "admin", "-f", path],
                       env={**os.environ, "FOURALLDB_PASSWORD": PW},
                       capture_output=True, text=True, timeout=timeout)
    os.unlink(path)
    return r, time.monotonic() - t0


def last_json(text):
    """The last balanced JSON object in the output (the --json envelope)."""
    end = text.rfind("}")
    if end < 0:
        return None
    depth = 0
    for i in range(end, -1, -1):
        c = text[i]
        if c == "}":
            depth += 1
        elif c == "{":
            depth -= 1
            if depth == 0:
                try:
                    return json.loads(text[i:end + 1])
                except json.JSONDecodeError:
                    return None
    return None


def rows(out_text, kind=None):
    """Rows of the last --json envelope, optionally filtered by kind."""
    doc = last_json(out_text)
    if not doc:
        return []
    rs = doc.get("rows", [])
    return [r for r in rs if kind is None or r.get("kind") == kind]


def fixture(n):
    """Statements that plant: 3 tag groups + a bridge record, entity fields, a burst value,
    one rare pair, a secret field. Titles PONTE/A{i} let the report be matched to the truth."""
    st = ["CREATE COLLECTION disc"]
    burst_total = max(8, n // 20)
    burst_last = max(3, burst_total - 5)
    rare_mod = 7  # each rare value lands on ~1/7 of the records (under the 20% hub cap)
    for i in range(n):
        g = i % 3
        base = min(5, g * 6)
        tags = [f"g{g}tag{(i * 7 + k) % 6 + base}" for k in range(3)]
        tags = list(dict.fromkeys(tags))
        while len(tags) < 3:
            tags.append(f"g{g}tag{(len(tags) + i) % 6 + base}")
        d = {"title": f"Livro {i}", "author": AUTHORS[i % 12], "curator": f"Casa {i % 10}",
             "status": ["open", "closed", "draft"][i % 3], "published": f"2024-{1 + i % 12:02d}-{1 + i % 28:02d}",
             "blurb": "texto longo de preenchimento que descreve o livro sem revelar nada segredo",
             "city": CITIES[i % 4][0], "country": CITIES[i % 4][1], "tags": tags,
             "senha": f"segredo-{i}"}
        note = f"Nota do grupo g{g} do livro {i}."
        # burst value: absent early, dense in the last window
        if i >= n - burst_last:
            d["tags"].append("surtos")
        elif i >= n - burst_total:
            pass
        # rare pair: each value on ~1/7 of the records, together exactly once
        if i % rare_mod == 0:
            d["tags"].append("raro1")
        if i % rare_mod == 3:
            d["tags"].append("raro2")
        if i == 0:
            d["tags"].append("raro2")
        d["tags"] = list(dict.fromkeys(d["tags"]))
        st.append(f"INSERT INTO disc DOC {json.dumps(d, ensure_ascii=False)} NOTE '{note}'")
    # one record that ties groups 0 and 1 only
    bridge = {"title": "PONTE", "author": AUTHORS[0], "curator": "Casa 0", "status": "open",
              "published": "2024-01-01", "blurb": "ponte", "city": "Goiania", "country": "Brasil",
              "tags": ["g0tag0", "g0tag1", "g1tag5", "g1tag6"], "senha": "segredo-ponte"}
    st.append(f"INSERT INTO disc DOC {json.dumps(bridge, ensure_ascii=False)} NOTE 'n'")
    return ";\n".join(st) + ";\n"


def fixture_more(n):
    """The inserts only, for the scale measurement (no CREATE)."""
    return "\n".join(fixture(n).split("\n")[1:])


def auc(pos_scores, neg_scores):
    """Mann-Whitney AUC of positive scores against negative scores."""
    if not pos_scores or not neg_scores:
        return None
    wins = sum((1.0 if p > x else 0.5 if p == x else 0.0) for p in pos_scores for x in neg_scores)
    return round(wins / (len(pos_scores) * len(neg_scores)), 3)


def main():
    global SERVER, CLI
    ap = argparse.ArgumentParser()
    ap.add_argument("--n", type=int, default=1000)
    ap.add_argument("--skip-scale", action="store_true")
    a = ap.parse_args()
    SERVER, CLI = build()
    s = Server()
    out = {"n": a.n}
    try:
        r, _ = cli(fixture(a.n), s.port)
        if r.returncode != 0:
            raise SystemExit(tr("eval.fixture_failed") + "\n" + r.stderr[-2000:] + r.stdout[-2000:])

        # G-D2: rule quality ---------------------------------------------------------------
        r, _ = cli("DISCOVER ON disc VERBOSITY quiet\n", s.port)
        all_rows = rows(r.stdout)
        entities = {x["subject"] for x in all_rows if x["kind"] == "entity" and x.get("state") == "active"}
        truth = {"author", "curator", "tags"}
        inter = entities & truth
        out["gd2"] = {
            "active_entities": sorted(entities),
            "precision": round(len(inter) / len(entities), 3) if entities else 0.0,
            "recall": round(len(inter) / len(truth), 3),
            "gate_precision_ge_090": len(inter) / max(len(entities), 1) >= 0.9,
            "gate_recall_ge_080": len(inter) / len(truth) >= 0.8,
        }
        # secret sweep: no planted secret anywhere in the report
        blob = json.dumps(all_rows, ensure_ascii=False)
        out["secret_leak"] = ("segredo-" in blob) or ("senha" in blob)

        # G-D4: communities (purity + coverage proxy for NMI) -------------------------------
        comms = [x for x in all_rows if x["kind"] == "community"]
        purity, groups_seen = [], set()
        for c in comms:
            gs = {p[:2] for p in c["subject"].split("+") if p.startswith("g") and p[2:3] == ""}
            gs = {p[:2] for p in c["subject"].split("+") if re.match(r"^g\d", p)}
            groups_seen |= gs
            purity.append(1.0 if len(gs) <= 1 else 0.0)
        out["gd4_communities"] = {
            "count": len(comms), "purity": round(sum(purity) / len(purity), 3) if purity else None,
            "groups_covered": sorted(groups_seen), "proxy_for": tr("eval.proxy_for"),
        }
        # bursts + AUC
        b = rows(r.stdout, "burst")
        scored = [(x["subject"], x["score"]) for x in b]
        planted = [s for v, s in scored if v == "surtos"]
        others = [s for v, s in scored if v != "surtos"] + [0.0] * 10
        out["gd4_bursts"] = {"rows": scored, "planted_found": bool(planted),
                             "auc": auc(planted, others)}
        # rare combination
        an = [x["subject"] for x in all_rows if x["kind"] == "anomaly" and x["score"] < 0]
        out["gd4_anomaly"] = {"rows": an, "planted_found": "raro1 ~ raro2" in an}
        # bridges + topics + affinity presence
        out["gd4_shapes"] = {
            "bridge": any("PONTE" in x["subject"] for x in all_rows if x["kind"] == "bridge"),
            "topics": [x["subject"] for x in all_rows if x["kind"] == "topic"][:5],
            "topic_groups_covered": sorted({g for x in all_rows if x["kind"] == "topic"
                                            for g in re.findall(r"g\d", x["subject"])}),
            "affinity": sum(1 for x in all_rows if x["kind"] == "affinity"),
        }

        if not a.skip_scale:
            # NFR-11 / G-D4 scale: pass cost at n vs 4n, inserts amortized -------------------
            _, t_ins = cli(fixture_more(a.n), s.port)  # another n inserts
            _, t_d1 = cli("DISCOVER ON disc VERBOSITY quiet\n", s.port)
            for _ in range(3):
                cli(fixture_more(a.n), s.port)
            _, t_d4 = cli("DISCOVER ON disc VERBOSITY quiet\n", s.port)
            per_n, per_4n = t_d1 / a.n, t_d4 / (4 * a.n)
            out["scale"] = {
                "insert_batch_s": round(t_ins, 2),
                "discover_s_1n": round(t_d1, 2), "discover_s_4n": round(t_d4, 2),
                "us_per_record_pass_1n": round(per_n * 1e6, 1), "us_per_record_pass_4n": round(per_4n * 1e6, 1),
                "gate_4n_le_4_5x_n": t_d4 <= 4.5 * t_d1,
                "note": tr("eval.scale_note"),
            }
    finally:
        s.stop()
    print(json.dumps(out, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
