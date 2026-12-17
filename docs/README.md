# 4allDB documentation

4allDB is a self-contained, single-node database for AI evidence and pattern discovery: a source file, its meaning, its relationships and its metadata stored as one atomic record. This page is the map: pick your role, understand the four data planes in a minute, find the exact document for each capability.

> New here? Start with the [README](../README.md), then run the [quickstart](../README.md#quickstart) or the [tutorial](tutorial.md) (Portuguese).

## Choose your path

| I am… | Start with | Then read |
|---|---|---|
| **AI engineer building RAG / GraphRAG** | [Record model](guide/4ql-reference.md#3-record-model) · [Ingest and search](guide/4ql-reference.md#27-client-commands) | [Hybrid search conditions](guide/4ql-reference.md#19-conditions) · [Graph queries](guide/4ql-reference.md#14-cypher) · [Evidence](guide/4ql-reference.md#29-evidence) · [Agents guide](guide/agents.md) |
| **Agent / tool developer** | [Agents guide](guide/agents.md) · [HTTP API contract](spec/http-api.yaml) | [Wire protocol](spec/protocol.md) · [Error codes](guide/4ql-reference.md#25-error-codes) · [Limits](guide/4ql-reference.md#26-limits-and-defaults) |
| **Backend / application developer** | [4QL reference](guide/4ql-reference.md) | [HTTP API](spec/http-api.yaml) · [Storage formats](spec/storage-formats.md) · [HTTP examples](guide/operations.md#http-api) |
| **Knowledge / research team** | [Search inside files](../README.md#search-inside-your-files) · [Tutorial](tutorial.md) | [Binary metadata](guide/4ql-reference.md#22-binary-storage) · [Discovery](guide/4ql-reference.md#30-discovery) |
| **Auditor / compliance** | [Evidence](guide/4ql-reference.md#29-evidence) · [Evidence key operations](guide/operations.md#evidence-key) | [Export/import](guide/4ql-reference.md#18b-export-and-import) · [Backup and restore](guide/operations.md#backup-and-restore) |
| **Operator / security** | [Operations guide](guide/operations.md) | [TLS](guide/operations.md#tls-for-remote-clients) · [Limits](guide/operations.md#limits-of-version-1) · [Benchmarks](benchmarks.md) |
| **Contributor** | [CONTRIBUTING.md](../CONTRIBUTING.md) | [4QL grammar](spec/4ql.ebnf) · [Cypher subset](spec/cypher-subset.md) · [Wire protocol](spec/protocol.md) |

## Concepts in 60 seconds

**One record = (D, V, G, B), stored atomically.**

| Part | Meaning | Query surface |
|---|---|---|
| **D** | Schemaless JSON object; reserved top-level keys start with `_`. | `DOC.path`, `META.path`, `BINARY.field`, secondary/unique indexes |
| **V** | A free-text **note**; 4allDB splits it into ~200-word passages and embeds each with the built-in CPU model (256-d, multilingual Latin scripts, offline). | `NOTE NEAR $text [USING HYBRID|VECTOR|LEXICAL]`, `SCORE`, `NOTE`, `NOTE.passages` |
| **G** | Cypher text anchored on `self`; nodes/relationships are owned by the record or shared via `MERGE`. A generated graph is added even when you omit `GRAPH`. | `GRAPH MATCH`, `CYPHER $$...$$`, `GRAPH WRITE`, `FIND NODES/RELATIONSHIPS` |
| **B** | Zero or one file of any size, streamed, chunked (FastCDC), BLAKE3-verified, zstd-compressed and deduplicated. Metadata is extracted automatically into `_binary`, auto note passages and graph nodes. | `BINARY STREAM`, `FETCH BINARY [RANGE]`, `BINARY.*`, `FIND BINARIES/CHUNKS` |

Everything is reachable through **4QL**, one statement language with parameters (`$name`), `EXPLAIN`, `HELP`, `DESCRIBE`, text/JSON parity and stable error codes. One request carries one statement; the CLI splits scripts on `;`.

**Two safety layers on top of the data:**

- **Evidence log:** every write/update/delete appends a leaf to an append-only Merkle log in the same transaction; signed ML-DSA-65 checkpoints let you `PROVE` a record, a `FIND` result or a deletion and verify the bundle offline.
- **Derived layer:** statistics, graph algorithms and discovery (`DISCOVER`, `RELATED TO`) live in a rebuildable cache and a virtual overlay; they never change records, the user graph or evidence, and never call an LLM.

## Problem → capability → proof

| Problem | Capability | Where to verify |
|---|---|---|
| Four data shapes in four systems, out of sync | One atomic record (D, V, G, B), one transaction, one backup | [Record model](guide/4ql-reference.md#3-record-model), [INSERT](guide/4ql-reference.md#6-insert) |
| Stale/opaque embeddings from an external API | Offline CPU model v3, passages, hybrid/vector/lexical modes, model-version checks, `REINDEX` | [Conditions](guide/4ql-reference.md#19-conditions), [REINDEX](guide/4ql-reference.md#18-administration) |
| Structured + semantic + graph + file filters in one query | 4QL `WHERE DOC… AND NOTE NEAR… AND GRAPH MATCH… AND BINARY…` | [FIND IN](guide/4ql-reference.md#8-find-in-records), [Conditions](guide/4ql-reference.md#19-conditions) |
| Cross-collection questions and safe mass operations | `FIND IN *`, `IN a, b`, `'prefix*'`; dry-run/`EXPECT`/`MAX`; audit log | [Scopes and mass writes](guide/4ql-reference.md#21-scopes-and-mass-writes) |
| PDFs/notes ingestion without losing citation | `4alldb ingest` one record per page, BLAKE3 idempotency, OCR option, `4alldb search` with `file:page` | [Client commands](guide/4ql-reference.md#27-client-commands), [Tutorial](tutorial.md) |
| Opaque binary blobs and metadata silos | Streaming FastCDC/BLAKE3/zstd/dedup; automatic extractors for images, PDF, audio, ZIP/TAR into D/V/G | [Binary storage](guide/4ql-reference.md#22-binary-storage) |
| Trust and provenance for answers | Merkle log, signed checkpoints, `PROVE RECORD/FIND/ABSENCE RECORD`, offline verifier | [Evidence](guide/4ql-reference.md#29-evidence), [Evidence key](guide/operations.md#evidence-key) |
| Hidden patterns, duplicates, communities, topics | Deterministic `DISCOVER` (17 kinds), `RELATED TO`, generated graph, derived overlay | [Discovery](guide/4ql-reference.md#30-discovery) |
| Agent/tool calls with brittle text parsing | JSON CLI + HTTP API, stable codes with line/column/hint, parameters, cancellation, `HELP`/`DESCRIBE`, OpenAPI/wire-protocol specs | [Agents guide](guide/agents.md), [HTTP API](spec/http-api.yaml), [Protocol](spec/protocol.md) |
| Self-hosted/air-gapped operations | Single native binary, 16.9 MB with model, < 64 MiB idle, CPU embeddings, systemd, backup/restore, TLS PQ hybrid | [Benchmarks](benchmarks.md), [Operations](guide/operations.md) |

## Feature map

| Area | What you get | Read |
|---|---|---|
| Collections & indexes | Compression levels per collection/insert, secondary and unique indexes, `DESCRIBE`, `SHOW INDEXES`, `EXPLAIN` | [Collections](guide/4ql-reference.md#4-collections), [Indexes](guide/4ql-reference.md#5-indexes) |
| Records | UUIDv7, `_version` optimistic concurrency, `_created`/`_updated`, reserved keys, `GET`, `FIND`, `UPDATE`, `DELETE` | [Record model](guide/4ql-reference.md#3-record-model), [UPDATE](guide/4ql-reference.md#10-update), [DELETE](guide/4ql-reference.md#11-delete) |
| Notes & search | 200-word passages with 20-word overlap; hybrid score `vector + 2 × lexical²`; `MIN SCORE`, `TOP`, `LIMIT`, `ORDER BY SCORE`; stale-vector warnings | [Conditions](guide/4ql-reference.md#19-conditions) |
| Graph | openCypher subset; ownership rules; shared nodes; bounded paths ≤ 10 hops; `GRAPH WRITE` free elements; generated graph; `CYPHER` aggregations | [Graph](guide/4ql-reference.md#13-graph-write), [CYPHER](guide/4ql-reference.md#14-cypher), [Cypher subset](spec/cypher-subset.md) |
| System tables | `FIND COLLECTIONS`, `BINARIES`, `INDEXES`, `NODES`, `RELATIONSHIPS`, `PASSAGES`, `CHUNKS` | [FIND kinds](guide/4ql-reference.md#9-find-kinds-system-tables) |
| Binaries | Streaming upload/download, chunk dedupe with refcounts, ranges, compression, packs, `COMPACT`, auto metadata/extractors, `HAS_BINARY`/`OF_TYPE` | [Binary storage](guide/4ql-reference.md#22-binary-storage) |
| Ingest & search | `4alldb ingest` (PDF/TXT/MD per page + other files as binaries; `--dry-run`, `--ocr`, `--no-binary`, `--quiet`), `4alldb search` (hybrid/lexical/vector), offline `4alldb verify` | [Client commands](guide/4ql-reference.md#27-client-commands), [Agents guide](guide/agents.md) |
| Evidence | Append-only Merkle log, ML-DSA-65 checkpoints, `EVIDENCE STATUS/CHECKPOINT/CHECK`, `PROVE RECORD/FIND/ABSENCE RECORD`, `PROVE INSIGHT`, offline verification | [Evidence](guide/4ql-reference.md#29-evidence) |
| Discovery & derived layer | 17 deterministic insight kinds, `RELATED TO` with reasons, `WITH DERIVED`, generated graph rules, `PIN`/`DROP`, `DERIVE REBUILD`, `REGENERATE GRAPH` | [Discovery](guide/4ql-reference.md#30-discovery) |
| Security | Bind loopback default; TLS required remotely; hybrid PQ X25519MLKEM768; Argon2 + tokens; limits; secret guard; redacted slow-query log | [Authentication](guide/4ql-reference.md#23-authentication), [Operations](guide/operations.md), [TLS](guide/operations.md#tls-for-remote-clients) |
| Administration | `STATS`, `REINDEX`, `COMPACT`, `BACKUP TO`, offline restore, `EXPORT`/`IMPORT`, `SHOW SLOW`, `HELP`, session settings | [Administration](guide/4ql-reference.md#18-administration), [Export/import](guide/4ql-reference.md#18b-export-and-import) |
| Interfaces | Interactive shell, one-shot `-c`/`--file`, JSON output, HTTP API, wire protocol, async Rust client | [Client commands](guide/4ql-reference.md#27-client-commands), [Agents guide](guide/agents.md), [HTTP API](spec/http-api.yaml) |
| i18n | `en-US` and `pt-BR` messages/help/summaries; stable keywords, codes, JSON fields, reserved keys and labels | [Output and language](guide/4ql-reference.md#24-output-verbosity-and-language) |
| Storage | `db.redb` + append-only chunk packs + optional HNSW files; format 3; verifiable backup manifest | [Storage formats](spec/storage-formats.md), [Operations](guide/operations.md#backup-and-restore) |

## Recipes

| Goal | Snippet or command | More |
|---|---|---|
| Insert D+V+G+B atomically | `INSERT INTO c DOC $d NOTE $n GRAPH $g BINARY STREAM $file` | [INSERT](guide/4ql-reference.md#6-insert) |
| Combine metadata, vector, graph and binary filters | `FIND IN c WHERE DOC.year > 2020 AND NOTE NEAR $q AND GRAPH MATCH (self)-[:ABOUT]->(:Topic) AND BINARY.size < 1000000` | [Conditions](guide/4ql-reference.md#19-conditions) |
| Exact names/identifiers vs meaning | `NOTE NEAR $name USING LEXICAL` vs `NOTE NEAR $concept USING VECTOR` | [Conditions](guide/4ql-reference.md#19-conditions) |
| Grounded file search with citations | `4alldb ingest ~/docs --collection docs` then `4alldb search docs "query"` | [Ingest and search](guide/4ql-reference.md#27-client-commands) |
| Cross-collection search | `FIND IN * WHERE NOTE NEAR $q RETURN DOC.title, COLLECTION, SCORE LIMIT 10` | [Scopes](guide/4ql-reference.md#21-scopes-and-mass-writes) |
| Safe mass update/delete | `UPDATE * WHERE … SET … EXPECT 12`; `DELETE FROM c WHERE … MAX 100` | [Scopes](guide/4ql-reference.md#21-scopes-and-mass-writes) |
| Prove a record/find/absence | `PROVE RECORD FROM c ID $id WITH PAYLOAD`; `4alldb verify bundle.json --key key.txt` | [Evidence](guide/4ql-reference.md#29-evidence) |
| Discover patterns without an LLM | `DISCOVER ON c KIND community TOP 10`; `RELATED TO c ID $id TOP 5` | [Discovery](guide/4ql-reference.md#30-discovery) |
| Run an agent over HTTP | `POST /v1/query` with `Authorization: Bearer $TOKEN` and `{"text":"…","params":{…}}` | [Agents guide](guide/agents.md), [OpenAPI](spec/http-api.yaml) |
| Backup/restore/verify | `BACKUP TO '/backups/dir'`; offline `4alldbd restore --from … --data-dir …` | [Operations](guide/operations.md#backup-and-restore) |

## What 4allDB is not (v0.4.2)

- Not a distributed database: single node, no replication or sharding.
- Not a multi-statement transaction engine: each statement is atomic, including multi-record `INSERT` and mass writes, but there is no `BEGIN … COMMIT`.
- Not encrypted at rest; remote connections require TLS.
- No resumable uploads yet: an interrupted upload stores nothing and is retried.
- Not a general OLTP/OLAP warehouse or a substitute for PostgreSQL.
- The community edition has a single `default` database and the `admin` account with API tokens; an advanced edition with extra capabilities is distributed separately.

See [Operations — limits](guide/operations.md#limits-of-version-1) and [Benchmarks — targets not met](benchmarks.md#targets-not-reached-with-reasons).

## Public documentation index

| File | What it covers |
|---|---|
| [README](../README.md) / [README.pt-BR](../README.pt-BR.md) | Product overview, quickstart, features, measured performance, license |
| [guide/agents.md](guide/agents.md) | Agent and developer contract, error recovery, recipes, evidence and discovery calls |
| [guide/4ql-reference.md](guide/4ql-reference.md) | Complete 4QL language and server commands |
| [guide/operations.md](guide/operations.md) | Configuration, HTTP API, service, TLS, backup/restore, derived layer, evidence key, maintenance, limits |
| [tutorial.md](tutorial.md) | Step-by-step tutorial in Portuguese |
| [benchmarks.md](benchmarks.md) | Measured numbers and methodology |
| [spec/4ql.ebnf](spec/4ql.ebnf) | Formal grammar of 4QL |
| [spec/cypher-subset.md](spec/cypher-subset.md) | Supported Cypher subset and ownership semantics |
| [spec/protocol.md](spec/protocol.md) | Binary frame protocol for non-Rust clients |
| [spec/http-api.yaml](spec/http-api.yaml) | OpenAPI 3.1 contract for the HTTP listener |
| [spec/storage-formats.md](spec/storage-formats.md) | On-disk formats, tables, packs, backups |
| [examples/colecoes-relacionadas.4ql](examples/colecoes-relacionadas.4ql) | Runnable cross-collection graph + vector + document example |
