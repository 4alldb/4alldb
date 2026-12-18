#!/usr/bin/env python3
"""Search-quality bench (FR-99): where does the built-in embedding lose against the model it
comes from, and which fusion ranks best. Development only; nothing here ships.

Usage: eval_search.py MODEL_DIR [--pdfs LIST]
MODEL_DIR holds minishlab/potion-multilingual-128M (model.safetensors, tokenizer.json), kept
outside the repository. Needs numpy, safetensors, tokenizers.
"""
import json, math, os, random, re, subprocess, sys, unicodedata
sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "scripts"))
from i18n import t as tr
from collections import Counter, defaultdict
import numpy as np
from safetensors.numpy import load_file
from tokenizers import Tokenizer, models

ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "crates", "fouralldb-core")
DIMS = 256


# ---- text ------------------------------------------------------------------------------------
def fold(s):
    s = unicodedata.normalize("NFD", s)
    return "".join(c for c in s if not unicodedata.combining(c)).lower()


# ---- embedders --------------------------------------------------------------------------------
def unit(v):
    n = np.linalg.norm(v)
    return v / n if n > 0 else v


def native(tok, emb, unk):
    """model2vec: tokenize, drop unknown, mean, normalize."""

    def embed(text):
        ids = [i for i in tok.encode(text, add_special_tokens=False).ids if i != unk]
        return unit(emb[ids].mean(0)) if ids else np.zeros(DIMS, np.float32)

    return embed


class Source:
    def __init__(self, d):
        self.emb = load_file(f"{d}/model.safetensors")["embeddings"].astype(np.float32)
        self.json = json.load(open(f"{d}/tokenizer.json"))
        self.tok = Tokenizer.from_str(json.dumps(self.json))
        self.vocab = self.json["model"]["vocab"]
        self.unk = self.json["model"].get("unk_id", 0)

    def native(self):
        return native(self.tok, self.emb, self.unk)

    def pruned(self, keep, int8=False, folded=False):
        """Latin-script pieces, top `keep` by probability, with the model's own Unigram search.
        With `folded`, pieces that differ only in case or accents share a row, as in v2."""
        groups = {}
        for i, (piece, score) in enumerate(self.vocab):
            body = piece.lstrip("▁")
            if i == self.unk or piece.startswith(("[", "<")):
                continue
            if body and not all(c.isdigit() or "LATIN" in unicodedata.name(c, "") or unicodedata.category(c)[0] in "PS" or unicodedata.combining(c) for c in body):
                continue
            key = ("▁" if piece.startswith("▁") else "") + (fold(body) if folded else body)
            groups.setdefault(key, []).append((score, i))
        ranked = sorted(groups.items(), key=lambda kv: -max(s for s, _ in kv[1]))[:keep]
        pieces, rows = [("<unk>", 0.0)], [np.zeros(DIMS, np.float32)]
        for key, members in ranked:
            w = np.array([math.exp(s) for s, _ in members])
            pieces.append((key, max(s for s, _ in members)))
            rows.append((w / w.sum()).astype(np.float32) @ self.emb[[i for _, i in members]])
        mat = np.stack(rows)
        if int8:
            scale = np.abs(mat).max(1, keepdims=True) / 127.0
            scale[scale == 0] = 1.0
            mat = (np.rint(mat / scale) * scale).astype(np.float32)
        tok = Tokenizer.from_str(json.dumps(self.json))
        tok.model = models.Unigram([(p, float(s)) for p, s in pieces], unk_id=0)
        inner = native(tok, mat, 0)
        size = sum(len(p.encode()) + 1 for p, _ in pieces) + len(pieces) * (DIMS + 8)
        embed = (lambda t: inner(fold(t))) if folded else inner
        embed.size_mb = size / 1e6
        embed.pieces = len(pieces)
        return embed


# ---- retrieval ---------------------------------------------------------------------------------
STOP = None


def terms(text):
    global STOP
    if STOP is None:
        src = open(f"{ROOT}/src/engine/lexical.rs").read()
        STOP = set(" ".join(re.findall(r'_STOPWORDS: &str = "([^"]*)"', src)).split())
    out = []
    for raw in re.split(r"[^\w]|_", text):
        for part in re.split(r"(?<=[a-z0-9à-ÿ])(?=[A-ZÀ-Þ])", raw):
            w = fold(part)
            if w and w not in STOP:
                out.append(w)
    return out


