#!/usr/bin/env python3
"""Builds the built-in embedding table (ADR-0033) from a Model2Vec model with a Unigram tokenizer.
Usage: build_embedding.py <model_dir> <out.bin> [parity.json]

Keeps every Latin-script piece of the model, as it is (case and accents included), int8 per row.
Format 4AEMB2, little-endian:
  magic | dims u16 | vocab u32 | offsets u32[vocab+1] | pieces (utf-8, sorted by bytes) |
  log-probabilities f32[vocab] | scales f32[vocab] | int8 matrix [vocab x dims]
With a third argument, also writes [text, pieces] pairs of the reference tokenizer, restricted to
the kept pieces, for the Rust parity test.
"""
import json, os, struct, sys, unicodedata
sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "scripts"))
from i18n import t as tr
import numpy as np
from safetensors.numpy import load_file
from tokenizers import Tokenizer, models


def latin(piece):
    return all(
        c == "▁" or c.isdigit() or "LATIN" in unicodedata.name(c, "")
        or unicodedata.category(c)[0] in "PS" or unicodedata.combining(c)
        for c in piece
    )


if len(sys.argv) < 3:
    print(tr("build.usage"), file=sys.stderr)
    raise SystemExit(2)

src, out = sys.argv[1], sys.argv[2]
emb = load_file(f"{src}/model.safetensors")["embeddings"].astype(np.float32)
spec = json.load(open(f"{src}/tokenizer.json"))
unk = spec["model"].get("unk_id", 0)
kept = sorted(
    ((p, s, i) for i, (p, s) in enumerate(spec["model"]["vocab"]) if i != unk and p and not p.startswith(("[", "<")) and latin(p)),
    key=lambda x: x[0].encode(),
)
blob = b"".join(p.encode() for p, _, _ in kept)
offsets = np.cumsum([0] + [len(p.encode()) for p, _, _ in kept]).astype("<u4")
mat = emb[[i for _, _, i in kept]]
scales = np.abs(mat).max(axis=1) / 127.0
scales[scales == 0] = 1.0
q = np.clip(np.rint(mat / scales[:, None]), -127, 127).astype(np.int8)
with open(out, "wb") as f:
    f.write(b"4AEMB2" + struct.pack("<HI", mat.shape[1], len(kept)))
    f.write(offsets.tobytes() + blob)
    f.write(np.array([s for _, s, _ in kept], "<f4").tobytes())
    f.write(scales.astype("<f4").tobytes() + q.tobytes())
print(out, mat.shape, f"{os.path.getsize(out) / 1e6:.1f} MB")

if len(sys.argv) > 3:
    tok = Tokenizer.from_str(json.dumps(spec))
    tok.model = models.Unigram([("<unk>", 0.0)] + [(p, float(np.float32(s))) for p, s, _ in kept], unk_id=0)
    data = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "crates", "fouralldb-core", "tests", "data")
    texts = []
    for name in ("embed_eval_multi", "hybrid_eval", "search_eval_pt"):
        d = json.load(open(f"{data}/{name}.json"))
        texts += [n[1] for n in d["notes"]]
        texts += [x["q"] if isinstance(x, dict) else x[0] for x in d["queries"]]
    texts += [
        "O café ﬁnal—“teste”  ２０２６!\n\tfim…", "retry_with_backoff(max=5) ERR_QUOTA_EXCEEDED 42%",
        "ÀÉÎÕÜ ç ñ œ ß ½ № ™ ® ©", "a b​c­d", "don't stop-the/presses @home #1 $5 [x] {y} <z> a|b ~c^d `e` \\f",
        "parseConfigFile HTTPServer v2.0.1 2026-12-15T00:00:00Z", "中文 and Ελληνικά mixed with português",
        "   ", "a", "zxqwvbk plmokn", "PIX: R$ 1.234,56 (50% off)", "naïve façade coöperate",
    ]
    pairs = []
    for t in texts:
        enc = tok.encode(t, add_special_tokens=False)
        pairs.append([t, [p for p, i in zip(enc.tokens, enc.ids) if i != 0]])
    json.dump(pairs, open(sys.argv[3], "w"), ensure_ascii=False, indent=0)
    print(sys.argv[3], len(pairs), tr("build.texts"))
