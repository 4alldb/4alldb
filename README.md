<p align="center">
  <img src="docs/brand/banner.svg" alt="4allDB: one record for document, vectors, graph and binary" width="100%">
</p>

<p align="center">
  <a href="LICENSE"><img alt="License: AGPL-3.0-only" src="https://img.shields.io/badge/license-AGPL--3.0--only-00D9FF?labelColor=0F1B3C"></a>
  <img alt="Rust 1.100+" src="https://img.shields.io/badge/rust-1.100%2B-00D9FF?labelColor=0F1B3C&logo=rust">
  <img alt="Linux x86_64 and aarch64" src="https://img.shields.io/badge/linux-x86__64%20%7C%20aarch64-00D9FF?labelColor=0F1B3C&logo=linux&logoColor=white">
  <img alt="Offline CPU embeddings" src="https://img.shields.io/badge/embeddings-CPU%20%C2%B7%20offline-00D9FF?labelColor=0F1B3C">
  <img alt="Agent-ready JSON and HTTP API" src="https://img.shields.io/badge/agents-JSON%20%2B%20HTTP-00D9FF?labelColor=0F1B3C">
  <img alt="Verifiable evidence" src="https://img.shields.io/badge/evidence-Merkle%20%2B%20ML--DSA--65-00D9FF?labelColor=0F1B3C">
</p>

<p align="center">
  <a href="#why-4alldb">Why</a> ·
  <a href="#the-record-model">Record model</a> ·
  <a href="#quickstart">Quickstart</a> ·
  <a href="#capabilities">Capabilities</a> ·
  <a href="#measured-performance">Performance</a> ·
  <a href="#documentation">Documentation</a> ·
  <a href="#license">License</a> ·
  <a href="README.pt-BR.md">Português</a>
</p>

# 4allDB

**The right database for AI evidence and pattern discovery: your source file, its meaning, its relationships and its metadata, stored as one atomic record.**

4allDB is a self-contained, single-node database server for AI engineers and developers building retrieval-augmented applications, GraphRAG, agent memory and auditable knowledge systems. Each **record** is an atomic four-part unit: JSON document (**D**), semantic note and built-in vectors (**V**), property graph (**G**) and an optional binary file (**B**), all queried by one language, **4QL**, over TCP or HTTP.

No external vector database. No separate graph database. No object-store glue. No embedding API. No cloud dependency.

```sh
curl -fsSL https://4alldb.com/install.sh | sh                    # Linux x86_64 / aarch64, systemd service
docker run -d --name 4alldb -e FOURALLDB_ADMIN_PASSWORD='choose-a-strong-password' ghcr.io/4alldb/4alldb
```

<p align="center"><img src="docs/brand/demo.gif" alt="4allDB demo: one FIND filters the JSON document, searches the note by meaning and matches the graph, with text and JSON output" width="100%"></p>

If 4allDB looks useful, a ⭐ helps other people find it.

## Why 4allDB

| The problem in a typical AI stack | How 4allDB solves it |
|---|---|
| Metadata in one store, embeddings in a vector DB, relationships in a graph DB, files in an object store, plus a pipeline to keep them in sync: each write has multiple failure modes. | **One record, one atomic write.** D, V, G and B are committed together; if any part fails, nothing is stored. One server, one query language, one backup. |
| Embeddings depend on an external API, cost per token and drift when the provider changes. | **Built-in multilingual embedding model on CPU, offline.** No network, no API keys. Vectors carry the model version; `REINDEX` migrates, and old vectors are never silently mixed (`VEC-STALE-MODEL`). |
| RAG answers are hard to trust: citations stop at a chunk ID, and there is no way to prove what was retrieved or that it existed. | **Grounded retrieval plus verifiable evidence.** `ingest` keeps file and page metadata; every record write appends a Merkle leaf; signed checkpoints (ML-DSA-65) and `PROVE` bundles can be checked offline with `4alldb verify`. |
| Structured filters, semantic search, graph traversal and file attributes need four query languages and middleware. | **One 4QL statement combines them:** `DOC.*` filters, `NOTE NEAR` hybrid search, `GRAPH MATCH` traversal, `BINARY.*`/`META.*` conditions, with `EXPLAIN` and stable error codes. |
| PDFs, images, audio and archives enter as opaque blobs; metadata lives somewhere else. | **Streaming binary layer with automatic metadata.** FastCDC chunks, BLAKE3 verification, zstd, deduplication, range reads, and extracted metadata injected into D, V and G automatically. |
| Agent tool calls fail with inconsistent text errors and non-deterministic output. | **Agent-ready contract:** JSON output with the same content as text, stable error codes with line/column/fragment/hint, parameters, `HELP`/`DESCRIBE`, cancelable queries, HTTP API with an OpenAPI contract, and a documented wire protocol. |
| Self-hosting or air-gapped deployment means a heavy stack of services. | **One self-contained binary.** Measured 86.5 MiB server including the embedding model and parsers (no runtime dependencies beyond libc), idle memory below 64 MiB, startup under 1 s, loopback by default, TLS with hybrid post-quantum key exchange. |

