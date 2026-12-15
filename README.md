<p align="center">
  <img src="docs/brand/banner.svg" alt="4allDB: one record for document, vectors, graph and binary" width="100%">
</p>

<p align="center">
  <a href="LICENSE"><img alt="License: AGPL-3.0-only" src="https://img.shields.io/badge/license-AGPL--3.0--only-00D9FF?labelColor=0F1B3C"></a>
  <img alt="Rust 1.100+" src="https://img.shields.io/badge/rust-1.100%2B-00D9FF?labelColor=0F1B3C&logo=rust">
  <img alt="Linux x86_64 and aarch64" src="https://img.shields.io/badge/linux-x86__64%20%7C%20aarch64-00D9FF?labelColor=0F1B3C&logo=linux&logoColor=white">
  <img alt="i18n: en-US and pt-BR" src="https://img.shields.io/badge/i18n-en--US%20%7C%20pt--BR-00D9FF?labelColor=0F1B3C">
</p>

<p align="center">
  <a href="#install">Install</a> ·
  <a href="#start-and-first-query">Quickstart</a> ·
  <a href="#documentation">Documentation</a> ·
  <a href="#license">License</a> ·
  <a href="CONTRIBUTING.md">Contributing</a> ·
  <a href="SECURITY.md">Security</a> ·
  <a href="README.pt-BR.md">Português</a>
</p>

# 4allDB

**A multi-model database server for people, AI agents and apps: one record, four kinds of data, one query language.**

A 4allDB **record** holds:

| Part | What it is |
|---|---|
| **D** — document | A JSON object, no schema. |
| **V** — vectors | A free-text **note**; 4allDB makes the vectors with its built-in embedding model (CPU, no network). |
| **G** — graph | Cypher text that links the record (`self`) to other nodes. |
| **B** — binary | An optional file of any size, chunked, deduplicated and compressed. Metadata is extracted automatically. |

People and AI agents use one language, **4QL**, over TCP port **16180**. Messages exist in en-US and pt-BR ([Português](README.pt-BR.md)).

## Install

Requirements: Linux x86_64 or aarch64, Rust stable 1.100+, a C compiler (for zstd and ring), systemd.

```sh
git clone <this repository> 4alldb && cd 4alldb
sudo scripts/install.sh          # builds release, installs /usr/local/bin/4alldbd and 4alldb, starts the service
sudo cat /etc/4alldb/4alldbd.env # the generated first administrator password
```

Without systemd: `cargo build --release`, then `FOURALLDB_ADMIN_PASSWORD=... target/release/4alldbd --data-dir ./data`.

## Start and first query

```sh
export FOURALLDB_PASSWORD='<admin password>'
4alldb --user admin                 # interactive shell (history, multi-line, completion, colour, pager, Ctrl-C cancels a query; \? lists commands)
```

```sql
CREATE COLLECTION books;
INSERT INTO books
  DOC {"title": "Dune", "year": 1965}
  NOTE "A science fiction novel about politics on a desert planet."
  GRAPH $$ SET self:Book MERGE (a:Author {name: 'Frank Herbert'}) CREATE (self)-[:WRITTEN_BY]->(a) $$
  BINARY STREAM 'dune_cover.jpg';
FIND IN books WHERE NOTE NEAR "politics on a desert world" RETURN DOC.title, SCORE LIMIT 5;
```

One-shot mode for scripts and agents: `4alldb --user admin --json -c "SHOW COLLECTIONS"` (exit codes 0 ok, 1 statement error, 2 connection error).

## Search inside your files

```sh
4alldb --user admin ingest ~/manuals --collection manuals     # PDF, TXT, MD: one record per page
4alldb --user admin search manuals "how to request vacation"  # prints file:page and the passage
```

Running it again only loads what changed. PDF text needs `pdftotext` (poppler-utils); `--ocr` also reads scanned pages with `pdftoppm` and `tesseract`.

## Documentation

| Document | Content |
|---|---|
| [docs/guide/4ql-reference.md](docs/guide/4ql-reference.md) | Every statement, grammar, examples, reserved keys |
| [docs/spec/4ql.ebnf](docs/spec/4ql.ebnf) | 4QL grammar (EBNF) |
| [docs/spec/cypher-subset.md](docs/spec/cypher-subset.md) | Supported Cypher |
| [docs/spec/protocol.md](docs/spec/protocol.md) | Wire protocol for other client languages |
| [docs/spec/storage-formats.md](docs/spec/storage-formats.md) | On-disk formats |
| [docs/guide/operations.md](docs/guide/operations.md) | Configuration, TLS, users, backup, monitoring |
| [docs/guide/agents.md](docs/guide/agents.md) | Guide for AI agents: JSON mode, error codes, parameters |
| [docs/benchmarks.md](docs/benchmarks.md) | Measured performance |

## Development

`scripts/ci.sh` runs fmt, clippy, all tests, maintenance, secret and traceability checks. `scripts/demo.sh` runs a full demo against a temporary server.

## One space, many collections (unique space, phase 1)

Query, update and delete across every collection at once: `FIND IN * WHERE ... RETURN DOC.title, SCORE, COLLECTION` (scores comparable across collections), dry-run/`EXPECT`/`MAX` safeguards for mass writes, parallel `NOTE NEAR` over all collections with a `VEC-STALE-MODEL` warning for outdated model vectors, and an audit log for mass statements. See `docs/guide/4ql-reference.md`.

## License

4allDB is open source under the [GNU AGPL v3](LICENSE) (`AGPL-3.0-only`).

| You want to | OK? |
|---|---|
| Use it for free, including in a company or commercial product | ✅ |
| Modify it for private use | ✅ |
| Distribute it, or offer a modified version as a network service | ✅ if you publish the source under AGPL-3.0 |
| Ship it, or link `fouralldb-client`, in closed-source software | ❌ needs a commercial license |
| Use the 4allDB name or logo for your own product or fork | ❌ |

Details in [LICENSING.md](LICENSING.md). Commercial licenses and the advanced edition: see [NOTICE](NOTICE).

## Community

[Contributing](CONTRIBUTING.md) · [Code of Conduct](CODE_OF_CONDUCT.md) · [Security policy](SECURITY.md)
