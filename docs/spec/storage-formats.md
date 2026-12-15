# 4alldb storage formats — version 1

Data directory layout:
```
<data-dir>/
  FORMAT            # text: "4alldb-format 1"
  db.redb           # redb key-value store (all structured data)
  packs/000001.pack # append-only chunk packs (~1 GiB each)
  index/<collection>.hnsw  # saved HNSW graphs (optional, rebuildable)
  index/<collection>.meta  # JSON: format, model, vector count, last commit seq
```
Startup: read `FORMAT`; newer → `SRV-FORMAT-NEWER`; older → `SRV-FORMAT-OLDER` (restore applies the same check to the backup manifest). Format 2 (ADR-0016) replaced ULID with UUIDv7 ids; there is no migration executor, so a format-1 directory must be discarded. Format 3 (ADR-0044) adds the evidence tables (`ev_meta`, `ev_current`, `ev_leaves`, `ev_tree`, `ev_checkpoints`, `ev_tombstones`) and the derived-layer tables (`dv_*`); a format-2 directory is refused with `SRV-FORMAT-OLDER` and left untouched: run `EXPORT` with the version that wrote it and `IMPORT` into a new directory.

## Encodings
- Keys: tuples encoded as concatenation of length-prefixed segments (`u16 len + bytes`) so prefix scans work; UUIDv7s as 16 raw bytes (sort by time); u64 big-endian.
- Values: JSON (`serde_json`) for documents/metadata; vectors as little-endian `f32` arrays; small structs as JSON (readable, stable). Version field in `meta` governs all.
- Index keys (`ix_*`): type-tagged sortable encoding of JSON scalars: `0x00` null, `0x01` false, `0x02` true, `0x03` number (f64 big-endian with sign-flip for order), `0x04` string (UTF-8). Arrays: one entry per element.

## redb tables
| Table | Key | Value | Notes |
|---|---|---|---|
| `meta` | str | bytes | `format_version`, `model` {name, version, dims}, `next_node_id`, `next_rel_id`, `commit_seq`, `derive:seq`, `derive:done` |
| `dv_queue` | u64 BE | JSON `{coll, id, op}` | One row per record change (`insert`, `update`, `delete`), written in the writer's transaction and removed by `derive_step` (ADR-0040) |
| `collections` | name | {compression, created} | |
| `records` | (coll, uuid) | document JSON incl. `_id,_created,_updated,_version,_binary?` | |
| `record_coll` | uuid | coll | lookup by id without collection (anchor/graph) |
| `notes` | uuid | NFC text | |
| `passages` | (uuid, source u8, lang, pos u32) | {text, model, version, vector f32[]} | source 0 = user, 1 = auto |
| `vec_by_coll` | (coll, uuid, source, lang, pos) | () | exact-scan iteration per collection |
| `graph_nodes` | node_id u64 | {labels[], props, owner: uuid?} | |
| `graph_rels` | rel_id u64 | {type, from, to, props, owner: uuid?} | |
| `adj_out` / `adj_in` | (node_id, rel_id) | () | adjacency lists |
| `label_index` | (label, node_id) | () | |
| `prop_index` | (label, key, value_enc, node_id) | () | for MERGE lookups (Binary.hash, MediaType.name, user keys) |
| `owned` | (uuid, kind u8, elem_id) | () | elements owned by a record (fast cascade) |
| `anchor` | uuid | node_id | |
| `binaries` | hash[32] | {size, media_type, chunks: [hash], stored_size} | |
| `attachments` | uuid | {hash, name?, compression, uploaded, metadata} | |
| `chunks` | hash[32] | {pack u32, offset u64, raw u32, stored u32, compressed bool, refcount u64} | |
| `uploads` | upload_id | {owner, state, confirmed, chunks[], started, compression, file_name} | |
| `indexes` | (coll, name) | {path, unique} | |
| `ix_entries` | (coll, name, value_enc, uuid) | () | single physical table for all secondary indexes |
| `users` | name | {password_hash, role, created} | |
| `tokens` | token_id | {user, secret_hash, prefix, expires?, revoked} | |
| `ext_guard` | edition-defined | edition-defined rows of a write guard; empty in community | |

Ownership sentinel (ADR-0014): in `graph_nodes`/`graph_rels`, a real UUIDv7 = the owning record; `Uuid::nil()` (all-zero bytes) = free element created via GRAPH WRITE (never garbage-collected, FR-71); `null` = shared/legacy (unchanged v1 semantics).

## Pack file
```
header:  "4ALLPK" (6) | version u16 = 1 | reserved (8)
record:  hash[32] | raw_len u32 | stored_len u32 | flags u8 (bit0 = zstd) | bytes[stored_len]
```
Append-only; a new pack starts when the current one exceeds 1 GiB. `fsync` (file + directory on creation) before the KV transaction that references the chunks. Readers verify BLAKE3(raw) = hash. COMPACT writes live chunks to new packs, commits new locations, then deletes old packs.

## HNSW file
Own HNSW binary dump (ADR-0012: graph + vectors, checksum + epoch) plus `<coll>.meta` {format 1, model name/version, count, commit_seq}. Loaded if meta matches model and commit_seq; else rebuilt from `passages` (warning). Saved every N minutes (config) and on SIGTERM, via temp file + rename.

## Backup directory
```
MANIFEST.json  {format, created, commit_seq, files: [{path, size, blake3}]}
db.redb        (new redb file written by copying every table from one ReadTransaction = consistent snapshot)
packs/*.pack   (prefixes up to sizes recorded at snapshot time)
```