## How it compares

Where 4allDB fits, and where mature alternatives win. Based on public documentation as of December 2026; corrections are welcome in an issue.

| | 4allDB | PostgreSQL + pgvector + AGE | Qdrant | SurrealDB |
|---|---|---|---|---|
| JSON documents, vector search, graph | ✅ one record, one statement | ✅ three extensions | vectors + payload | ✅ |
| Embeddings generated inside the server, offline | ✅ CPU model built in | ❌ external | ❌ client-side (FastEmbed) | ❌ external |
| Graph query language | openCypher subset | openCypher (AGE) | ❌ | own syntax |
| Large files: streaming, dedup, range reads, metadata extraction | ✅ | ❌ | ❌ | partial |
| Offline-verifiable record/search/absence proofs | ✅ Merkle + ML-DSA-65 | ❌ | ❌ | ❌ |
| Replication, sharding, high availability | ❌ single node | ✅ | ✅ | ✅ |
| Maturity and ecosystem | pre-1.0, new | decades | mature | mature |

## Integrations

- **[MCP server](https://github.com/4alldb/4alldb_mcp)** (stdio and Streamable HTTP) for Claude, Cursor and other MCP clients.
- **[n8n community nodes](https://github.com/4alldb/n8n-nodes-4alldb)**: documents, semantic search, graph and files in workflows.
- HTTP API with an [OpenAPI contract](docs/spec/http-api.yaml), and the `fouralldb-client` Rust crate.

## Who it is for

- **AI engineers building RAG / GraphRAG / agent memory:** hybrid semantic + lexical retrieval, graph relationships, source files and citations in one store.
- **Agent and automation developers:** deterministic JSON CLI and HTTP API, stable error codes, idempotent ingestion, server-side limits and cancellation.
- **Knowledge, research and engineering teams:** local collections of PDFs, Markdown, notes and binaries that must remain searchable and explainable.
- **Auditors, compliance and forensic teams:** append-only evidence log, signed checkpoints, record/find/absence proofs verified offline, and an explicit claim boundary (evidence proves existence/absence, not truth).
- **Self-hosted, offline and privacy-sensitive environments:** CPU-only embeddings, no external services, single-node deployment under systemd.

**When not to use it:** 4allDB is not a distributed OLTP/OLAP cluster, a drop-in replacement for PostgreSQL or a multi-statement transaction engine. Version 0.5.1 is single-node, has no replication/sharding, no encryption at rest and no multi-statement transactions: see [limits and non-goals](docs/guide/operations.md#limits-of-version-1) and [operations](docs/guide/operations.md).

## The record model

A 4allDB **record** is the tuple **(D, V, G, B)**:

| Part | What it holds | Written by |
|---|---|---|
| **D: document** | Schemaless JSON object (RFC 8259), up to 16 MiB by default. Dot-path filtering, secondary/unique indexes. Top-level `_` keys are reserved (`_id`, `_created`, `_updated`, `_version`, `_binary`). | User |
| **V: vectors** | A free-text **note** (UTF-8, up to 1 MiB) split into passages of ~200 words with overlap; the built-in model generates one 256-d vector per passage. `NOTE NEAR` scores each record by its best passage. | User writes the note; 4allDB computes vectors |
| **G: graph** | Cypher text whose anchor is `self` (`Record` node). Nodes/relationships are owned by the record or shared via `MERGE`; other records can traverse but not modify them. Without `GRAPH`, a generated graph is written automatically. | User and/or 4allDB |
| **B: binary** | Zero or one file of any size: streamed, chunked (FastCDC 1/4/16 MiB), BLAKE3-verified, zstd-compressed (`none`/`fast`/`balanced`/`high`/`ultra`), deduplicated by chunk, range-readable. Metadata is extracted into `_binary`, note passages and graph nodes. | User uploads; 4allDB stores and enriches |

**Atomicity:** storing one record is all-or-nothing. If the document, note, graph or binary fails validation or storage, nothing is stored. Multiple records in one `INSERT` are atomic as a batch. Record IDs are time-ordered **UUIDv7**.

**Automatic enrichment** (never replaces user data; only adds):

- `_binary` metadata: name, size, BLAKE3 hash, media type (magic bytes first), stored size/compression/ratio, chunks, upload time, warnings. Format-aware extractors add image `width/height/EXIF`, PDF `pages/title/author`, audio tags/duration, ZIP/TAR entries.
- One automatic note sentence per supported language (`en-US`, `pt-BR`), so a file is discoverable by both.
- Graph: `(self)-[:HAS_BINARY]->(:Binary)-[:OF_TYPE]->(:MediaType)`, `Binary` merged by hash so duplicate uploads share a node.
- **Generated graph** even without an explicit `GRAPH`: collection label, `REFERS_TO` existing records by ID, `HAS_<FIELD>` entities for short fields/lists (author, category, city, publisher…), `LINKS_TO` URL domains, `IN_LANGUAGE`; secret fields are excluded.

## Quickstart

**Prebuilt binaries** (Linux x86_64 and aarch64, glibc 2.31+: Debian 11+, Ubuntu 20.04+, RHEL 9+, Raspberry Pi OS 64-bit):

```sh
curl -fsSL https://4alldb.com/install.sh | sh   # checks SHA-256, installs 4alldbd + 4alldb, starts the systemd service
sudo cat /etc/4alldb/4alldbd.env                # first administrator password (root only)
4alldb --user admin
```

Tarballs, `SHA256SUMS` and `download-manifest.json` are attached to every [release](https://github.com/4alldb/4alldb/releases/latest).

**Docker** (amd64 and arm64). The server binds to loopback inside the container (remote binds require TLS), so use the bundled client through `docker exec`:

```sh
docker run -d --name 4alldb -v 4alldb-data:/data -e FOURALLDB_ADMIN_PASSWORD='choose-a-strong-password' ghcr.io/4alldb/4alldb
docker exec -it -e FOURALLDB_PASSWORD='choose-a-strong-password' 4alldb 4alldb --user admin
```

**From source:** Rust stable 1.100+ and a C compiler (zstd, aws-lc-rs); the workspace also builds on macOS/Windows.

```sh
git clone https://github.com/4alldb/4alldb.git 4alldb && cd 4alldb
sudo scripts/install.sh            # release build, installs /usr/local/bin/4alldbd and 4alldb, starts systemd service
```

Without systemd (build tree):

```sh
cargo build --release
FOURALLDB_ADMIN_PASSWORD='choose-a-strong-password' target/release/4alldbd --data-dir ./data &
FOURALLDB_PASSWORD='choose-a-strong-password' target/release/4alldb --user admin
```

Insert one atomic record and query across all four data planes:

```sql
CREATE COLLECTION library;

INSERT INTO library
  DOC {"title": "Designing Data-Intensive Applications", "year": 2017, "tags": ["data", "architecture"]}
  NOTE "A practical guide to reliable, scalable and maintainable data systems."
  GRAPH $$
    SET self:Book, self.title = 'Designing Data-Intensive Applications'
    MERGE (a:Author {name: 'Martin Kleppmann'})
    CREATE (self)-[:WRITTEN_BY]->(a)
    MERGE (t:Topic {name: 'data systems'})
    CREATE (self)-[:MENTIONS]->(t)
  $$
  BINARY STREAM 'cover.jpg' COMPRESSION balanced;   -- optional file

FIND IN library
  WHERE DOC.year >= 2015
    AND NOTE NEAR "reliable scalable data systems" MIN SCORE 0.2
    AND GRAPH MATCH (self)-[:MENTIONS]->(:Topic {name: 'data systems'})
  RETURN DOC.title, SCORE, BINARY.name
  ORDER BY SCORE DESC
  LIMIT 5;
```

One-shot JSON mode for scripts and agents:

```sh
4alldb --user admin --json -c "SHOW COLLECTIONS"
4alldb --user admin --json -c 'FIND IN library WHERE DOC.year >= $y AND NOTE NEAR $q RETURN DOC.title, SCORE LIMIT 5' \
  --param y=2015 --param q='"data systems"'
```

Exit codes: `0` ok, `1` statement error (JSON error on stdout), `2` connection/usage error.

### Search inside your files

```sh
4alldb ingest ~/manuals --collection manuals          # PDF, TXT, MD: one record per page; other files: one record with the binary
4alldb search manuals "how to request vacation"       # prints file:page, score and the passage (hybrid by default)
```

- Idempotent by BLAKE3 file hash: running again only loads what changed; interrupted loads are completed.
- PDF text via `pdftotext`; `--ocr` reads scanned pages with `pdftoppm` + `tesseract`.
- `search --mode hybrid|lexical|vector`: use `lexical` for names and identifiers, `vector` for meaning only.

### Agents over HTTP

Enable `http_port = 16181` (off by default), create a token, and call the stateless JSON API:

```sh
4alldb --user admin -c "CREATE TOKEN FOR admin"        # secret shown once
export FOURALLDB_TOKEN='<token>'

curl -sS -H "Authorization: Bearer $FOURALLDB_TOKEN" http://127.0.0.1:16181/v1/server
curl -sS -H "Authorization: Bearer $FOURALLDB_TOKEN" -H 'Content-Type: application/json' \
  -d '{"text":"FIND IN manuals WHERE NOTE NEAR $q RETURN DOC.title, SCORE LIMIT 5","params":{"q":"vacation request"}}' \
  http://127.0.0.1:16181/v1/query
```

The HTTP API has an [OpenAPI contract](docs/spec/http-api.yaml); other languages can implement the [9-byte-frame wire protocol](docs/spec/protocol.md); Rust callers can use the `fouralldb-client` crate. See the [AI agents guide](docs/guide/agents.md).

## Capabilities

### 4QL: one language over D, V, G and B

- **Structured filters:** dot paths across arrays, comparisons, `IN`, `CONTAINS`, `EXISTS`, `NOT/AND/OR`, `META.*` (reserved metadata) and `BINARY.*` fields.
- **Semantic and lexical search:** `NOTE NEAR` with `USING HYBRID` (default: cosine + lexical score), `USING VECTOR` (cosine of best passage) or `USING LEXICAL` (BM25); `MIN SCORE`, `TOP k`, `LIMIT`, `ORDER BY SCORE`.
- **Graph predicates:** `GRAPH MATCH (self)-[:REL*1..2]->(...)` combines traversal with filters and vectors in one `WHERE`.
- **Graph queries:** `CYPHER $$ MATCH ... RETURN ... ORDER BY ... SKIP/LIMIT $$` with `count/collect/min/max/sum/avg` and bounded paths (max 10 hops by default).
- **Multi-collection scope:** `FIND IN *`, `FIND IN a, b`, `FIND IN 'prefix*'`; comparable `SCORE` across collections; per-collection parallel vector search.
- **Safe writes:** parameters `$name`; `INSERT` batches atomic; `IF VERSION` optimistic concurrency; `EXPECT n` aborts everything on count mismatch; `MAX` caps mass writes; multi-collection `UPDATE`/`DELETE` are dry-run unless `EXPECT` is given; mass statements emit an audit log.
- **Plan and discover:** `EXPLAIN` shows access path, chosen indexes and cost; `DESCRIBE` shows fields, counts, indexes and a sample; `HELP` documents every statement with an example.
- **Stable contract:** every response has `status`, `counts`, `elapsed_ms`, `warnings`, `summary`, `rows`, `extra`; every error has a stable `code`, `message`, `line`, `column`, `fragment`, `hint`. Text and JSON carry identical content; verbosity `quiet`/`brief`/`full`/`debug`.

### Binary layer and source-file evidence

- **Streaming both ways** with bounded memory: files larger than server RAM are supported; `FETCH BINARY ... RANGE a..b` reads only the covering chunks.
- **Content-defined chunking** (FastCDC), BLAKE3 per chunk and whole file verified on every read, zstd compression with automatic skip of incompressible chunks, reference-counted chunk deduplication, 1 GiB append-only packs and `COMPACT`.
- **Extractor pipeline** for images (size + EXIF), PDFs (pages/title/author), audio (duration/title/artist/album) and ZIP/TAR (entries) with time/memory limits; a failing extractor never aborts the insert.
- **Idempotent ingest** of folders with `4alldb ingest`, and grounded `4alldb search` with `file:page` citations.

### Evidence and audit

- Every record write, update and delete adds a leaf to an **append-only Merkle log** in the same transaction as the write.
- Checkpoints are signed with **ML-DSA-65** (FIPS 204, post-quantum); the key lives outside the database and outside backups.
- `PROVE RECORD FROM c ID $id [WITH PAYLOAD]`, `PROVE FIND ...`, `PROVE ABSENCE RECORD ...` return bundles; `4alldb verify bundle.json --key public_key` verifies them **offline**.
- `PROVE INSIGHT` proves that a discovery result was produced by the engine at a given tree state.
- Evidence commits to canonical JSON, NFC note, owned graph, binary hash and metadata. It proves **existence/absence**, not truth or causality; vectors and derived data are intentionally not in the record hash.

### Pattern discovery and derived layer

- `DISCOVER [ON collection] [KIND kind] [TOP n]` reports statistically grounded insights with score, support, method, version and explanation in `en-US`/`pt-BR`:
  `entity`, `property`, `identifier`, `date`, `reference`, `text`, `dependency`, `cooccurrence`, `anomaly`, `burst`, `community`, `hotspot`, `link`, `bridge`, `topic`, `affinity`, `duplicate`.
- `RELATED TO collection ID $id [TOP k]` lists related records and explains why they match (shared entities, weighting rarer ones higher).
- **Deterministic, no LLM, no network:** statistics, graph algorithms and the local embedding model only, with fixed memory and bounded complexity. Findings never mutate records, user graph or evidence.
- **Derived layer is a cache:** rebuilt/ignored without changing queries; `WITH DERIVED` overlays implied links only for a query; `SHOW GRAPH RULES`, `DERIVE STATUS`, `PIN`/`DROP GRAPH RULE` and `DERIVE REBUILD` control it.
- **Generated graph** gives you relationships from the first record without writing Cypher. Rules can mature into the generated graph (`derive = suggest|auto|off`).
- **Secret guard:** credential-looking fields never reach the generated graph, derived layer, insights, explanations or logs; `MARK/UNMARK/SHOW SECRETS` manages closed paths.

### Operations, security and i18n

- **Single native executable:** `4alldbd` server (~86.5 MiB release build with model) + `4alldb` CLI (~13.7 MiB), systemd unit included.
- **Crash-safe durability:** committed records survive process kill/power loss; chunk corruption is detected by BLAKE3; storage format versioned (current format 3).
- **Security defaults:** bind `127.0.0.1:16180`; remote binds require TLS (rustls) with hybrid post-quantum key exchange `X25519MLKEM768` (falls back to X25519 for older clients); Argon2 admin password and API tokens; statement/result/time/connection/memory limits; secret redaction in slow-query logs and derived outputs; fuzzed 4QL and Cypher parsers.
- **Backup and transfer:** `BACKUP TO` consistent snapshot while running; offline `4alldbd restore` verifies every file and count against `MANIFEST.json`; `EXPORT`/`IMPORT` portable bundles; `COMPACT` frees unreferenced chunks.
- **Observability:** structured logs (`tracing`), `STATS`, slow-query log with redaction, `EXPLAIN`, per-query warnings.
- **i18n:** messages, summaries, `HELP`/`DESCRIBE`, shell and admin logs in `en-US` and `pt-BR`; keywords, error codes, JSON fields, reserved keys and graph labels are never translated.

## Measured performance

Measured on a 2-core/4-thread laptop with a **rotational SATA disk** (fsync ≈ 99 ms), release build, Rust 1.100; see [docs/benchmarks.md](docs/benchmarks.md) for methodology, targets and non-met goals.

| Scenario | Result |
|---|---|
| Server executable with embedding table | **86.5 MiB** x86_64 / 84 MiB aarch64 (`4alldb` CLI: 13.7 MiB), only libc/libm/libgcc_s |
| Idle memory | **< 64 MiB** |
| Startup, empty database | **< 1 s** |
| `GET` by ID, p99 | **298 µs** on HDD · 174 µs on RAM |
| Embed 200-word passage, 1 core | **98 µs** |
| `NOTE NEAR` top-10 over 1,000,000 vectors, p95 | **0.99 ms** |
| Batched inserts (1,000 records) | **3,016/s** on HDD · **6,168/s** on RAM |
| Binary upload, `fast`, 4 GiB file | **136 MB/s** on this 2-core SATA machine (target 200 MB/s not met here) |

Honest note: single durable inserts on the same rotational disk run at ~6/s because each commit waits for two fsyncs; on RAM the same code reaches 1,443 single inserts/s.

## Documentation

Start at the **[documentation hub](docs/README.md)**: reading paths by role, feature map and recipe index.

| Document | Content |
|---|---|
| [docs/README.md](docs/README.md) | Feature map, concepts in 60 seconds, choose-your-role reading paths |
| [docs/guide/agents.md](docs/guide/agents.md) | Agent/developer contract: JSON envelope, error recovery, retrieval recipes, writes, evidence, discovery |
| [docs/guide/4ql-reference.md](docs/guide/4ql-reference.md) | Every statement, condition, binary/metadata rule, error code, limit, evidence and discovery |
| [docs/tutorial.md](docs/tutorial.md) | Hands-on tutorial (Português) from install to evidence |
| [docs/spec/4ql.ebnf](docs/spec/4ql.ebnf) | 4QL grammar (EBNF) |
| [docs/spec/cypher-subset.md](docs/spec/cypher-subset.md) | Supported openCypher 9 subset and ownership rules |
| [docs/spec/protocol.md](docs/spec/protocol.md) | Wire protocol for client languages |
| [docs/spec/http-api.yaml](docs/spec/http-api.yaml) | HTTP API v1 OpenAPI contract |
| [docs/spec/storage-formats.md](docs/spec/storage-formats.md) | On-disk formats and data layout |
| [docs/guide/operations.md](docs/guide/operations.md) | Configuration, TLS, backup/restore, evidence key, derived layer, limits |
| [docs/benchmarks.md](docs/benchmarks.md) | Measured performance and targets |
| [docs/examples/colecoes-relacionadas.4ql](docs/examples/colecoes-relacionadas.4ql) | Cross-collection graph + vector + document example |

## Current status and limits

- **Version:** 0.5.1 (pre-1.0; storage format 3). Interfaces may still evolve; breaking changes are documented in [CHANGELOG.md](CHANGELOG.md).
- **Deployment:** single node, Linux x86_64/aarch64 for the service; macOS/Windows build from source. No replication, sharding, encryption at rest, multi-statement transactions, or resumable uploads in this version.
- **Community edition:** database `default`, `admin` account and its tokens, internal binary store, full 4QL, graph, discovery, evidence, HTTP API, backup/restore, export/import. An advanced edition with additional capabilities is distributed separately; see [NOTICE](NOTICE).

## License

4allDB is open source under the **[GNU AGPL v3](LICENSE)** (`AGPL-3.0-only`), with commercial licensing available from the copyright holder.

| You want to | OK? |
|---|---|
| Use it for free, including in a company or commercial product | ✅ |
| Modify it for private use | ✅ |
| Distribute it, or offer a modified version as a network service | ✅ if you publish the source under AGPL-3.0 |
| Ship it, or link `fouralldb-client`, in closed-source software | ❌ needs a commercial license |
| Use the 4allDB name or logo for your own product or fork | ❌ |

Details in [LICENSING.md](LICENSING.md). Commercial licenses and the advanced edition: see [NOTICE](NOTICE).

## Community

[Contributing](CONTRIBUTING.md) · [Code of Conduct](CODE_OF_CONDUCT.md) · [Security policy](SECURITY.md) · [Discussions](https://github.com/4alldb/4alldb/discussions) · [Good first issues](https://github.com/4alldb/4alldb/labels/good%20first%20issue)
