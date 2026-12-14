#!/usr/bin/env python3
"""Prune a Model2Vec multilingual model (Unigram tokenizer) into a 4AEMB1 table (ADR-0019).
Usage: prune_multilingual.py <model_dir> <out.bin> <vocab_size>

Pieces are normalised like `pre_tokenize` in embed.rs (NFD, no accents, lowercase) and kept only
when they are plain a-z/0-9 (Latin script) or one punctuation mark. Word-initial pieces ("▁x")
become "x"; continuations become "##x", so the existing greedy WordPiece matcher applies. Pieces
that collapse to the same key share one row (probability-weighted mean). The top `vocab_size` by
Unigram probability are kept.
"""
import json, math, re, struct, sys, unicodedata
import numpy as np
from safetensors.numpy import load_file

src, out, keep = sys.argv[1], sys.argv[2], int(sys.argv[3])
emb = load_file(f"{src}/model.safetensors")["embeddings"].astype(np.float32)
vocab = json.load(open(f"{src}/tokenizer.json"))["model"]["vocab"]
assert len(vocab) == emb.shape[0]


def norm(s):
    s = unicodedata.normalize("NFD", s)
    return "".join(c for c in s if not unicodedata.combining(c)).lower()


plain = re.compile(r"^[a-z0-9]+$")
groups = {}
for i, (piece, score) in enumerate(vocab):
    if piece.startswith("[") or piece.startswith("<"):
        continue
    initial = piece.startswith("▁")
    body = norm(piece.lstrip("▁"))
    if not body:
        continue
    if plain.match(body):
        key = body if initial else "##" + body
    elif len(body) == 1 and not body.isalnum() and ord(body) < 128 and initial:
        key = body
    else:
        continue
    groups.setdefault(key, []).append((score, i))

ranked = sorted(groups.items(), key=lambda kv: -max(s for s, _ in kv[1]))[:keep]
keys, rows, best = [], [], []
for key, members in ranked:
    w = np.array([math.exp(s) for s, _ in members], dtype=np.float64)
    w /= w.sum()
    rows.append(sum(wi * emb[i] for wi, (_, i) in zip(w, members)))
    keys.append(key)
    best.append(max(s for s, _ in members))
mat = np.stack(rows).astype(np.float32)
scales = np.abs(mat).max(axis=1) / 127.0
scales[scales == 0] = 1.0
q = np.clip(np.rint(mat / scales[:, None]), -127, 127).astype(np.int8)
with open(out, "wb") as f:
    f.write(b"4AEMB1")
    f.write(struct.pack("<HI", mat.shape[1], mat.shape[0]))
    for k in keys:
        b = k.encode()
        assert len(b) < 256
        f.write(struct.pack("<B", len(b)) + b)
    f.write(scales.astype("<f4").tobytes())
    f.write(q.tobytes())
print(out, mat.shape, f"{len(groups)} candidate keys")
