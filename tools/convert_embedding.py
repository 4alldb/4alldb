#!/usr/bin/env python3
"""Convert a Model2Vec static model (safetensors + tokenizer.json) into the 4alldb
embedding table format (ADR-0005). Usage: convert_embedding.py <model_dir> <out.bin>

Format (little-endian):
  magic b"4AEMB1" | dims u16 | vocab u32 |
  vocab entries: u8 len + utf-8 bytes (index order) |
  scales f32[vocab] | int8 matrix [vocab x dims] (row = round(v / scale), scale = max|v| / 127)
"""
import json, struct, sys
import numpy as np
from safetensors.numpy import load_file

src, out = sys.argv[1], sys.argv[2]
emb = load_file(f"{src}/model.safetensors")["embeddings"].astype(np.float32)
vocab = json.load(open(f"{src}/tokenizer.json"))["model"]["vocab"]
words = [None] * len(vocab)
for w, i in vocab.items():
    words[i] = w
assert len(words) == emb.shape[0]
scales = np.abs(emb).max(axis=1) / 127.0
scales[scales == 0] = 1.0
q = np.clip(np.rint(emb / scales[:, None]), -127, 127).astype(np.int8)
with open(out, "wb") as f:
    f.write(b"4AEMB1")
    f.write(struct.pack("<HI", emb.shape[1], emb.shape[0]))
    for w in words:
        b = w.encode()
        assert len(b) < 256
        f.write(struct.pack("<B", len(b)) + b)
    f.write(scales.astype("<f4").tobytes())
    f.write(q.tobytes())
print(out, emb.shape)