def split_passages(text, words, overlap):
    w = text.split()
    if len(w) <= words:
        return [" ".join(w)]
    out, start = [], 0
    while True:
        out.append(" ".join(w[start : start + words]))
        if start + words >= len(w):
            return out
        start += max(words - overlap, 1)


class Index:
    def __init__(self, notes, embed, words=200, stem=None):
        self.ids = [n[0] for n in notes]
        self.stem = stem or (lambda t: t)
        owner, vecs, docs = [], [], []
        for k, (_, text) in enumerate(notes):
            for p in split_passages(text, words, max(words // 10, 1)):
                owner.append(k)
                if embed:
                    vecs.append(embed(p))
                docs.append(Counter(self.stem(t) for t in terms(p)))
        self.owner = np.array(owner)
        self.mat = np.stack(vecs) if vecs else None
        self.embed = embed
        self.post = defaultdict(list)
        self.len = np.array([sum(d.values()) for d in docs], np.float32)
        for i, d in enumerate(docs):
            for t, tf in d.items():
                self.post[t].append((i, tf))

    def best(self, per_passage):
        out = np.full(len(self.ids), -1e9, np.float32)
        np.maximum.at(out, self.owner, per_passage)
        return out

    def vector(self, q):
        return self.best(self.mat @ self.embed(q))

    def lexical(self, q):
        n, avg = len(self.len), max(self.len.mean(), 1.0)
        score, bound = np.zeros(n, np.float32), 0.0
        for t in terms(q):
            post = self.post.get(self.stem(t), [])
            idf = math.log((n - len(post) + 0.5) / (len(post) + 0.5) + 1.0)
            bound += idf * 2.2
            for i, tf in post:
                score[i] += idf * tf * 2.2 / (tf + 1.2 * (0.25 + 0.75 * self.len[i] / avg))
        return self.best(score / bound if bound else score)


def rrf(a, b, matched, k=60):
    ra, rb = np.argsort(np.argsort(-a)), np.argsort(np.argsort(-b))
    return 1.0 / (k + ra) + np.where(matched, 1.0 / (k + rb), 0.0)


def fusions(ix, q):
    v, l = ix.vector(q), ix.lexical(q)
    yield "vector", v
    yield "lexical", l
    for a in (0.7, 0.5, 0.3, 0.15):
        yield f"linear{a}", a * v + (1 - a) * l
    yield "rrf", rrf(v, l, l > 0)
    total = v + 2 * l * l  # the product's hybrid (ADR-0033)
    yield "hybrid", np.where(total <= 0.5, total, 1 - 0.25 / np.maximum(total, 0.5))


def evaluate(ix, queries, modes=None):
    """{mode: {kind: [recall@1, recall@5, mrr]}} plus top scores of answered and unanswerable."""
    rows, tops = defaultdict(lambda: defaultdict(list)), defaultdict(lambda: ([], []))
    for q, want, kind in queries:
        for mode, s in fusions(ix, q):
            if modes and mode not in modes:
                continue
            tops[mode][want is None].append(float(s.max()))
            if want is None:
                continue
            pos = int((s >= s[ix.ids.index(want)]).sum()) - 1
            for k in (kind, "all"):
                rows[mode][k].append((pos == 0, pos < 5, 1 / (pos + 1)))
    out = {m: {k: np.mean(v, axis=0) for k, v in kinds.items()} for m, kinds in rows.items()}
    return out, tops


def singular(w):
    """Light pt/en plural folding, on accent-free words (the F5 candidate)."""
    if len(w) <= 3 or w.endswith(("ss", "us", "is")) and not w.endswith(("ais", "eis", "ois")):
        return w
    for end, new in (("oes", "ao"), ("aes", "ao"), ("ais", "al"), ("eis", "el"), ("ois", "ol"), ("ies", "y"), ("res", "r"), ("zes", "z"), ("ns", "m")):
        if w.endswith(end):
            return w[: -len(end)] + new
    return w[:-1] if w.endswith("s") else w


# ---- data ------------------------------------------------------------------------------------
def datasets():
    data = lambda n: json.load(open(f"{ROOT}/tests/data/{n}.json"))
    h, m, v = data("hybrid_eval"), data("embed_eval_multi"), data("search_eval_pt")
    return {
        "hybrid (tuning)": (h["notes"], [(x["q"], x["want"], x["kind"]) for x in h["queries"]]),
        "multi (tuning)": (m["notes"], [(x["q"], x["want"], x["kind"]) for x in m["queries"]]),
        "pt (validation)": (v["notes"], v["queries"]),
    }


def pdf_set(listing, n=60):
    """Known-item search over the pages of public PDFs: 5 words of a page, in order."""
    notes = []
    for f in open(listing).read().split("\n")[:-1]:
        text = subprocess.run(["pdftotext", "-enc", "UTF-8", f, "-"], capture_output=True, timeout=120).stdout.decode("utf-8", "replace")
        notes += [(f"{os.path.basename(f)}:{i}", p.strip()) for i, p in enumerate(text.split("\f"), 1) if len(p.strip()) > 80]
    random.seed(7)
    queries = []
    for name, p in random.sample(notes, len(notes)):
        w = list(dict.fromkeys(re.findall(r"[A-Za-z]{5,}", p)))
        if len(w) >= 20:
            queries.append((" ".join(w[i] for i in sorted(random.sample(range(len(w)), 5))), name, "known"))
        if len(queries) == n:
            break
    return notes, queries


def report(title, res, keys):
    print(f"\n## {title}")
    print(f"{t('eval.variant'):34}" + "".join(f"{k:>14}" for k in keys) + "   (recall@5/mrr)")
    for name, kinds in res:
        print(f"{name:34}" + "".join(f"{kinds[k][1]:7.3f}/{kinds[k][2]:.3f} " if k in kinds else f"{'-':>14}" for k in keys))


def main():
    src = Source(sys.argv[1])
    built_in = src.pruned(10**7, int8=True)
    if "--export" in sys.argv:  # replica check against the Rust test `export_vectors`
        ref = json.load(open(sys.argv[sys.argv.index("--export") + 1]))
        print(tr("eval.replica", f"{min(float(built_in(t) @ np.array(v, np.float32)) for t, v in ref):.3f}"))
        return
    ladder = [
        ("T0 original model", src.native()),
        ("T1 latin, all pieces", src.pruned(10**7)),
        ("T2 +case/accent folded", src.pruned(10**7, folded=True)),
        ("C1 latin 60k int8", src.pruned(60_000, int8=True)),
        ("C2 latin 150k int8", src.pruned(150_000, int8=True)),
        ("C3 built-in (all latin, int8)", built_in),
    ]
    sets = datasets()
    if "--pdfs" in sys.argv:
        sets["pdf pages (known item)"] = pdf_set(sys.argv[sys.argv.index("--pdfs") + 1])
    print(tr("eval.sizes"), {n: tr("eval.size_item", f"{e.size_mb:.0f}", e.pieces) for n, e in ladder if hasattr(e, "size_mb")})
    for title, (notes, queries) in sets.items():
        kinds = sorted({k for _, w, k in queries if w}) + ["all"]
        report(tr("eval.report.vector", title),
               [(n, evaluate(Index(notes, e), queries, {"vector"})[0]["vector"]) for n, e in ladder], kinds)
        for words in (200, 100):
            for name, stem in (("C3 built-in (all latin, int8)", None), ("C3 built-in (all latin, int8)", singular)):
                res, tops = evaluate(Index(notes, dict(ladder)[name], words, stem), queries)
                report(tr("eval.report.fusion", title, name, tr("eval.plurals") if stem else "", words), res.items(), kinds)
                if tops["vector"][1]:
                    for m in res:
                        ok, none = tops[m]
                        print(f"   {m:14} " + tr("eval.top_score", f"{np.median(ok):.3f}", f"{np.median(none):.3f}", f"{max(none):.3f}"))
            if max(len(t.split()) for _, t in notes) <= words:
                break


if __name__ == "__main__":
    main()
